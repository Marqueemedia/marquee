//! Pure Newznab/Torznab URL building, category resolution, query sanitization, and flag normalization.
//!
//! Owns `build_api_url_with_path`, `resolve_search_categories`, `sanitize_indexer_search_query`,
//! `append_movie_year_if_missing`, `normalize_torznab_flag`, `select_media_ids`,
//! `merge_unique_releases`, and IMDb/date helpers. Does *not* perform HTTP requests
//! (`client::mod`) or XML parsing (`client::xml`).

use std::collections::HashSet;

use url::Url;

use crate::indexers::{IndexerCapabilities, RawRelease, SearchQueryParams};

/// Construct a full Newznab/Torznab endpoint URL given `base_url` and an optional custom `api_path`.
/// Preserves existing query/fragment components on `base_url` and avoids double-appending `api_path`.
pub fn build_api_url_with_path(base_url: &str, api_path: Option<&str>) -> String {
    let raw_base = base_url.trim();
    let raw_path = api_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("/api");
    let clean_path = if raw_path.starts_with('/') {
        raw_path.trim_end_matches('/').to_string()
    } else {
        format!("/{}", raw_path.trim_end_matches('/'))
    };

    if let Ok(mut parsed) = Url::parse(raw_base) {
        let cur_path = parsed.path().trim_end_matches('/');
        if !clean_path.is_empty() && !cur_path.ends_with(&clean_path) {
            let next_path = if cur_path.is_empty() {
                clean_path
            } else {
                format!("{cur_path}{clean_path}")
            };
            parsed.set_path(&next_path);
        }
        let mut s = parsed.to_string();
        if parsed.query().is_none() && parsed.fragment().is_none() {
            s = s.trim_end_matches('/').to_string();
        }
        return s;
    }

    let base = raw_base.trim_end_matches('/');
    if clean_path.is_empty() || base.ends_with(&clean_path) {
        base.to_string()
    } else {
        format!("{base}{clean_path}")
    }
}

/// Filter configured indexer categories to those appropriate for the requested search type,
/// preferring explicit query categories if provided.
pub fn resolve_search_categories(
    explicit: &[i32],
    configured: &[i32],
    search_type: &str,
) -> Vec<i32> {
    if !explicit.is_empty() {
        return explicit.to_vec();
    }
    let filtered: Vec<i32> = configured
        .iter()
        .copied()
        .filter(|&cat| match search_type {
            "movie" => (2000..3000).contains(&cat) || cat >= 100_000,
            "tvsearch" => (5000..6000).contains(&cat) || cat >= 100_000,
            _ => {
                (2000..3000).contains(&cat) || (5000..6000).contains(&cat) || cat >= 100_000
            }
        })
        .collect();
    if matches!(search_type, "movie" | "tvsearch") {
        // Never fall back to the opposite media type's category band (e.g. 5000 on movie search
        // or 2000 on tvsearch); returning empty omits `cat=` so the indexer can apply its default.
        filtered
    } else if filtered.is_empty() {
        configured.to_vec()
    } else {
        filtered
    }
}

fn fold_latin_diacritic(ch: char) -> Option<&'static str> {
    match ch {
        'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' | 'Ā' | 'Ă' | 'Ą' => Some("A"),
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => Some("a"),
        'Æ' => Some("Ae"),
        'æ' => Some("ae"),
        'Ç' | 'Ć' | 'Ĉ' | 'Ċ' | 'Č' => Some("C"),
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => Some("c"),
        'Ð' | 'Ď' | 'Đ' => Some("D"),
        'ð' | 'ď' | 'đ' => Some("d"),
        'È' | 'É' | 'Ê' | 'Ë' | 'Ē' | 'Ĕ' | 'Ė' | 'Ę' | 'Ě' => Some("E"),
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => Some("e"),
        'Ĝ' | 'Ğ' | 'Ġ' | 'Ģ' => Some("G"),
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => Some("g"),
        'Ĥ' | 'Ħ' => Some("H"),
        'ĥ' | 'ħ' => Some("h"),
        'Ì' | 'Í' | 'Î' | 'Ï' | 'Ĩ' | 'Ī' | 'Ĭ' | 'Į' | 'İ' => Some("I"),
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => Some("i"),
        'Ĵ' => Some("J"),
        'ĵ' => Some("j"),
        'Ķ' => Some("K"),
        'ķ' => Some("k"),
        'Ĺ' | 'Ļ' | 'Ľ' | 'Ŀ' | 'Ł' => Some("L"),
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => Some("l"),
        'Ñ' | 'Ń' | 'Ņ' | 'Ň' => Some("N"),
        'ñ' | 'ń' | 'ņ' | 'ň' => Some("n"),
        'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'Ø' | 'Ō' | 'Ŏ' | 'Ő' => Some("O"),
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => Some("o"),
        'Œ' => Some("Oe"),
        'œ' => Some("oe"),
        'Ŕ' | 'Ŗ' | 'Ř' => Some("R"),
        'ŕ' | 'ŗ' | 'ř' => Some("r"),
        'Ś' | 'Ŝ' | 'Ş' | 'Š' => Some("S"),
        'ś' | 'ŝ' | 'ş' | 'š' => Some("s"),
        'ß' | 'ẞ' => Some("ss"),
        'Ţ' | 'Ť' | 'Ŧ' => Some("T"),
        'ţ' | 'ť' | 'ŧ' => Some("t"),
        'Þ' => Some("Th"),
        'þ' => Some("th"),
        'Ù' | 'Ú' | 'Û' | 'Ü' | 'Ũ' | 'Ū' | 'Ŭ' | 'Ů' | 'Ű' | 'Ų' => Some("U"),
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => Some("u"),
        'Ŵ' => Some("W"),
        'ŵ' => Some("w"),
        'Ý' | 'Ŷ' | 'Ÿ' => Some("Y"),
        'ý' | 'ÿ' | 'ŷ' => Some("y"),
        'Ź' | 'Ż' | 'Ž' => Some("Z"),
        'ź' | 'ż' | 'ž' => Some("z"),
        _ => None,
    }
}

/// Sanitize a media title into an indexer-friendly Newznab/Torznab text query (`q=`).
///
/// Scene and P2P release names omit colons, apostrophes, and most punctuation, fold Latin
/// diacritics to ASCII, and normalize `&` to `and` (e.g. `Dungeons & Dragons: Honor Among Thieves`
/// -> `Dungeons and Dragons Honor Among Thieves`, `Pokémon` -> `Pokemon`). Sending raw `:`, `&`,
/// `'`, diacritics, or query-syntax operators (`-`, `(`, `)`, `*`, `"`) directly in `q=` breaks
/// full-text matching on many Newznab/Torznab backends and dramatically reduces hit counts.
///
/// Preserves non-Latin Unicode scripts (CJK, Cyrillic, Greek, etc.) and decimal dots between
/// ASCII digits (e.g. `2.0`). If sanitization would empty a non-empty string (e.g.
/// punctuation-only titles), falls back to the trimmed original input.
pub fn sanitize_indexer_search_query(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let chars: Vec<char> = trimmed.chars().collect();
    let mut out = String::with_capacity(trimmed.len() + 8);
    for (idx, &ch) in chars.iter().enumerate() {
        match ch {
            // Strip apostrophes/single quotes and Unicode combining diacritical marks (NFD)
            // without inserting spaces (`Ocean's` -> `Oceans`, `e\u{0301}` -> `e`).
            '\'' | '’' | '‘' | '`' | 'ʼ' | '\u{0300}'..='\u{036F}' => {}
            // Expand ampersands to `and` (`Dungeons & Dragons` -> `Dungeons and Dragons`).
            '&' | '＆' => out.push_str(" and "),
            // Keep decimal dots strictly between ASCII digits (`2.0`, `3.33`); split `Mr. Robot`.
            '.' => {
                let prev_digit = idx > 0 && chars[idx - 1].is_ascii_digit();
                let next_digit = idx + 1 < chars.len() && chars[idx + 1].is_ascii_digit();
                if prev_digit && next_digit {
                    out.push('.');
                } else {
                    out.push(' ');
                }
            }
            // Replace search-breaking punctuation, dashes, brackets, and query operators with space.
            ':' | '：' | '-' | '–' | '—' | '−' | '/' | '\\' | '(' | ')' | '[' | ']' | '{' | '}'
            | '<' | '>' | ',' | ';' | '!' | '?' | '"' | '“' | '”' | '*' | '+' | '=' | '~' | '^'
            | '|' | '@' | '#' | '$' | '%' | '_' | '·' | '•' | '…' | '¡' | '¿' | '！' | '？'
            | '，' | '；' | '（' | '）' | '【' | '】' | '「' | '」' | '『' | '』' => {
                out.push(' ');
            }
            _ => {
                if let Some(folded) = fold_latin_diacritic(ch) {
                    out.push_str(folded);
                } else {
                    out.push(ch);
                }
            }
        }
    }

    let collapsed = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        trimmed.to_string()
    } else {
        collapsed
    }
}

/// Normalize Torznab/Newznab freeleech & indexer flags to canonical TRaSH / Marquee tokens.
pub fn normalize_torznab_flag(raw: &str) -> String {
    let trimmed = raw.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "freeleech" | "g_freeleech" | "fl" => "G_Freeleech".to_string(),
        "halfleech" | "g_halfleech" | "freeleech50" => "G_Halfleech".to_string(),
        "freeleech75" | "g_freeleech75" => "G_Freeleech75".to_string(),
        "freeleech25" | "g_freeleech25" => "G_Freeleech25".to_string(),
        "doubleupload" | "double_upload" | "g_doubleupload" | "2x" => "G_DoubleUpload".to_string(),
        "internal" | "g_internal" | "hdb_internal" | "ahd_internal" => "G_Internal".to_string(),
        "scene" | "g_scene" => "G_Scene".to_string(),
        "nuked" | "g_nuked" => "G_Nuked".to_string(),
        "ptp_golden" | "golden" | "golden_popcorn" => "PTP_Golden".to_string(),
        "ptp_approved" | "approved" => "PTP_Approved".to_string(),
        _ => trimmed.to_string(),
    }
}

pub(super) const MAX_ITEM_FLAGS: usize = 64;

pub(super) fn push_unique_flag(flags: &mut Vec<String>, raw: &str) {
    if flags.len() >= MAX_ITEM_FLAGS {
        return;
    }
    let norm = normalize_torznab_flag(raw);
    if !norm.is_empty() && !flags.iter().any(|f| f.eq_ignore_ascii_case(&norm)) {
        flags.push(norm);
    }
}

pub(super) fn parse_daily_air_date(raw: Option<&str>) -> Option<(&str, &str, &str)> {
    let trimmed = raw?.trim();
    let mut parts = trimmed.split('-');
    let y = parts.next()?;
    let m = parts.next()?;
    let d = parts.next()?;
    if parts.next().is_some()
        || y.len() != 4
        || m.len() != 2
        || d.len() != 2
        || !y.bytes().all(|b| b.is_ascii_digit())
        || !m.bytes().all(|b| b.is_ascii_digit())
        || !d.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let year_num: u32 = y.parse().ok()?;
    let month_num: u32 = m.parse().ok()?;
    let day_num: u32 = d.parse().ok()?;
    if !(1888..=2200).contains(&year_num)
        || !(1..=12).contains(&month_num)
        || !(1..=31).contains(&day_num)
    {
        return None;
    }
    Some((y, m, d))
}

pub(super) fn append_movie_year_if_missing(title: &str, year: Option<i32>) -> String {
    if let Some(y) = year.filter(|&y| (1888..=2200).contains(&y)) {
        let year_str = y.to_string();
        if !title.contains(&year_str) {
            return format!("{title} {year_str}");
        }
    }
    title.to_string()
}

pub(super) fn select_media_ids(
    search_type: &str,
    query: &SearchQueryParams,
    caps: Option<&IndexerCapabilities>,
) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    match search_type {
        "movie" => {
            let params = caps.map(|c| c.movie_search_params.as_slice()).unwrap_or(&[]);
            let allow_imdb = params.is_empty()
                || params.iter().any(|p| p.eq_ignore_ascii_case("imdbid"));
            let allow_tmdb = params.is_empty()
                || params.iter().any(|p| p.eq_ignore_ascii_case("tmdbid"));
            if allow_imdb
                && let Some(imdb) = query.imdb_id.as_deref().map(str::trim).filter(|s| !s.is_empty())
                && let Some(digits) = normalize_imdb_digits(imdb)
            {
                out.push(("imdbid", digits.to_string()));
            }
            if allow_tmdb && let Some(tmdb) = query.tmdb_id.filter(|&id| id > 0) {
                out.push(("tmdbid", tmdb.to_string()));
            }
        }
        "tvsearch" => {
            let params = caps.map(|c| c.tv_search_params.as_slice()).unwrap_or(&[]);
            let allow_tvdb = params.is_empty()
                || params.iter().any(|p| p.eq_ignore_ascii_case("tvdbid"));
            let allow_tmdb = params.is_empty()
                || params.iter().any(|p| p.eq_ignore_ascii_case("tmdbid"));
            let allow_imdb = params.is_empty()
                || params.iter().any(|p| p.eq_ignore_ascii_case("imdbid"));
            let allow_anidb = params.iter().any(|p| p.eq_ignore_ascii_case("anidbid"));
            let allow_anilist = params.iter().any(|p| p.eq_ignore_ascii_case("anilistid"));
            if allow_tvdb && let Some(tvdb) = query.tvdb_id.filter(|&id| id > 0) {
                out.push(("tvdbid", tvdb.to_string()));
            }
            if allow_tmdb && let Some(tmdb) = query.tmdb_id.filter(|&id| id > 0) {
                out.push(("tmdbid", tmdb.to_string()));
            }
            if allow_imdb
                && let Some(imdb) = query.imdb_id.as_deref().map(str::trim).filter(|s| !s.is_empty())
                && let Some(digits) = normalize_imdb_digits(imdb)
            {
                out.push(("imdbid", digits.to_string()));
            }
            if allow_anidb && let Some(anidb) = query.anidb_id.filter(|&id| id > 0) {
                out.push(("anidbid", anidb.to_string()));
            }
            if allow_anilist && let Some(anilist) = query.anilist_id.filter(|&id| id > 0) {
                out.push(("anilistid", anilist.to_string()));
            }
        }
        _ => {}
    }
    out
}

pub(super) fn merge_unique_releases(base: &mut Vec<RawRelease>, extra: Vec<RawRelease>) {
    let mut seen_guids: HashSet<String> = base
        .iter()
        .map(|r| r.guid.trim().to_ascii_lowercase())
        .collect();
    let mut seen_hashes: HashSet<String> = base
        .iter()
        .filter_map(|r| r.info_hash.as_deref().map(|h| h.trim().to_ascii_lowercase()))
        .collect();
    for rel in extra {
        let g = rel.guid.trim().to_ascii_lowercase();
        let hash_dup = rel
            .info_hash
            .as_deref()
            .is_some_and(|h| seen_hashes.contains(&h.trim().to_ascii_lowercase()));
        if hash_dup || !seen_guids.insert(g) {
            continue;
        }
        if let Some(ref h) = rel.info_hash {
            seen_hashes.insert(h.trim().to_ascii_lowercase());
        }
        base.push(rel);
    }
}

pub(super) fn normalize_imdb_digits(raw: &str) -> Option<&str> {
    let digits = raw
        .trim()
        .strip_prefix("tt")
        .or_else(|| raw.trim().strip_prefix("TT"))
        .or_else(|| raw.trim().strip_prefix("Tt"))
        .or_else(|| raw.trim().strip_prefix("tT"))
        .unwrap_or_else(|| raw.trim())
        .trim();
    if !digits.is_empty()
        && digits.len() <= 12
        && digits.bytes().all(|b| b.is_ascii_digit())
        && !digits.bytes().all(|b| b == b'0')
    {
        Some(digits)
    } else {
        None
    }
}
