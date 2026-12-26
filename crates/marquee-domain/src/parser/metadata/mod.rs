//! Technical release-metadata extractors (resolution, source, codecs, HDR, audio, edition, language, revision).
//!
//! Owns `find_first_technical_token`, `is_video_file`, `is_anime_extra_filename`, `extract_languages`,
//! `extract_year_with_pos`, `extract_crc32`, and submodules `tech`, `language`, and `edition`.
//! Does *not* own release-group extraction (`release_group.rs`) or episode parsing (`episodes/`).
//! Invariant: gates short/ambiguous metadata tokens strictly to `metadata_start..metadata_end`.

mod edition;
mod language;
mod tech;

use std::path::Path;

use super::release_group::extract_release_group;
use super::types::{VIDEO_EXTENSIONS, strip_known_extension, tokenize_alnum};

pub(super) use self::edition::{extract_edition, extract_revision_with_tokens};
pub use self::language::extract_languages;
pub(super) use self::language::extract_languages_with_tokens;
pub use self::tech::find_first_technical_token;
pub(super) use self::tech::{
    extract_audio_channels, extract_audio_codec, extract_bit_depth_with_tokens, extract_hdr_format,
    extract_quality_modifier, extract_quality_source, extract_resolution, extract_video_codec,
    is_tech_token,
};

/// Extract release year (`1888..=2035`) and its byte offset, avoiding CRC32 brackets,
/// bitrates (`2000kbps`), decade nouns (`1990s`), resolutions (`1920x1080`), sci-fi future years
/// (`2049`, `2077`), title-initial years (`1917`, `2001`), and group tags.
pub(super) fn extract_year_with_pos(
    stem: &str,
    post_group_start: usize,
    scan_end: usize,
) -> Option<(usize, i32)> {
    let bytes = stem.as_bytes();
    let limit = scan_end.min(bytes.len());

    // Pass 1: Prefer parenthesized year `(2024)` strictly before `limit`.
    let mut paren_before_limit = None;
    let mut paren_any = None;
    for i in post_group_start..bytes.len() {
        if bytes[i] == b'('
            && i + 5 < bytes.len()
            && bytes[i + 5] == b')'
            && bytes[i + 1..i + 5].iter().all(|b| b.is_ascii_digit())
            && let Ok(slice) = std::str::from_utf8(&bytes[i + 1..i + 5])
            && let Ok(y) = slice.parse::<i32>()
            && (1888..=2035).contains(&y)
        {
            paren_any = Some((i, y));
            if i < limit {
                paren_before_limit = Some((i, y));
            }
        }
    }
    if let Some(found) = paren_before_limit {
        return Some(found);
    }

    // Pass 2: Standalone 4-digit year strictly bounded by non-alphanumeric chars on both sides,
    // requiring `start > post_group_start` so title-initial years (`1917`, `2001`) are kept as
    // titles when no separate release year follows, skipping `[...]` bracketed tags (CRC32 checksums,
    // etc.), and stopping at `limit` (first tech/season marker).
    let mut found = None;
    let mut i = post_group_start;
    let mut bracket_depth = 0usize;
    while i < limit {
        match bytes[i] {
            b'[' => {
                bracket_depth += 1;
                i += 1;
                continue;
            }
            b']' => {
                bracket_depth = bracket_depth.saturating_sub(1);
                i += 1;
                continue;
            }
            _ => {}
        }
        if bracket_depth > 0 {
            i += 1;
            continue;
        }
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i - start == 4 && i <= limit {
                let left_ok =
                    start > post_group_start && !bytes[start - 1].is_ascii_alphanumeric();
                let right_ok = i == bytes.len() || !bytes[i].is_ascii_alphanumeric();
                if left_ok
                    && right_ok
                    && let Ok(y) = stem[start..i].parse::<i32>()
                    && (1888..=2035).contains(&y)
                {
                    found = Some((start, y));
                }
            }
        } else {
            i += 1;
        }
    }
    found.or(paren_any)
}

pub(super) fn extract_crc32(stem: &str) -> Option<String> {
    // Fansub CRC32 checksums appear as an 8-character hex token in brackets: `[A1B2C3D4]`
    let bytes = stem.as_bytes();
    let mut i = 0;
    let mut found = None;
    while i < bytes.len() {
        if (bytes[i] == b'[' || bytes[i] == b'(') && i + 9 < bytes.len() {
            let close = if bytes[i] == b'[' { b']' } else { b')' };
            if bytes[i + 9] == close
                && bytes[i + 1..i + 9].iter().all(|b| b.is_ascii_hexdigit())
            {
                let candidate = &stem[i + 1..i + 9];
                // Avoid pure-decimal numbers like dates `(20240101)` unless hex letters appear
                if candidate.chars().any(|c| c.is_ascii_alphabetic()) {
                    found = Some(candidate.to_ascii_uppercase());
                }
            }
        }
        i += 1;
    }
    found
}

/// Detect anime Blu-ray extras that should not be matched as numbered episodes
/// (`NCOP`, `NCED`, `Creditless Opening/Ending`, `PV`, `CM`, `Menu`).
pub fn is_anime_extra_filename(raw_name: &str) -> bool {
    let raw_stem = strip_known_extension(raw_name);
    let upper = raw_stem.to_ascii_uppercase();
    let tokens = tokenize_alnum(&upper);
    let first_tech_idx = find_first_technical_token(&upper);
    let trailing_group = extract_release_group(raw_stem, &tokens, first_tech_idx);
    is_anime_extra_with_group(raw_stem, trailing_group.as_deref())
}

#[inline]
fn is_token_delimited_extra(stem_bytes: &[u8], start: usize, end: usize) -> bool {
    let bracketed = start > 0
        && end < stem_bytes.len()
        && ((stem_bytes[start - 1] == b'[' && stem_bytes[end] == b']')
            || (stem_bytes[start - 1] == b'(' && stem_bytes[end] == b')'));
    let dash_prefixed = start >= 3 && &stem_bytes[start - 3..start] == b" - ";
    bracketed || dash_prefixed
}

pub(super) fn is_anime_extra_with_group(raw_stem: &str, trailing_group: Option<&str>) -> bool {
    let stem = raw_stem.to_ascii_lowercase();
    if stem.contains("creditless") || stem.contains("textless") {
        return true;
    }

    let bytes = stem.as_bytes();
    let mut spans: Vec<(&str, usize, usize)> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphanumeric() {
            let start = i;
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
                i += 1;
            }
            spans.push((&stem[start..i], start, i));
        } else {
            i += 1;
        }
    }

    // Never treat a trailing `-GROUP` release group (e.g. `...x264-CM`) as an anime extra.
    let trailing_group_lower = trailing_group.map(|g| g.to_ascii_lowercase());
    let last_idx = spans.len().saturating_sub(1);
    let has_anime_bracket = raw_stem.contains('[');

    for (idx, &(tok, start, end)) in spans.iter().enumerate() {
        if tok == "ncop"
            || tok == "nced"
            || (tok.starts_with("ncop") && tok[4..].bytes().all(|b| b.is_ascii_digit() || b == b'v'))
            || (tok.starts_with("nced") && tok[4..].bytes().all(|b| b.is_ascii_digit() || b == b'v'))
            || tok == "bdmenu"
            || tok == "dvdmenu"
        {
            return true;
        }

        if idx == last_idx && trailing_group_lower.as_deref() == Some(tok) {
            continue;
        }

        // Numbered `pv01`/`cm01` are unambiguously anime promo extras.
        let is_numbered_pv_cm = (tok.starts_with("pv") || tok.starts_with("cm"))
            && tok.len() > 2
            && tok.len() <= 4
            && tok[2..].bytes().all(|b| b.is_ascii_digit());
        if is_numbered_pv_cm {
            return true;
        }
        if tok == "pv" || tok == "cm" {
            // Skip physical measurements such as `5 cm per Second` or `100 cm`.
            let prev = idx.checked_sub(1).and_then(|p| spans.get(p)).map(|s| s.0);
            if tok == "cm" && prev.is_some_and(|p| p.bytes().all(|b| b.is_ascii_digit())) {
                continue;
            }
            let is_standalone = spans.len() == 1;
            let is_delimited = is_token_delimited_extra(bytes, start, end);
            if is_standalone || is_delimited || (has_anime_bracket && idx > 0) {
                return true;
            }
        }

        if tok == "menu" || tok == "menus" {
            let prev = idx.checked_sub(1).and_then(|p| spans.get(p)).map(|s| s.0);
            let next = spans.get(idx + 1).map(|s| s.0);
            let is_standalone = spans.len() == 1;
            let has_disc_prefix = matches!(prev, Some("bd" | "dvd" | "disc" | "bluray" | "bdmv"));
            let has_number_suffix = next
                .map(|n| !n.is_empty() && n.len() <= 2 && n.bytes().all(|b| b.is_ascii_digit()))
                .unwrap_or(false);
            let is_delimited_extra = is_token_delimited_extra(bytes, start, end);
            if is_standalone
                || has_disc_prefix
                || is_delimited_extra
                || (has_anime_bracket && has_number_suffix)
            {
                return true;
            }
        }
    }

    false
}

pub fn is_video_file(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    if !VIDEO_EXTENSIONS
        .iter()
        .any(|v| v.eq_ignore_ascii_case(ext))
    {
        return false;
    }

    // Ignore sample / trailer / unambiguous anime extra files using whole-token suffix matching
    // so titles like "Free Samples (2012).mkv", "Sample People (2000).mkv", or
    // "The.Trailer.Park.Boys.S01E01.1080p.mkv" are never skipped.
    let lower = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    let is_sample_leading_numbered = ["sample.", "sample-", "sample_", "sample "]
        .iter()
        .any(|prefix| {
            lower.strip_prefix(prefix).is_some_and(|rest| {
                !rest.is_empty() && rest.as_bytes()[0].is_ascii_digit()
            })
        });
    let is_sample_suffix = lower.ends_with(".sample")
        || lower.ends_with("-sample")
        || lower.ends_with("_sample");
    let is_scene_sample_group = tokens.len() >= 3
        && lower.rsplit_once('-').is_some_and(|(prefix, group)| {
            !group.is_empty()
                && group.bytes().all(|b| b.is_ascii_alphanumeric())
                && group.bytes().any(|b| b.is_ascii_alphabetic())
                && (prefix.ends_with(".sample")
                    || prefix.ends_with("-sample")
                    || prefix.ends_with("_sample"))
        });
    let has_tech_tokens = find_first_technical_token(&lower.to_ascii_uppercase()).is_some();
    let is_mid_stem_sample = has_tech_tokens
        && (lower.contains(".sample.")
            || lower.contains("-sample-")
            || lower.contains("_sample_")
            || lower.contains(".sample-")
            || lower.contains("-sample."));
    let is_sample = lower == "sample"
        || is_sample_leading_numbered
        || is_sample_suffix
        || is_scene_sample_group
        || is_mid_stem_sample;
    let is_trailer = lower == "trailer"
        || lower.ends_with(".trailer")
        || lower.ends_with("_trailer")
        || lower.ends_with(" - trailer")
        || (!has_tech_tokens && lower.ends_with("-trailer"));
    let is_unambiguous_extra = tokens.iter().any(|t| {
        *t == "ncop"
            || *t == "nced"
            || (t.starts_with("ncop") && t[4..].bytes().all(|b| b.is_ascii_digit() || b == b'v'))
            || (t.starts_with("nced") && t[4..].bytes().all(|b| b.is_ascii_digit() || b == b'v'))
            || *t == "bdmenu"
            || *t == "dvdmenu"
    }) || lower.contains("creditless")
        || lower.contains("textless");
    !(is_sample || is_trailer || is_unambiguous_extra)
}
