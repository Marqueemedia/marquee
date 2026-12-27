//! Shared streaming RSS 2.0 & Atom XML parser for import list providers.
//!
//! Owns [`RssParseOptions`], [`RssParseResult`], and [`parse_feed_xml`] built on `quick-xml`,
//! supporting RSS 2.0, Atom, `<content:encoded>`, Letterboxd namespaces, and Plex GUIDs.
//! Delegates ID/HTML extraction to `extract`. Does *not* perform HTTP I/O (`http_fetch.rs`).
//! Invariants: caps entries at `MAX_PARSED_FEED_ITEMS`, flags `truncated` when capped, and
//! sanitizes poster URLs.

mod extract;

use std::collections::HashSet;

use anyhow::{Result, bail};
use quick_xml::events::Event;
use quick_xml::{Reader, XmlVersion};

use marquee_domain::MediaType;

use super::ExternalListItem;
use super::http_fetch::sanitize_https_poster_url;
use extract::{
    ExtractedIds, extract_safe_img_src_from_html, infer_media_type_from_category,
    scan_text_for_ids, strip_html_for_overview,
};
pub(crate) use extract::{parse_leading_imdb_id, split_title_and_year};

const MAX_PARSED_FEED_ITEMS: usize = 2_000;
const MAX_ENTRY_FIELD_VALUES: usize = 64;
const MAX_DESC_TEXT_BYTES: usize = 64 * 1024;
const MAX_FIELD_TEXT_BYTES: usize = 2 * 1024;
const MAX_NUMERIC_TEXT_BYTES: usize = 64;

/// Options controlling how [`parse_feed_xml`] interprets ambiguous RSS/Atom items.
#[derive(Debug, Clone, Copy)]
pub struct RssParseOptions {
    pub default_media_type: MediaType,
    /// When `true`, skips entries that have neither an external media ID (`tmdb`/`imdb`/`tvdb`)
    /// nor an explicit `<letterboxd:filmTitle>` (filters out Letterboxd list/activity posts).
    pub require_film_or_id: bool,
    /// When `true`, attempts safe `https://` `<img src="...">` poster extraction from `<description>`.
    pub extract_description_poster: bool,
    /// When `true`, falls back to scanning `<description>` for external IDs if no structured tag
    /// provided one. Disable on prose-heavy feeds like Letterboxd diary/list announcements.
    pub scan_description_for_ids: bool,
}

impl Default for RssParseOptions {
    fn default() -> Self {
        Self {
            default_media_type: MediaType::Movie,
            require_film_or_id: false,
            extract_description_poster: true,
            scan_description_for_ids: true,
        }
    }
}

#[derive(Default)]
struct PendingFeedEntry {
    title: String,
    film_title: Option<String>,
    film_year: Option<i32>,
    member_rating: Option<f64>,
    tmdb_movie_id: Option<i32>,
    tmdb_tv_id: Option<i32>,
    guids: Vec<String>,
    links: Vec<String>,
    categories: Vec<String>,
    description: Option<String>,
    poster_url: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FeedTextTag {
    Title,
    Guid,
    Link,
    Category,
    Description,
    TmdbMovieId,
    TmdbTvId,
    LetterboxdFilmTitle,
    LetterboxdFilmYear,
    LetterboxdMemberRating,
}

impl FeedTextTag {
    fn max_bytes(self) -> usize {
        match self {
            Self::Description => MAX_DESC_TEXT_BYTES,
            Self::Title
            | Self::Guid
            | Self::Link
            | Self::Category
            | Self::LetterboxdFilmTitle => MAX_FIELD_TEXT_BYTES,
            Self::TmdbMovieId
            | Self::TmdbTvId
            | Self::LetterboxdFilmYear
            | Self::LetterboxdMemberRating => MAX_NUMERIC_TEXT_BYTES,
        }
    }
}

fn local_xml_name(qname: &str) -> &str {
    qname.rsplit(':').next().unwrap_or(qname)
}

fn is_core_feed_qname(qname: &str) -> bool {
    match qname.split_once(':') {
        None => true,
        Some((prefix, _)) => {
            prefix.eq_ignore_ascii_case("atom") || prefix.eq_ignore_ascii_case("rss")
        }
    }
}

fn classify_text_tag(qname: &str) -> Option<FeedTextTag> {
    if qname.eq_ignore_ascii_case("tmdb:movieid") {
        return Some(FeedTextTag::TmdbMovieId);
    }
    if qname.eq_ignore_ascii_case("tmdb:tvid") {
        return Some(FeedTextTag::TmdbTvId);
    }
    if qname.eq_ignore_ascii_case("letterboxd:filmtitle") {
        return Some(FeedTextTag::LetterboxdFilmTitle);
    }
    if qname.eq_ignore_ascii_case("letterboxd:filmyear") {
        return Some(FeedTextTag::LetterboxdFilmYear);
    }
    if qname.eq_ignore_ascii_case("letterboxd:memberrating") {
        return Some(FeedTextTag::LetterboxdMemberRating);
    }
    if qname.eq_ignore_ascii_case("content:encoded") {
        return Some(FeedTextTag::Description);
    }
    if !is_core_feed_qname(qname) {
        return None;
    }
    match local_xml_name(qname).to_ascii_lowercase().as_str() {
        "title" => Some(FeedTextTag::Title),
        "guid" | "id" => Some(FeedTextTag::Guid),
        "link" => Some(FeedTextTag::Link),
        "category" => Some(FeedTextTag::Category),
        "description" | "summary" | "content" => Some(FeedTextTag::Description),
        _ => None,
    }
}

fn push_bounded_text(buf: &mut String, chunk: &str, max_bytes: usize) {
    let remaining = max_bytes.saturating_sub(buf.len());
    if remaining == 0 {
        return;
    }
    if chunk.len() <= remaining {
        buf.push_str(chunk);
        return;
    }
    let mut cut = remaining;
    while cut > 0 && !chunk.is_char_boundary(cut) {
        cut -= 1;
    }
    buf.push_str(&chunk[..cut]);
}

fn push_bounded_vec(vec: &mut Vec<String>, val: &str) {
    if vec.len() < MAX_ENTRY_FIELD_VALUES {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            let capped: String = trimmed.chars().take(MAX_FIELD_TEXT_BYTES).collect();
            vec.push(capped);
        }
    }
}

fn decode_named_entity(name: &str) -> Option<&'static str> {
    match name {
        "lt" => Some("<"),
        "gt" => Some(">"),
        "amp" => Some("&"),
        "quot" => Some("\""),
        "apos" => Some("'"),
        "nbsp" => Some(" "),
        "ndash" | "mdash" => Some("-"),
        _ => None,
    }
}

fn decode_general_ref(e: &quick_xml::events::BytesRef<'_>) -> String {
    match e.resolve_char_ref() {
        Ok(Some(ch)) => ch.to_string(),
        _ => {
            let raw = e.as_ref();
            decode_named_entity(raw)
                .map(str::to_string)
                .unwrap_or_else(|| format!("&{raw};"))
        }
    }
}

fn read_xml_attr(e: &quick_xml::events::BytesStart<'_>, target: &str) -> Option<String> {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref().eq_ignore_ascii_case(target) {
            if let Ok(val) = attr.normalized_value(XmlVersion::Implicit1_0) {
                return Some(val.into_owned());
            }
            return Some(attr.value.as_ref().to_string());
        }
    }
    None
}

fn apply_entry_element_attrs(
    qname: &str,
    e: &quick_xml::events::BytesStart<'_>,
    entry: &mut PendingFeedEntry,
) {
    let local = local_xml_name(qname);
    if is_core_feed_qname(qname) && local.eq_ignore_ascii_case("link") {
        if let Some(href) = read_xml_attr(e, "href") {
            push_bounded_vec(&mut entry.links, &href);
        }
    } else if is_core_feed_qname(qname) && local.eq_ignore_ascii_case("category") {
        for attr_name in ["term", "label"] {
            if let Some(val) = read_xml_attr(e, attr_name) {
                push_bounded_vec(&mut entry.categories, &val);
            }
        }
    } else if entry.poster_url.is_none()
        && (qname.eq_ignore_ascii_case("media:thumbnail")
            || qname.eq_ignore_ascii_case("media:content")
            || (is_core_feed_qname(qname) && local.eq_ignore_ascii_case("enclosure")))
    {
        let is_image = qname.eq_ignore_ascii_case("media:thumbnail")
            || read_xml_attr(e, "medium")
                .is_some_and(|m| m.trim().eq_ignore_ascii_case("image"))
            || read_xml_attr(e, "type")
                .is_some_and(|t| t.trim().to_ascii_lowercase().starts_with("image/"));
        if is_image
            && let Some(u) = read_xml_attr(e, "url")
            && let Some(safe) = sanitize_https_poster_url(&u)
        {
            entry.poster_url = Some(safe);
        }
    }
}

fn is_feed_root(local: &str) -> bool {
    local.eq_ignore_ascii_case("rss")
        || local.eq_ignore_ascii_case("feed")
        || local.eq_ignore_ascii_case("rdf")
}

/// Result returned by [`parse_feed_xml`].
#[derive(Debug, Clone)]
pub struct RssParseResult {
    pub items: Vec<ExternalListItem>,
    pub truncated: bool,
}

/// Parses an RSS 2.0 or Atom XML document into deduplicated, ranked [`ExternalListItem`]s.
pub fn parse_feed_xml(
    xml: &str,
    opts: RssParseOptions,
    max_items: usize,
) -> Result<RssParseResult> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut depth: usize = 0;
    let mut saw_feed_root = false;
    let mut root_seen = false;
    let mut current: Option<PendingFeedEntry> = None;
    let mut item_depth: Option<usize> = None;
    let mut active_tag: Option<FeedTextTag> = None;
    let mut current_text = String::new();
    let mut raw_entries: Vec<PendingFeedEntry> = Vec::new();
    let mut hit_entry_cap = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                let qname = e.name().as_ref().to_string();
                let local = local_xml_name(&qname);
                if depth == 0 && !root_seen {
                    root_seen = true;
                    saw_feed_root = is_feed_root(local);
                    if !saw_feed_root {
                        bail!("Expected RSS 2.0 (<rss>) or Atom (<feed>) root element, got <{qname}>");
                    }
                }
                if current.is_none()
                    && is_core_feed_qname(&qname)
                    && (local.eq_ignore_ascii_case("item") || local.eq_ignore_ascii_case("entry"))
                {
                    current = Some(PendingFeedEntry::default());
                    item_depth = Some(depth);
                    active_tag = None;
                    current_text.clear();
                } else if let (Some(entry), Some(id_depth)) = (current.as_mut(), item_depth)
                    && depth == id_depth.saturating_add(1)
                {
                    apply_entry_element_attrs(&qname, e, entry);
                    active_tag = classify_text_tag(&qname);
                    current_text.clear();
                }
                depth = depth.saturating_add(1);
            }
            Ok(Event::Empty(ref e)) => {
                let qname = e.name().as_ref().to_string();
                let local = local_xml_name(&qname);
                if depth == 0 && !root_seen {
                    root_seen = true;
                    saw_feed_root = is_feed_root(local);
                    if !saw_feed_root {
                        bail!("Expected RSS 2.0 (<rss>) or Atom (<feed>) root element, got <{qname}/>");
                    }
                }
                if let (Some(entry), Some(id_depth)) = (current.as_mut(), item_depth)
                    && depth == id_depth.saturating_add(1)
                {
                    apply_entry_element_attrs(&qname, e, entry);
                }
            }
            Ok(Event::Text(ref e)) => {
                if let Some(tag) = active_tag {
                    push_bounded_text(&mut current_text, e.as_ref(), tag.max_bytes());
                }
            }
            Ok(Event::CData(ref e)) => {
                if let Some(tag) = active_tag {
                    push_bounded_text(&mut current_text, e.as_ref(), tag.max_bytes());
                }
            }
            Ok(Event::GeneralRef(ref e)) => {
                if let Some(tag) = active_tag {
                    let decoded = decode_general_ref(e);
                    push_bounded_text(&mut current_text, &decoded, tag.max_bytes());
                }
            }
            Ok(Event::End(ref e)) => {
                depth = depth.saturating_sub(1);
                let qname = e.name().as_ref().to_string();
                let local = local_xml_name(&qname);
                if item_depth.is_some_and(|id_depth| depth == id_depth)
                    && is_core_feed_qname(&qname)
                    && (local.eq_ignore_ascii_case("item") || local.eq_ignore_ascii_case("entry"))
                {
                    item_depth = None;
                    active_tag = None;
                    current_text.clear();
                    if let Some(entry) = current.take() {
                        if raw_entries.len() >= MAX_PARSED_FEED_ITEMS {
                            hit_entry_cap = true;
                            break;
                        }
                        raw_entries.push(entry);
                    }
                } else if let (Some(entry), Some(id_depth), Some(tag)) =
                    (current.as_mut(), item_depth, active_tag)
                    && depth == id_depth.saturating_add(1)
                {
                    apply_entry_text_tag(entry, tag, current_text.trim());
                    active_tag = None;
                    current_text.clear();
                }
            }
            Ok(Event::Eof) => break,
            Err(err) => bail!("Invalid RSS/Atom XML feed: {err}"),
            _ => {}
        }
    }

    if !saw_feed_root {
        bail!("Feed response did not contain an RSS or Atom root element");
    }

    let limit = max_items.clamp(1, MAX_PARSED_FEED_ITEMS);
    let mut items = Vec::with_capacity(raw_entries.len().min(limit));
    let mut seen: HashSet<FeedDedupKey> = HashSet::new();
    let mut truncated = hit_entry_cap;

    for entry in raw_entries {
        if let Some(item) = finalize_feed_entry(entry, opts, items.len() as i32 + 1) {
            let key = feed_dedup_key(&item);
            if seen.insert(key) {
                if items.len() >= limit {
                    truncated = true;
                    break;
                }
                items.push(item);
            }
        }
    }

    Ok(RssParseResult { items, truncated })
}

fn apply_entry_text_tag(entry: &mut PendingFeedEntry, tag: FeedTextTag, trimmed: &str) {
    if trimmed.is_empty() {
        return;
    }
    match tag {
        FeedTextTag::Title => entry.title = trimmed.to_string(),
        FeedTextTag::Guid => push_bounded_vec(&mut entry.guids, trimmed),
        FeedTextTag::Link => push_bounded_vec(&mut entry.links, trimmed),
        FeedTextTag::Category => push_bounded_vec(&mut entry.categories, trimmed),
        FeedTextTag::Description => {
            if entry.description.is_none() {
                entry.description = Some(trimmed.to_string());
            }
        }
        FeedTextTag::TmdbMovieId => {
            if let Ok(id) = trimmed.parse::<i32>()
                && id > 0
            {
                entry.tmdb_movie_id = Some(id);
            }
        }
        FeedTextTag::TmdbTvId => {
            if let Ok(id) = trimmed.parse::<i32>()
                && id > 0
            {
                entry.tmdb_tv_id = Some(id);
            }
        }
        FeedTextTag::LetterboxdFilmTitle => entry.film_title = Some(trimmed.to_string()),
        FeedTextTag::LetterboxdFilmYear => {
            if let Ok(y) = trimmed.parse::<i32>()
                && (1880..=2100).contains(&y)
            {
                entry.film_year = Some(y);
            }
        }
        FeedTextTag::LetterboxdMemberRating => {
            if let Ok(r) = trimmed.parse::<f64>()
                && r.is_finite()
                && (0.0..=5.0).contains(&r)
            {
                entry.member_rating = Some(r);
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum FeedDedupKey {
    Tmdb(MediaType, i32),
    Imdb(MediaType, String),
    Tvdb(MediaType, i32),
    TitleYear(MediaType, String, Option<i32>),
}

fn feed_dedup_key(item: &ExternalListItem) -> FeedDedupKey {
    if let Some(tmdb_id) = item.tmdb_id {
        FeedDedupKey::Tmdb(item.media_type, tmdb_id)
    } else if let Some(ref imdb_id) = item.imdb_id {
        FeedDedupKey::Imdb(item.media_type, imdb_id.to_ascii_lowercase())
    } else if let Some(tvdb_id) = item.tvdb_id {
        FeedDedupKey::Tvdb(item.media_type, tvdb_id)
    } else {
        FeedDedupKey::TitleYear(
            item.media_type,
            item.title.trim().to_ascii_lowercase(),
            item.year,
        )
    }
}

fn finalize_feed_entry(
    entry: PendingFeedEntry,
    opts: RssParseOptions,
    rank: i32,
) -> Option<ExternalListItem> {
    let mut ids = ExtractedIds::default();
    if let Some(movie_id) = entry.tmdb_movie_id {
        ids.tmdb_id = Some(movie_id);
        ids.inferred_media_type = Some(MediaType::Movie);
    } else if let Some(tv_id) = entry.tmdb_tv_id {
        ids.tmdb_id = Some(tv_id);
        ids.inferred_media_type = Some(MediaType::Series);
    }

    for g in &entry.guids {
        scan_text_for_ids(g, &mut ids, true);
    }
    for l in &entry.links {
        scan_text_for_ids(l, &mut ids, false);
    }
    for c in &entry.categories {
        scan_text_for_ids(c, &mut ids, true);
        if ids.inferred_media_type.is_none() {
            ids.inferred_media_type = infer_media_type_from_category(c);
        }
    }
    // Only fall back to scanning `<description>` when explicitly enabled, structured tags did
    // not provide an ID, and `require_film_or_id` isn't violated by a non-film post.
    if opts.scan_description_for_ids
        && (!opts.require_film_or_id || entry.film_title.is_some())
        && ids.tmdb_id.is_none()
        && ids.imdb_id.is_none()
        && ids.tvdb_id.is_none()
        && let Some(ref desc) = entry.description
    {
        scan_text_for_ids(desc, &mut ids, false);
    }

    let has_any_id = ids.tmdb_id.is_some() || ids.imdb_id.is_some() || ids.tvdb_id.is_some();
    if opts.require_film_or_id && !has_any_id && entry.film_title.is_none() {
        return None;
    }

    let (title, parsed_year) = if let Some(film_title) = entry.film_title {
        (film_title.trim().to_string(), entry.film_year)
    } else {
        split_title_and_year(&entry.title)
    };
    let year = entry.film_year.or(parsed_year);

    if title.is_empty() && !has_any_id {
        return None;
    }
    let clean_title = if title.is_empty() {
        "Untitled".to_string()
    } else {
        title
    };

    let poster_url = entry.poster_url.or_else(|| {
        if opts.extract_description_poster {
            entry
                .description
                .as_deref()
                .and_then(extract_safe_img_src_from_html)
        } else {
            None
        }
    });

    let overview = entry
        .description
        .as_deref()
        .and_then(strip_html_for_overview);

    let score = entry.member_rating.map(|r| (r * 20.0).clamp(0.0, 100.0));
    let media_type = ids.inferred_media_type.unwrap_or(opts.default_media_type);

    Some(ExternalListItem {
        rank,
        media_type,
        tmdb_id: ids.tmdb_id,
        imdb_id: ids.imdb_id,
        tvdb_id: ids.tvdb_id,
        anilist_id: None,
        mal_id: None,
        title: clean_title,
        year,
        poster_url,
        overview,
        score,
    })
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    #[test]
    fn parses_letterboxd_rss_with_namespaces_and_filters_non_film_posts_with_imdb_links() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<rss version="2.0" xmlns:letterboxd="https://letterboxd.com" xmlns:tmdb="https://themoviedb.org">
  <channel>
    <title>Letterboxd - alice</title>
    <item>
      <title>Dune: Part Two, 2024 - ★★★★½</title>
      <link>https://letterboxd.com/alice/film/dune-part-two/</link>
      <guid isPermaLink="false">letterboxd-watch-1</guid>
      <pubDate>Fri, 01 Mar 2024 12:00:00 +0000</pubDate>
      <letterboxd:filmTitle>Dune: Part Two</letterboxd:filmTitle>
      <letterboxd:filmYear>2024</letterboxd:filmYear>
      <letterboxd:memberRating>4.5</letterboxd:memberRating>
      <tmdb:movieId>693134</tmdb:movieId>
      <description><![CDATA[<p><img src="https://a.ltrbxd.com/resized/film-poster/dune2.jpg"/></p><p>Masterpiece sci-fi epic.</p>]]></description>
    </item>
    <item>
      <title>My Top Sci-Fi List</title>
      <link>https://letterboxd.com/alice/list/top-sci-fi/</link>
      <guid isPermaLink="false">letterboxd-list-99</guid>
      <description><![CDATA[<p>Includes https://www.imdb.com/title/tt0133093/ and https://www.themoviedb.org/movie/603</p>]]></description>
    </item>
  </channel>
</rss>"#;

        let parsed = parse_feed_xml(
            xml,
            RssParseOptions {
                default_media_type: MediaType::Movie,
                require_film_or_id: true,
                extract_description_poster: true,
                scan_description_for_ids: false,
            },
            50,
        )
        .unwrap();
        let items = parsed.items;
        assert!(!parsed.truncated);

        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "Dune: Part Two");
        assert_eq!(items[0].year, Some(2024));
        assert_eq!(items[0].tmdb_id, Some(693134));
        assert_eq!(items[0].media_type, MediaType::Movie);
        assert_eq!(items[0].score, Some(90.0));
        assert_eq!(
            items[0].poster_url.as_deref(),
            Some("https://a.ltrbxd.com/resized/film-poster/dune2.jpg")
        );
        assert_eq!(items[0].overview.as_deref(), Some("Masterpiece sci-fi epic."));
    }

    #[test]
    fn parses_prefixed_atom_content_encoded_typed_tmdb_urn_and_rejects_short_imdb() {
        let atom = r#"<?xml version="1.0" encoding="utf-8"?>
<atom:feed xmlns:atom="http://www.w3.org/2005/Atom" xmlns:content="http://purl.org/rss/1.0/modules/content/">
  <atom:title>Prefixed Atom Watchlist</atom:title>
  <atom:entry>
    <atom:title>Severance (2022)</atom:title>
    <atom:id>tmdb://tv/95396</atom:id>
    <atom:link href="https://www.imdb.com/title/tt11280740/" rel="alternate"/>
    <content:encoded><![CDATA[<style>.x{color:red}</style><script>alert(1)</script><p>Office thriller.</p><img src=https://cdn.example/sev.jpg/>]]></content:encoded>
  </atom:entry>
  <atom:entry>
    <atom:title>Bad Short IMDb (2020)</atom:title>
    <atom:id>tt12345</atom:id>
    <atom:link href="https://www.themoviedb.org/movie/popular https://www.themoviedb.org/movie/603"/>
  </atom:entry>
</atom:feed>"#;

        let items = parse_feed_xml(atom, RssParseOptions::default(), 50).unwrap().items;
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "Severance");
        assert_eq!(items[0].year, Some(2022));
        assert_eq!(items[0].media_type, MediaType::Series);
        assert_eq!(items[0].tmdb_id, Some(95396));
        assert_eq!(items[0].imdb_id.as_deref(), Some("tt11280740"));
        assert_eq!(
            items[0].poster_url.as_deref(),
            Some("https://cdn.example/sev.jpg")
        );
        assert_eq!(items[0].overview.as_deref(), Some("Office thriller."));

        assert_eq!(
            items[1].imdb_id, None,
            "5-digit tt12345 must not be parsed as a valid IMDb ID"
        );
        assert_eq!(
            items[1].tmdb_id,
            Some(603),
            "scanner must loop past non-numeric /movie/popular to find /movie/603"
        );

        assert!(
            parse_feed_xml(
                "<html><body>Not a feed</body></html>",
                RssParseOptions::default(),
                10
            )
            .is_err()
        );
    }

    #[test]
    fn adversarial_quadratic_img_description_and_script_body_complete_fast() {
        let mut poison = String::from("<img ");
        for _ in 0..40_000 {
            poison.push_str("/src=x");
        }
        poison.push('>');

        let boundary_words = format!("{} ZZZ", "a".repeat(499));
        let xml = format!(
            r#"<?xml version="1.0" encoding="utf-8"?><rss version="2.0"><channel>
              <item><title>Stress (2024)</title><guid>tmdb://603</guid><description><![CDATA[{poison}]]></description></item>
              <item><title>Sanitized (2024)</title><guid>tmdb://550</guid><description><![CDATA[<imgx src="https://bad.example/ignore.jpg"/><img src="https://cdn.example/poster.jpg?w=500&AMP;q=80&#38;f=1&#x26;v=2"/><script>var secret='alert(1)';</script><style>body{{display:none}}</style><p>Safe text.</p>]]></description></item>
              <item><title>Truncated (2024)</title><guid>tmdb://155</guid><description><![CDATA[{boundary_words}]]></description></item>
            </channel></rss>"#
        );

        let started = Instant::now();
        let items = parse_feed_xml(&xml, RssParseOptions::default(), 10).unwrap().items;
        assert!(
            started.elapsed().as_millis() < 500,
            "adversarial RSS description must parse in linear bounded time, took {:?}",
            started.elapsed()
        );
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].poster_url, None);
        assert_eq!(
            items[1].poster_url.as_deref(),
            Some("https://cdn.example/poster.jpg?w=500&q=80&f=1&v=2"),
            "<imgx> must be skipped and &AMP;/&#38;/&#x26; decoded inside valid <img>"
        );
        assert_eq!(
            items[1].overview.as_deref(),
            Some("Safe text."),
            "script/style bodies must be stripped leaving only visible text"
        );
        let truncated = items[2].overview.as_deref().unwrap();
        assert!(truncated.len() <= 500);
        assert!(
            !truncated.ends_with(' '),
            "500-char boundary overview must never end with a trailing space"
        );
    }
}
