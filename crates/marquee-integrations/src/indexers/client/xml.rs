//! Single-pass streaming XML parsers for Newznab/Torznab `<caps>` and `<rss>` responses.
//!
//! Owns `parse_caps_xml`, `parse_rss_xml`, tolerant XML entity decoding, and `RawRelease`
//! projection. Does *not* perform HTTP requests (`client::mod`) or query building (`client::query`).
//! Invariants: rejects root `<error code="..." description="..."/>` elements, bounds parsed
//! categories (`MAX_CAPS_CATEGORIES`) and items (`MAX_RSS_ITEMS`), and normalizes infohashes.

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use quick_xml::events::Event;
use quick_xml::{Reader, XmlVersion};
use tracing::warn;

use marquee_domain::{DownloadProtocol, IndexerProtocol};

use crate::downloads::{extract_magnet_infohash, normalize_infohash};
use crate::indexers::{IndexerCapabilities, IndexerCategory, IndexerError, RawRelease};

use super::query::{normalize_imdb_digits, push_unique_flag};

const MAX_CAPS_CATEGORIES: usize = 5_000;
const MAX_RSS_ITEMS: usize = 10_000;

fn download_protocol_for(protocol: IndexerProtocol) -> DownloadProtocol {
    match protocol {
        IndexerProtocol::Newznab => DownloadProtocol::Usenet,
        IndexerProtocol::Torznab | IndexerProtocol::TorrentRss => DownloadProtocol::Torrent,
    }
}

fn local_xml_name(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

fn decode_named_xml_entity(name: &str) -> Option<&'static str> {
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
            decode_named_xml_entity(raw)
                .map(str::to_string)
                .unwrap_or_else(|| format!("&{raw};"))
        }
    }
}

fn decode_xml_attr_fallback(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp_idx) = rest.find('&') {
        out.push_str(&rest[..amp_idx]);
        let after_amp = &rest[amp_idx + 1..];
        let semi = after_amp
            .find(';')
            .filter(|&len| len > 0 && len <= 12 && !after_amp[..len].contains('&'));
        if let Some(len) = semi {
            let entity = &after_amp[..len];
            let decoded_char = if let Some(hex) = entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"))
            {
                u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
            } else if let Some(dec) = entity.strip_prefix('#') {
                dec.parse::<u32>().ok().and_then(char::from_u32)
            } else {
                None
            };
            if let Some(ch) = decoded_char {
                out.push(ch);
                rest = &after_amp[len + 1..];
                continue;
            } else if let Some(named) = decode_named_xml_entity(entity) {
                out.push_str(named);
                rest = &after_amp[len + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after_amp;
    }
    out.push_str(rest);
    out
}

fn read_xml_attr(e: &quick_xml::events::BytesStart<'_>, target_name: &str) -> Option<String> {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref().eq_ignore_ascii_case(target_name) {
            if let Ok(val) = attr.normalized_value(XmlVersion::Implicit1_0) {
                return Some(val.into_owned());
            }
            return Some(decode_xml_attr_fallback(attr.value.as_ref()));
        }
    }
    None
}

fn check_root_error_element(
    e: &quick_xml::events::BytesStart<'_>,
) -> std::result::Result<(), IndexerError> {
    let code = read_xml_attr(e, "code")
        .and_then(|c| c.trim().parse::<i32>().ok())
        .unwrap_or(0);
    let description = read_xml_attr(e, "description")
        .map(|d| d.trim().to_string())
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| "Unknown indexer error".to_string());
    Err(IndexerError::ApiError { code, description })
}

/// Single-pass parser for Newznab/Torznab `<caps>` XML documents (also rejects root `<error>`).
pub fn parse_caps_xml(xml: &str) -> std::result::Result<IndexerCapabilities, IndexerError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut depth: usize = 0;

    let mut caps = IndexerCapabilities {
        server_title: None,
        supports_search: false,
        supports_movies: false,
        supports_tv: false,
        supports_anime: false,
        categories: Vec::new(),
        search_params: Vec::new(),
        movie_search_params: Vec::new(),
        tv_search_params: Vec::new(),
    };
    let mut seen_caps_root = false;
    let mut seen_cats = HashSet::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                let qname = e.name();
                let local = local_xml_name(qname.as_ref());
                if depth == 0 && local.eq_ignore_ascii_case("error") {
                    check_root_error_element(e)?;
                }
                if depth == 0 && local.eq_ignore_ascii_case("caps") {
                    seen_caps_root = true;
                }
                apply_caps_element(local, e, &mut caps, &mut seen_cats);
                depth = depth.saturating_add(1);
            }
            Ok(Event::Empty(ref e)) => {
                let qname = e.name();
                let local = local_xml_name(qname.as_ref());
                if depth == 0 && local.eq_ignore_ascii_case("error") {
                    check_root_error_element(e)?;
                }
                if depth == 0 && local.eq_ignore_ascii_case("caps") {
                    seen_caps_root = true;
                }
                apply_caps_element(local, e, &mut caps, &mut seen_cats);
            }
            Ok(Event::End(_)) => {
                depth = depth.saturating_sub(1);
            }
            Ok(Event::Eof) => break,
            Err(err) => return Err(IndexerError::InvalidXml(err.to_string())),
            _ => {}
        }
    }

    if !seen_caps_root {
        return Err(IndexerError::InvalidXml(
            "Expected <caps> root element".to_string(),
        ));
    }

    Ok(caps)
}

fn parse_supported_params_attr(e: &quick_xml::events::BytesStart<'_>) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(raw) = read_xml_attr(e, "supportedParams") {
        for part in raw.split(',') {
            let norm = part.trim().to_ascii_lowercase();
            if !norm.is_empty() && !out.contains(&norm) {
                out.push(norm);
            }
        }
    }
    out
}

fn apply_caps_element(
    local: &str,
    e: &quick_xml::events::BytesStart<'_>,
    caps: &mut IndexerCapabilities,
    seen_cats: &mut HashSet<i32>,
) {
    if local.eq_ignore_ascii_case("server") {
        if let Some(title) = read_xml_attr(e, "title") {
            let trimmed = title.trim();
            if !trimmed.is_empty() {
                caps.server_title = Some(trimmed.to_string());
            }
        }
    } else if local.eq_ignore_ascii_case("search") {
        if read_xml_attr(e, "available").is_some_and(|v| v.trim().eq_ignore_ascii_case("yes")) {
            caps.supports_search = true;
            caps.search_params = parse_supported_params_attr(e);
        }
    } else if local.eq_ignore_ascii_case("movie-search") {
        if read_xml_attr(e, "available").is_some_and(|v| v.trim().eq_ignore_ascii_case("yes")) {
            caps.supports_movies = true;
            caps.movie_search_params = parse_supported_params_attr(e);
        }
    } else if local.eq_ignore_ascii_case("tv-search") {
        if read_xml_attr(e, "available").is_some_and(|v| v.trim().eq_ignore_ascii_case("yes")) {
            caps.supports_tv = true;
            caps.tv_search_params = parse_supported_params_attr(e);
        }
    } else if local.eq_ignore_ascii_case("anime-search") {
        if read_xml_attr(e, "available").is_some_and(|v| v.trim().eq_ignore_ascii_case("yes")) {
            caps.supports_anime = true;
        }
    } else if (local.eq_ignore_ascii_case("category") || local.eq_ignore_ascii_case("subcat"))
        && let Some(id) = read_xml_attr(e, "id").and_then(|s| s.trim().parse::<i32>().ok())
    {
        if (5070..=5079).contains(&id) {
            caps.supports_anime = true;
        }
        if seen_cats.len() < MAX_CAPS_CATEGORIES && seen_cats.insert(id) {
            let name = read_xml_attr(e, "name")
                .map(|n| n.trim().to_string())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| format!("Category {id}"));
            caps.categories.push(IndexerCategory { id, name });
        }
    }
}

#[derive(Default)]
struct PendingRssItem {
    guid: String,
    title: String,
    link: String,
    enclosure_url: String,
    magnet_attr: String,
    info_url: Option<String>,
    size_bytes: Option<u64>,
    seeders: Option<i32>,
    leechers: Option<i32>,
    peers: Option<i32>,
    grabs: Option<i32>,
    info_hash: Option<String>,
    published_at: Option<DateTime<Utc>>,
    age_hours: Option<f64>,
    categories: Vec<i32>,
    download_volume_factor: Option<f64>,
    upload_volume_factor: Option<f64>,
    flags: Vec<String>,
    language: Option<String>,
    imdb_id: Option<String>,
    tmdb_id: Option<i32>,
    tvdb_id: Option<i32>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ItemTextTag {
    Title,
    Guid,
    Link,
    Comments,
    Size,
    PubDate,
}

impl ItemTextTag {
    fn from_local(local: &str) -> Option<Self> {
        if local.eq_ignore_ascii_case("title") {
            Some(Self::Title)
        } else if local.eq_ignore_ascii_case("guid") {
            Some(Self::Guid)
        } else if local.eq_ignore_ascii_case("link") {
            Some(Self::Link)
        } else if local.eq_ignore_ascii_case("comments") {
            Some(Self::Comments)
        } else if local.eq_ignore_ascii_case("size") {
            Some(Self::Size)
        } else if local.eq_ignore_ascii_case("pubdate") {
            Some(Self::PubDate)
        } else {
            None
        }
    }
}

/// Single-pass parser for Newznab/Torznab/RSS `<item>` responses (also rejects root `<error>`).
pub fn parse_rss_xml(
    xml: &str,
    protocol: IndexerProtocol,
) -> std::result::Result<Vec<RawRelease>, IndexerError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut depth: usize = 0;

    let dl_protocol = download_protocol_for(protocol);
    let now = Utc::now();
    let mut releases = Vec::new();
    let mut current: Option<PendingRssItem> = None;
    let mut item_depth: Option<usize> = None;
    let mut active_tag: Option<ItemTextTag> = None;
    let mut current_text = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                let qname = e.name();
                let local = local_xml_name(qname.as_ref());
                if depth == 0 && local.eq_ignore_ascii_case("error") {
                    check_root_error_element(e)?;
                }
                if local.eq_ignore_ascii_case("item") && current.is_none() {
                    current = Some(PendingRssItem::default());
                    item_depth = Some(depth);
                    active_tag = None;
                    current_text.clear();
                } else if let (Some(item), Some(id_depth)) = (current.as_mut(), item_depth)
                    && depth == id_depth.saturating_add(1)
                {
                    handle_item_element_attrs(local, e, item);
                    let is_unprefixed = !qname.as_ref().contains(':');
                    active_tag = if is_unprefixed {
                        ItemTextTag::from_local(local)
                    } else {
                        None
                    };
                    current_text.clear();
                }
                depth = depth.saturating_add(1);
            }
            Ok(Event::Empty(ref e)) => {
                let qname = e.name();
                let local = local_xml_name(qname.as_ref());
                if depth == 0 && local.eq_ignore_ascii_case("error") {
                    check_root_error_element(e)?;
                }
                if let (Some(item), Some(id_depth)) = (current.as_mut(), item_depth)
                    && depth == id_depth.saturating_add(1)
                {
                    handle_item_element_attrs(local, e, item);
                }
            }
            Ok(Event::Text(ref e)) => {
                if active_tag.is_some() {
                    current_text.push_str(e.as_ref());
                }
            }
            Ok(Event::CData(ref e)) => {
                if active_tag.is_some() {
                    current_text.push_str(e.as_ref());
                }
            }
            Ok(Event::GeneralRef(ref e)) => {
                if active_tag.is_some() {
                    current_text.push_str(&decode_general_ref(e));
                }
            }
            Ok(Event::End(ref e)) => {
                depth = depth.saturating_sub(1);
                let qname = e.name();
                let local = local_xml_name(qname.as_ref());
                if item_depth.is_some_and(|id_depth| depth == id_depth)
                    && local.eq_ignore_ascii_case("item")
                {
                    item_depth = None;
                    active_tag = None;
                    current_text.clear();
                    if let Some(item) = current.take()
                        && releases.len() < MAX_RSS_ITEMS
                        && let Some(release) = finalize_rss_item(item, dl_protocol)
                    {
                        releases.push(release);
                    }
                } else if let (Some(item), Some(id_depth), Some(tag)) =
                    (current.as_mut(), item_depth, active_tag)
                    && depth == id_depth.saturating_add(1)
                {
                    let trimmed = current_text.trim();
                    if !trimmed.is_empty() {
                        match tag {
                            ItemTextTag::Title => item.title = trimmed.to_string(),
                            ItemTextTag::Guid => item.guid = trimmed.to_string(),
                            ItemTextTag::Link => item.link = trimmed.to_string(),
                            ItemTextTag::Comments => item.info_url = Some(trimmed.to_string()),
                            ItemTextTag::Size => {
                                if let Ok(sz) = trimmed.parse::<u64>()
                                    && sz > 0
                                    && item.size_bytes.is_none()
                                {
                                    item.size_bytes = Some(sz);
                                }
                            }
                            ItemTextTag::PubDate => {
                                if let Some(dt) = parse_rss_datetime(trimmed) {
                                    item.published_at = Some(dt);
                                    let age = (now - dt).num_seconds() as f64 / 3600.0;
                                    item.age_hours = Some(age.max(0.0));
                                }
                            }
                        }
                    }
                    active_tag = None;
                    current_text.clear();
                }
            }
            Ok(Event::Eof) => break,
            Err(err) => {
                warn!(error = %err, "Failed to parse indexer RSS XML response");
                return Err(IndexerError::InvalidXml(err.to_string()));
            }
            _ => {}
        }
    }

    Ok(releases)
}

fn handle_item_element_attrs(
    local: &str,
    e: &quick_xml::events::BytesStart<'_>,
    item: &mut PendingRssItem,
) {
    if local.eq_ignore_ascii_case("enclosure") {
        if let Some(u) = read_xml_attr(e, "url") {
            let trimmed = u.trim();
            if !trimmed.is_empty() {
                item.enclosure_url = trimmed.to_string();
            }
        }
        if item.size_bytes.is_none()
            && let Some(len) = read_xml_attr(e, "length").and_then(|s| s.trim().parse::<u64>().ok())
            && len > 0
        {
            item.size_bytes = Some(len);
        }
    } else if local.eq_ignore_ascii_case("attr")
        && let (Some(name), Some(value)) = (read_xml_attr(e, "name"), read_xml_attr(e, "value"))
    {
        let attr_name = name.trim().to_ascii_lowercase();
        let attr_val = value.trim();
        if attr_val.is_empty() {
            return;
        }
        match attr_name.as_str() {
            "category" => {
                if let Ok(cat) = attr_val.parse::<i32>()
                    && !item.categories.contains(&cat)
                {
                    item.categories.push(cat);
                }
            }
            "size" => {
                if let Ok(sz) = attr_val.parse::<u64>()
                    && sz > 0
                {
                    item.size_bytes = Some(sz);
                }
            }
            "seeders" => {
                if let Ok(n) = attr_val.parse::<i32>()
                    && n >= 0
                {
                    item.seeders = Some(n);
                }
            }
            "peers" => {
                if let Ok(n) = attr_val.parse::<i32>()
                    && n >= 0
                {
                    item.peers = Some(n);
                }
            }
            "leechers" => {
                if let Ok(n) = attr_val.parse::<i32>()
                    && n >= 0
                {
                    item.leechers = Some(n);
                }
            }
            "grabs" => {
                if let Ok(n) = attr_val.parse::<i32>()
                    && n >= 0
                {
                    item.grabs = Some(n);
                }
            }
            "infohash" => {
                if let Some(normalized) = normalize_infohash(attr_val) {
                    item.info_hash = Some(normalized);
                }
            }
            "magneturl" => {
                if item.magnet_attr.is_empty() {
                    item.magnet_attr = attr_val.to_string();
                }
            }
            "downloadvolumefactor" => {
                if let Ok(factor) = attr_val.parse::<f64>()
                    && factor.is_finite()
                {
                    item.download_volume_factor = Some(factor);
                    if factor <= 0.0 {
                        push_unique_flag(&mut item.flags, "G_Freeleech");
                    } else if (factor - 0.25).abs() < 0.01 {
                        push_unique_flag(&mut item.flags, "G_Freeleech75");
                    } else if (factor - 0.5).abs() < 0.01 {
                        push_unique_flag(&mut item.flags, "G_Halfleech");
                    } else if (factor - 0.75).abs() < 0.01 {
                        push_unique_flag(&mut item.flags, "G_Freeleech25");
                    }
                }
            }
            "uploadvolumefactor" => {
                if let Ok(factor) = attr_val.parse::<f64>()
                    && factor.is_finite()
                {
                    item.upload_volume_factor = Some(factor);
                    if factor >= 2.0 {
                        push_unique_flag(&mut item.flags, "G_DoubleUpload");
                    }
                }
            }
            "tag" | "tags" | "flag" | "flags" | "indexerflag" | "indexerflags" => {
                for part in attr_val.split([',', ';']) {
                    push_unique_flag(&mut item.flags, part);
                }
            }
            "language" => {
                item.language = Some(attr_val.to_string());
            }
            "imdb" | "imdbid" => {
                if let Some(digits) = normalize_imdb_digits(attr_val) {
                    item.imdb_id = Some(format!("tt{digits}"));
                }
            }
            "tmdbid" | "tmdb" => {
                if let Ok(id) = attr_val.parse::<i32>()
                    && id > 0
                {
                    item.tmdb_id = Some(id);
                }
            }
            "tvdbid" | "tvdb" => {
                if let Ok(id) = attr_val.parse::<i32>()
                    && id > 0
                {
                    item.tvdb_id = Some(id);
                }
            }
            _ => {}
        }
    }
}

fn parse_rss_datetime(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc2822(raw)
        .or_else(|_| DateTime::parse_from_rfc3339(raw))
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

fn finalize_rss_item(item: PendingRssItem, protocol: DownloadProtocol) -> Option<RawRelease> {
    let title = item.title.trim().to_string();
    let download_url = if !item.enclosure_url.is_empty() {
        item.enclosure_url
    } else if !item.link.is_empty() {
        item.link
    } else {
        item.magnet_attr.clone()
    };
    if title.is_empty() || download_url.trim().is_empty() {
        return None;
    }

    let guid = if item.guid.trim().is_empty() {
        download_url.clone()
    } else {
        item.guid
    };

    let info_hash = item
        .info_hash
        .or_else(|| extract_magnet_infohash(&download_url))
        .or_else(|| {
            (!item.magnet_attr.is_empty())
                .then(|| extract_magnet_infohash(&item.magnet_attr))
                .flatten()
        });

    let is_freeleech = item.download_volume_factor.is_some_and(|v| v <= 0.0)
        || item
            .flags
            .iter()
            .any(|f| f.eq_ignore_ascii_case("G_Freeleech"));

    let leechers = item.leechers.or_else(|| match (item.peers, item.seeders) {
        (Some(p), Some(s)) => Some(p.saturating_sub(s).max(0)),
        (Some(p), None) => Some(p),
        _ => None,
    });
    let peers = item.peers.or_else(|| match (item.seeders, leechers) {
        (Some(s), Some(l)) => Some(s.saturating_add(l)),
        (None, Some(l)) => Some(l),
        _ => None,
    });

    Some(RawRelease {
        guid,
        title,
        download_url,
        info_url: item.info_url,
        protocol,
        size_bytes: item.size_bytes,
        seeders: item.seeders,
        leechers,
        peers,
        grabs: item.grabs,
        info_hash,
        published_at: item.published_at,
        age_hours: item.age_hours,
        categories: item.categories,
        download_volume_factor: item.download_volume_factor,
        is_freeleech,
        flags: item.flags,
        language: item.language,
        imdb_id: item.imdb_id,
        tmdb_id: item.tmdb_id,
        tvdb_id: item.tvdb_id,
    })
}
