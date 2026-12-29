//! Anime fansub episode numbering, batch range (`01-12`), and bare season-folder episode parsers.
//!
//! Owns `AnimeEpMatch`, `parse_ep_or_range_prefix`, `extract_anime_episode_or_range`, and
//! `extract_bare_episode_number`. Does *not* own standard `SxxExx` parsing (`standard.rs`).
//! Invariant: guards against dates (`01-02-2024`), bit-depth tags (`8-10bit`), years (`1888..=2099`),
//! special keywords (`OVA 01`, `Part 02`), and O(N²) unclosed-delimiter scans.

use std::borrow::Cow;

use super::super::metadata::{extract_crc32, find_first_technical_token};
use super::super::types::strip_known_extension;

#[derive(Debug, Clone, Copy, Default)]
pub(in crate::parser) struct AnimeEpMatch {
    pub(in crate::parser) start: Option<i32>,
    pub(in crate::parser) end: Option<i32>,
    /// True only when matched via Pattern 3 (`[Group] Title 01 [1080p]`), so `title.rs` knows
    /// whether to trim the trailing numeric token from the title without mangling `Mob Psycho 100`.
    pub(in crate::parser) matched_by_trailing_number: bool,
}

/// Extract a bare episode number from a filename inside a season folder when no `SxxExx`
/// marker is present (e.g. `01 - Pilot.mkv`, `Ep 02 - Title.mkv`, `E03.mkv`, `04. Title.mkv`).
pub fn extract_bare_episode_number(raw_name: &str) -> Option<i32> {
    let stem = strip_known_extension(raw_name).trim();
    if stem.is_empty() {
        return None;
    }
    let upper = stem.to_ascii_uppercase();
    let bytes = upper.as_bytes();

    // Form 1: Leading `E01` / `EP01` / `EP 01` / `EPISODE 01`
    for prefix in ["EPISODE", "EP", "E"] {
        if let Some(rest) = upper.strip_prefix(prefix) {
            let trimmed = rest.trim_start_matches([' ', '.', '_', '-']);
            let digits: String = trimmed.chars().take_while(|c| c.is_ascii_digit()).collect();
            if (1..=3).contains(&digits.len())
                && let Ok(ep) = digits.parse::<i32>()
                && (0..=999).contains(&ep)
            {
                let after_idx = digits.len();
                if after_idx == trimmed.len()
                    || !trimmed.as_bytes()[after_idx].is_ascii_alphanumeric()
                {
                    return Some(ep);
                }
            }
        }
    }

    // Form 2: Leading 1-3 digit number followed by separator (`01 - Pilot`, `01. Pilot`, `01_Pilot`)
    if bytes[0].is_ascii_digit() {
        let mut j = 0;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if (1..=3).contains(&j)
            && (j == bytes.len() || matches!(bytes[j], b' ' | b'.' | b'_' | b'-'))
            && !(j + 1 < bytes.len() && bytes[j] == b'.' && bytes[j + 1].is_ascii_digit())
            && let Ok(ep) = upper[..j].parse::<i32>()
            && (0..=999).contains(&ep)
        {
            return Some(ep);
        }
    }

    let m = extract_anime_episode_or_range_inner(stem, true, None);
    if m.end.is_none() { m.start } else { None }
}

pub(in crate::parser) fn parse_ep_or_range_prefix(s: &str) -> Option<(i32, Option<i32>)> {
    let trimmed = s.trim_start_matches(['#', 'E', 'e']);
    let digit_len = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digit_len == 0 || digit_len > 4 {
        return None;
    }
    let start = trimmed[..digit_len].parse::<i32>().ok()?;
    let rest = &trimmed[digit_len..];
    let is_res_unit = rest
        .as_bytes()
        .first()
        .is_some_and(|b| matches!(b, b'p' | b'P' | b'i' | b'I'));
    let is_decimal = rest.as_bytes().first() == Some(&b'.')
        && rest.as_bytes().get(1).is_some_and(|b| b.is_ascii_digit());
    if is_res_unit || is_decimal || !(0..=2000).contains(&start) || (1888..=2099).contains(&start) {
        return None;
    }

    // Check for batch/range separator (`01-12`, `01~24`, `01 - 12`)
    let rest_trim = rest.trim_start();
    if let Some(after_sep) = rest_trim
        .strip_prefix('-')
        .or_else(|| rest_trim.strip_prefix('~'))
    {
        let after_sep = after_sep.trim_start().trim_start_matches(['#', 'E', 'e']);
        let end_len = after_sep.bytes().take_while(|b| b.is_ascii_digit()).count();
        let after_end = &after_sep[end_len..];
        let after_end_bytes = after_end.as_bytes();
        let end_is_res = after_end_bytes
            .first()
            .is_some_and(|b| matches!(b, b'p' | b'P' | b'i' | b'I'));
        let end_is_decimal = after_end_bytes.first() == Some(&b'.')
            && after_end_bytes.get(1).is_some_and(|b| b.is_ascii_digit());
        // Require valid boundary after range end so `(8-10bit)`, `(1-2GB)`, `(1-24fps)`,
        // and `(01-02-2024)` are never misread as anime episode ranges.
        let end_is_date_cont = after_end_bytes.first() == Some(&b'-')
            && after_end_bytes.get(1).is_some_and(|b| b.is_ascii_digit());
        let valid_end_after = after_end_bytes.is_empty()
            || (!after_end_bytes[0].is_ascii_alphanumeric() && !end_is_date_cont)
            || (after_end_bytes.len() >= 2
                && matches!(after_end_bytes[0], b'v' | b'V')
                && after_end_bytes[1].is_ascii_digit()
                && (after_end_bytes.len() == 2 || !after_end_bytes[2].is_ascii_alphanumeric()));

        if end_len > 0
            && end_len <= 4
            && !end_is_res
            && !end_is_decimal
            && valid_end_after
            && let Ok(end) = after_sep[..end_len].parse::<i32>()
            && end > start
            && (end - start) <= 2000
            && !(1888..=2099).contains(&end)
        {
            return Some((start, Some(end)));
        }
    }

    let valid_after = rest.is_empty()
        || !rest.as_bytes()[0].is_ascii_alphanumeric()
        || (rest.len() >= 2
            && matches!(rest.as_bytes()[0], b'v' | b'V')
            && rest.as_bytes()[1].is_ascii_digit()
            && (rest.len() == 2 || !rest.as_bytes()[2].is_ascii_alphanumeric()));

    if valid_after {
        Some((start, None))
    } else {
        None
    }
}

/// Returns `true` when `part` consists only of an episode/range/version number (allowing optional
/// space before `v2`) plus optional bracketed/parenthesized metadata.
fn is_pure_episode_segment(part: &str) -> bool {
    let trimmed = part.trim().trim_start_matches(['#', 'E', 'e']);
    let bytes = trimmed.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == 0 {
        return false;
    }
    // Optional `v2` or ` v2`
    let mut vi = i;
    while vi < bytes.len() && bytes[vi] == b' ' {
        vi += 1;
    }
    if vi + 1 < bytes.len() && matches!(bytes[vi], b'v' | b'V') && bytes[vi + 1].is_ascii_digit() {
        i = vi + 2;
    }
    let rest = trimmed[i..].trim_start();
    let rest = if let Some(after_sep) = rest.strip_prefix('-').or_else(|| rest.strip_prefix('~')) {
        let after_sep = after_sep.trim_start().trim_start_matches(['#', 'E', 'e']);
        let end_len = after_sep
            .bytes()
            .take_while(|b| b.is_ascii_digit())
            .count();
        let after_end = after_sep[end_len..].trim_start();
        let ab = after_end.as_bytes();
        if ab.len() >= 2 && matches!(ab[0], b'v' | b'V') && ab[1].is_ascii_digit() {
            after_end[2..].trim_start()
        } else {
            after_end
        }
    } else {
        rest
    };
    rest.is_empty() || matches!(rest.as_bytes()[0], b'(' | b'[' | b'{')
}

fn starts_with_ep_then_year(part: &str) -> bool {
    let trimmed = part.trim().trim_start_matches(['#', 'E', 'e']);
    let bytes = trimmed.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == 0 {
        return false;
    }
    if i + 1 < bytes.len() && matches!(bytes[i], b'v' | b'V') && bytes[i + 1].is_ascii_digit() {
        i += 2;
    }
    let rest = trimmed[i..].trim_start();
    let rb = rest.as_bytes();
    rb.len() >= 6
        && rb[0] == b'('
        && rb[5] == b')'
        && rb[1..5].iter().all(|b| b.is_ascii_digit())
        && rest[1..5]
            .parse::<i32>()
            .is_ok_and(|y| (1888..=2035).contains(&y))
}

fn has_bracketed_tech_marker(work: &str) -> bool {
    let bytes = work.as_bytes();
    let mut no_close_paren = false;
    let mut no_close_bracket = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if (b == b'(' && !no_close_paren) || (b == b'[' && !no_close_bracket) {
            let close = if b == b'(' { ')' } else { ']' };
            if let Some(rel_end) = work[i + 1..].find(close) {
                let inner = work[i + 1..i + 1 + rel_end].trim();
                if !inner.is_empty()
                    && find_first_technical_token(&inner.to_ascii_uppercase()).is_some()
                {
                    return true;
                }
                i += rel_end + 2;
                continue;
            } else if b == b'(' {
                no_close_paren = true;
            } else {
                no_close_bracket = true;
            }
        }
        i += 1;
    }
    false
}

pub(in crate::parser) fn extract_anime_episode_or_range(
    stem: &str,
    detected_year: Option<i32>,
) -> AnimeEpMatch {
    extract_anime_episode_or_range_inner(stem, false, detected_year)
}

fn extract_anime_episode_or_range_inner(
    stem: &str,
    allow_bare: bool,
    detected_year: Option<i32>,
) -> AnimeEpMatch {
    let normalized: Cow<'_, str> = if !stem.contains(' ') && stem.contains('_') {
        Cow::Owned(stem.replace('_', " "))
    } else {
        Cow::Borrowed(stem)
    };
    let work = normalized.as_ref();

    let has_leading_group = work.starts_with('[') && work.contains(']');
    let has_crc32 = extract_crc32(work).is_some();
    let has_fansub_markers = has_leading_group || has_crc32 || has_bracketed_tech_marker(work);

    // Pattern 1: `[SubsPlease] Title - 01 (1080p)` or multi-dash fansubs.
    let parts: Vec<&str> = work.split(" - ").collect();
    if parts.len() >= 2 {
        for (idx, part) in parts.iter().enumerate().skip(1) {
            let trimmed = part.trim();
            if starts_with_ep_then_year(trimmed) {
                continue;
            }
            if is_pure_episode_segment(trimmed)
                && let Some((start, end)) = parse_ep_or_range_prefix(trimmed)
            {
                let has_explicit_prefix = trimmed.starts_with(['#', 'E', 'e']);
                let digit_count = trimmed
                    .trim_start_matches(['#', 'E', 'e'])
                    .bytes()
                    .take_while(|b| b.is_ascii_digit())
                    .count();
                let has_following_segment = idx + 1 < parts.len();
                let fansub_ok = has_fansub_markers
                    && (!has_following_segment
                        || has_leading_group
                        || end.is_some()
                        || has_explicit_prefix
                        || digit_count >= 2);
                if allow_bare || fansub_ok || end.is_some() || has_explicit_prefix {
                    return AnimeEpMatch {
                        start: Some(start),
                        end,
                        matched_by_trailing_number: false,
                    };
                }
            }
        }
        if allow_bare || has_leading_group || has_crc32 {
            for part in parts.iter().skip(1).rev() {
                let trimmed = part.trim();
                if starts_with_ep_then_year(trimmed) {
                    continue;
                }
                if let Some((start, end)) = parse_ep_or_range_prefix(trimmed) {
                    return AnimeEpMatch {
                        start: Some(start),
                        end,
                        matched_by_trailing_number: false,
                    };
                }
            }
        }
    }

    // Pattern 2: Bracketed or parenthesized batch range `(01-12)` / `[01-24]` / `(01~12)`
    let bytes = work.as_bytes();
    let mut no_close_paren = false;
    let mut no_close_bracket = false;
    for i in 0..bytes.len() {
        let b = bytes[i];
        if (b == b'(' && !no_close_paren) || (b == b'[' && !no_close_bracket) {
            let close = if b == b'(' { ')' } else { ']' };
            if let Some(rel_end) = work[i + 1..].find(close) {
                let inner = work[i + 1..i + 1 + rel_end].trim();
                if let Some((start, Some(end))) = parse_ep_or_range_prefix(inner) {
                    return AnimeEpMatch {
                        start: Some(start),
                        end: Some(end),
                        matched_by_trailing_number: false,
                    };
                }
            } else if b == b'(' {
                no_close_paren = true;
            } else {
                no_close_bracket = true;
            }
        }
    }

    // Pattern 3: Leading `[SubGroup] Title 01 [1080p]` / `[SubGroup] Title 01v2 (1080p)`.
    // Guard against ` - ` titles, special/structural prefixes (`OVA 01`, `Part 02`), and years.
    if work.starts_with('[')
        && let Some(end) = work.find(']')
    {
        let rest = work[end + 1..].trim();
        let head = rest.split(['[', '(']).next().unwrap_or(rest).trim();
        if !head.contains(" - ") {
            let head_tokens: Vec<&str> = head.split_whitespace().collect();
            if head_tokens.len() >= 2
                && let Some(&last_tok) = head_tokens.last()
                && let Some((start, end_ep)) = parse_ep_or_range_prefix(last_tok)
                && detected_year != Some(start)
                && !head_tokens
                    .get(head_tokens.len() - 2)
                    .is_some_and(|prev| {
                        matches!(
                            prev.to_ascii_uppercase().as_str(),
                            "OVA"
                                | "OAD"
                                | "SP"
                                | "SPECIAL"
                                | "PART"
                                | "VOL"
                                | "VOLUME"
                                | "MOVIE"
                                | "NCOP"
                                | "NCED"
                        )
                    })
                && (end_ep.is_some()
                    || last_tok
                        .trim_start_matches(['#', 'E', 'e'])
                        .chars()
                        .take_while(|c| c.is_ascii_digit())
                        .count()
                        >= 2)
            {
                return AnimeEpMatch {
                    start: Some(start),
                    end: end_ep,
                    matched_by_trailing_number: true,
                };
            }
        }
    }

    AnimeEpMatch::default()
}
