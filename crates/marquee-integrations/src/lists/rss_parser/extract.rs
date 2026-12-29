//! Bounded ID, title/year, safe poster `<img>`, and plain-text overview extraction for RSS/Atom feeds.
//!
//! Owns [`ExtractedIds`], [`infer_media_type_from_category`], [`scan_text_for_ids`],
//! [`parse_leading_imdb_id`], [`split_title_and_year`], [`extract_safe_img_src_from_html`],
//! and [`strip_html_for_overview`]. Does *not* own XML event streaming (`rss_parser::mod`).
//! Invariants: linear bounded scans (`<= 32 KiB` HTML poster scan, `<= 32` attr scans per `<img>`,
//! `<= 2048`-byte candidate cap prior to entity decoding), `<script>`/`<style>` body stripping,
//! and strict 7–12 digit IMDb ID validation.

use marquee_domain::MediaType;

use super::super::http_fetch::sanitize_https_poster_url;

const MAX_OVERVIEW_CHARS: usize = 500;
const MAX_HTML_IMG_SCAN_BYTES: usize = 32 * 1024;
const MAX_IMG_TAGS_SCANNED: usize = 64;
const MAX_SRC_SCANS_PER_TAG: usize = 32;
const MAX_CANDIDATE_URL_BYTES: usize = 2048;

#[derive(Default)]
pub(super) struct ExtractedIds {
    pub tmdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub tvdb_id: Option<i32>,
    pub inferred_media_type: Option<MediaType>,
}

pub(super) fn infer_media_type_from_category(raw: &str) -> Option<MediaType> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "movie" | "movies" | "film" | "films" => Some(MediaType::Movie),
        "show" | "shows" | "series" | "tv" | "tv show" | "tv shows" | "tv series" => {
            Some(MediaType::Series)
        }
        "anime" => Some(MediaType::Anime),
        _ => None,
    }
}

fn find_first_i32_after_needle(text: &str, lower: &str, needle: &str) -> Option<i32> {
    let mut offset = 0usize;
    while let Some(rel) = lower[offset..].find(needle) {
        let after = offset + rel + needle.len();
        if let Some(num) = parse_leading_positive_i32(&text[after..]) {
            return Some(num);
        }
        offset = after;
    }
    None
}

fn find_first_imdb_after_needle(text: &str, lower: &str, needle: &str) -> Option<String> {
    let mut offset = 0usize;
    while let Some(rel) = lower[offset..].find(needle) {
        let after = offset + rel + needle.len();
        if let Some(tt) = parse_leading_imdb_id(&text[after..]) {
            return Some(tt);
        }
        offset = after;
    }
    None
}

/// Scans a GUID, link, category, or description text for external media IDs (`imdb://`,
/// `tmdb://`, `tmdb://movie/`, `tmdb://tv/`, `tvdb://`, `imdb.com/title/tt...`,
/// `themoviedb.org/(movie|tv)/...`, `thetvdb.com/...`). Loops past non-numeric matches.
pub(super) fn scan_text_for_ids(text: &str, ids: &mut ExtractedIds, allow_bare_imdb: bool) {
    let lower = text.to_ascii_lowercase();

    // 1. Typed TMDB URN/scheme forms first (`tmdb://movie/603`, `tmdb://tv/1396`)
    for (needle, mt) in [
        ("tmdb://movie/", MediaType::Movie),
        ("themoviedb://movie/", MediaType::Movie),
        ("tmdb://tv/", MediaType::Series),
        ("themoviedb://tv/", MediaType::Series),
    ] {
        if let Some(num) = find_first_i32_after_needle(text, &lower, needle) {
            if ids.tmdb_id.is_none() {
                ids.tmdb_id = Some(num);
            }
            if ids.inferred_media_type.is_none() {
                ids.inferred_media_type = Some(mt);
            }
        }
    }

    // 2. Untyped URN / scheme-style IDs (Plex RSS, custom feeds): `tmdb://123`, `tvdb://456`, `imdb://tt1234567`
    for prefix in ["tmdb://", "themoviedb://"] {
        if ids.tmdb_id.is_none()
            && let Some(num) = find_first_i32_after_needle(text, &lower, prefix)
        {
            ids.tmdb_id = Some(num);
        }
    }
    for prefix in ["tvdb://", "thetvdb://"] {
        if ids.tvdb_id.is_none()
            && let Some(num) = find_first_i32_after_needle(text, &lower, prefix)
        {
            ids.tvdb_id = Some(num);
        }
    }
    if ids.imdb_id.is_none()
        && let Some(tt) = find_first_imdb_after_needle(text, &lower, "imdb://")
    {
        ids.imdb_id = Some(tt);
    }

    // 3. Canonical web URLs: `themoviedb.org/movie/603`, `themoviedb.org/tv/1396`, `imdb.com/title/tt...`
    for (needle, mt) in [
        ("themoviedb.org/movie/", MediaType::Movie),
        ("themoviedb.org/tv/", MediaType::Series),
    ] {
        if let Some(num) = find_first_i32_after_needle(text, &lower, needle) {
            if ids.tmdb_id.is_none() {
                ids.tmdb_id = Some(num);
            }
            if ids.inferred_media_type.is_none() {
                ids.inferred_media_type = Some(mt);
            }
        }
    }
    if ids.imdb_id.is_none()
        && let Some(tt) = find_first_imdb_after_needle(text, &lower, "imdb.com/title/")
    {
        ids.imdb_id = Some(tt);
    }
    for (needle, mt) in [
        ("thetvdb.com/dereferrer/series/", MediaType::Series),
        ("thetvdb.com/series/", MediaType::Series),
        ("thetvdb.com/dereferrer/movie/", MediaType::Movie),
        ("thetvdb.com/movies/", MediaType::Movie),
    ] {
        if let Some(num) = find_first_i32_after_needle(text, &lower, needle) {
            if ids.tvdb_id.is_none() {
                ids.tvdb_id = Some(num);
            }
            if ids.inferred_media_type.is_none() {
                ids.inferred_media_type = Some(mt);
            }
        }
    }

    // 4. Bare `tt\d{7,12}` token inside `<guid>` or `<category>` (e.g. IMDb RSS feeds)
    if allow_bare_imdb && ids.imdb_id.is_none() {
        ids.imdb_id = find_bounded_imdb_id(text);
    }
}

fn parse_leading_positive_i32(rest: &str) -> Option<i32> {
    let digits_len = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits_len == 0 || digits_len > 10 {
        return None;
    }
    rest[..digits_len].parse::<i32>().ok().filter(|&n| n > 0)
}

/// Validates a leading `tt\d{7,12}` IMDb identifier (real IMDb titles are always >= 7 digits).
pub(crate) fn parse_leading_imdb_id(rest: &str) -> Option<String> {
    let bytes = rest.as_bytes();
    if bytes.len() < 9 || !bytes[..2].eq_ignore_ascii_case(b"tt") {
        return None;
    }
    let digit_count = bytes[2..].iter().take_while(|b| b.is_ascii_digit()).count();
    if !(7..=12).contains(&digit_count) {
        return None;
    }
    let next_byte = bytes.get(2 + digit_count).copied();
    if next_byte.is_some_and(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    Some(format!("tt{}", &rest[2..2 + digit_count]))
}

fn find_bounded_imdb_id(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 9 <= bytes.len() {
        let prev_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        if prev_ok
            && bytes[i..i + 2].eq_ignore_ascii_case(b"tt")
            && let Some(tt) = parse_leading_imdb_id(&text[i..])
        {
            return Some(tt);
        }
        i += 1;
    }
    None
}

/// Extracts a trailing `(YYYY)` year from an RSS item title (e.g. `"The Matrix (1999)"` ->
/// `("The Matrix", Some(1999))`), or leaves the title intact if absent.
pub(crate) fn split_title_and_year(raw: &str) -> (String, Option<i32>) {
    let trimmed = raw.trim();
    if trimmed.ends_with(')')
        && let Some(open_idx) = trimmed.rfind('(')
    {
        let inner = trimmed[open_idx + 1..trimmed.len() - 1].trim();
        if inner.len() == 4
            && inner.bytes().all(|b| b.is_ascii_digit())
            && let Ok(y) = inner.parse::<i32>()
            && (1880..=2100).contains(&y)
        {
            let head = trimmed[..open_idx].trim();
            if !head.is_empty() {
                return (head.to_string(), Some(y));
            }
        }
    }
    (trimmed.to_string(), None)
}

fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    if max_bytes >= s.len() {
        return s.len();
    }
    let mut idx = max_bytes;
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn decode_url_amp_entities(candidate: &str) -> String {
    candidate
        .replace("&amp;", "&")
        .replace("&AMP;", "&")
        .replace("&#38;", "&")
        .replace("&#x26;", "&")
        .replace("&#X26;", "&")
}

/// Safely extracts the first `https://` `<img src="...">` URL from bounded HTML description text
/// without executing or building an untrusted DOM (linear bounded scan, immune to O(N^2) DoS).
pub(super) fn extract_safe_img_src_from_html(html: &str) -> Option<String> {
    let bounded = &html[..floor_char_boundary(html, MAX_HTML_IMG_SCAN_BYTES)];
    let lower = bounded.to_ascii_lowercase();
    let lower_bytes = lower.as_bytes();
    let mut search_from = 0usize;
    let mut img_tags_scanned = 0usize;

    while img_tags_scanned < MAX_IMG_TAGS_SCANNED
        && let Some(rel_img) = lower[search_from..].find("<img")
    {
        let img_start = search_from + rel_img + 4;
        let next_byte = lower_bytes.get(img_start).copied();
        if !matches!(next_byte, Some(b' ' | b'\t' | b'\r' | b'\n' | b'/')) {
            search_from = img_start;
            continue;
        }
        img_tags_scanned += 1;
        let tag_end = lower[img_start..]
            .find('>')
            .map(|e| img_start + e)
            .unwrap_or(bounded.len());
        let tag_slice = &bounded[img_start..tag_end];
        let tag_lower = &lower[img_start..tag_end];
        let mut attr_search = 0usize;
        let mut attr_scans = 0usize;

        while attr_scans < MAX_SRC_SCANS_PER_TAG
            && let Some(rel_src) = tag_lower[attr_search..].find("src=")
        {
            attr_scans += 1;
            let src_pos = attr_search + rel_src;
            let boundary_ok = src_pos == 0
                || tag_lower.as_bytes()[src_pos - 1].is_ascii_whitespace()
                || tag_lower.as_bytes()[src_pos - 1] == b'/';
            attr_search = src_pos + 4;
            if !boundary_ok {
                continue;
            }
            let after_eq = tag_slice[src_pos + 4..].trim_start();
            let raw_url = if let Some(rest) = after_eq.strip_prefix('"') {
                rest.split('"').next()
            } else if let Some(rest) = after_eq.strip_prefix('\'') {
                rest.split('\'').next()
            } else {
                after_eq
                    .split(|c: char| c.is_whitespace() || matches!(c, '>' | '"' | '\'' | '<'))
                    .next()
                    .map(|t| {
                        // Strip self-closing `/>` slash when an unquoted value reaches tag end.
                        if after_eq[t.len()..].trim().is_empty() {
                            t.strip_suffix('/').unwrap_or(t)
                        } else {
                            t
                        }
                    })
            };
            if let Some(candidate) = raw_url
                && candidate.len() <= MAX_CANDIDATE_URL_BYTES
            {
                let decoded = decode_url_amp_entities(candidate);
                if let Some(safe) = sanitize_https_poster_url(&decoded) {
                    return Some(safe);
                }
            }
        }
        search_from = tag_end.saturating_add(1);
        if search_from >= bounded.len() {
            break;
        }
    }
    None
}

fn tag_name_matches(tag_buf: &str, expected: &str) -> bool {
    let trimmed = tag_buf.trim_start();
    let name: String = trimmed
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == ':' || *c == '-')
        .collect();
    name.eq_ignore_ascii_case(expected)
}

/// Strips HTML tags (plus `<script>` / `<style>` element bodies) and normalizes whitespace
/// incrementally, halting once `MAX_OVERVIEW_CHARS` characters have been emitted.
pub(super) fn strip_html_for_overview(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(MAX_OVERVIEW_CHARS.min(raw.len()));
    let mut out_chars = 0usize;
    let mut pending_space = false;
    let mut in_tag = false;
    let mut tag_buf = String::new();
    let mut skip_block: Option<&'static str> = None;

    for ch in raw.chars() {
        if in_tag {
            if ch == '>' {
                in_tag = false;
                let trimmed = tag_buf.trim();
                if let Some(expected) = skip_block {
                    if let Some(rest) = trimmed.strip_prefix('/')
                        && tag_name_matches(rest, expected)
                    {
                        skip_block = None;
                    }
                } else if !trimmed.starts_with('/') && !trimmed.ends_with('/') {
                    if tag_name_matches(trimmed, "script") {
                        skip_block = Some("script");
                    } else if tag_name_matches(trimmed, "style") {
                        skip_block = Some("style");
                    }
                }
                tag_buf.clear();
                if skip_block.is_none() && out_chars > 0 {
                    pending_space = true;
                }
            } else if tag_buf.len() < 64 {
                tag_buf.push(ch);
            }
            continue;
        }

        if ch == '<' {
            in_tag = true;
            tag_buf.clear();
            continue;
        }
        if skip_block.is_some() {
            continue;
        }
        if ch.is_whitespace() {
            if out_chars > 0 {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            if out_chars + 1 >= MAX_OVERVIEW_CHARS {
                break;
            }
            out.push(' ');
            out_chars += 1;
            pending_space = false;
        }
        if out_chars >= MAX_OVERVIEW_CHARS {
            break;
        }
        out.push(ch);
        out_chars += 1;
        if out_chars >= MAX_OVERVIEW_CHARS {
            break;
        }
    }

    if out.is_empty() { None } else { Some(out) }
}
