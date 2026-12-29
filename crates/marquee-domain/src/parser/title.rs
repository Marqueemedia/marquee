//! Clean media-title extraction by truncating release stems at structural and technical boundaries.
//!
//! Owns `extract_clean_title_fast`, stripping leading `[Group]` tags, season/air-date/year
//! markers, anime episode separators, and parenthesized technical metadata. Does *not* own
//! marker detection (`episodes.rs`, `metadata.rs`) or sort-title normalization (`types.rs`).
//! Invariant: preserves year-prefixed titles (`2001 A Space Odyssey`) and hyphenated movie titles unless an anime episode matched.

use super::episodes::{find_season_marker, parse_ep_or_range_prefix};
use super::metadata::find_first_technical_token;

#[allow(clippy::too_many_arguments)]
pub(super) fn extract_clean_title_fast(
    stem: &str,
    year_idx: Option<usize>,
    season_idx: Option<usize>,
    air_date_idx: Option<usize>,
    precomputed_tech_idx: Option<usize>,
    has_anime_ep: bool,
    strip_trailing_anime_number: bool,
) -> String {
    let mut working = stem;
    let mut had_leading_group = false;
    let mut trimmed_left = 0usize;

    // Strip leading `[Group]` tag if present
    if working.starts_with('[')
        && let Some(end) = working.find(']')
    {
        let after = working[end + 1..].trim_start();
        trimmed_left = stem.len() - after.len();
        working = after.trim_end();
        had_leading_group = true;
    }

    // Truncate at daily air date offset
    if let Some(raw_ad_idx) = air_date_idx
        && let Some(rel) = raw_ad_idx.checked_sub(trimmed_left)
        && rel > 1
        && rel <= working.len()
        && working.is_char_boundary(rel)
    {
        working = &working[..rel];
    }

    // Truncate at SxxExx / season marker if TV (offset-adjusted if leading `[Group]` was stripped)
    if let Some(raw_s_idx) = season_idx {
        if let Some(rel) = raw_s_idx.checked_sub(trimmed_left)
            && rel <= working.len()
            && working.is_char_boundary(rel)
        {
            working = &working[..rel];
        } else {
            let upper = working.to_ascii_uppercase();
            if let Some(idx) = find_season_marker(&upper) {
                working = &working[..idx];
            }
        }
    }

    // Truncate at verified `year_idx` (never re-scanning via `rfind` which could hit trailing group tags,
    // and never truncating at rel == 0 so titles starting with a year like `2001 A Space Odyssey` stay intact).
    if let Some(raw_y_idx) = year_idx
        && let Some(rel) = raw_y_idx.checked_sub(trimmed_left)
        && rel > 0
        && rel <= working.len()
        && working.is_char_boundary(rel)
    {
        working = &working[..rel];
    }

    // Truncate at ` - <num>` / `_-_<num>` only when an anime/season episode was actually detected
    // so hyphenated movie titles (`Mission Impossible - 3`, `Dune - 2 - Part Two`) stay intact.
    if has_anime_ep {
        let mut ep_dash_cut = None;
        for (idx, _) in working.match_indices(" - ") {
            let after = working[idx + 3..].trim();
            if parse_ep_or_range_prefix(after).is_some() {
                ep_dash_cut = Some(idx);
                break;
            }
        }
        if let Some(idx) = ep_dash_cut {
            working = &working[..idx];
        }

        // Also handle underscore-delimited fansubs (`One_Piece_-_1000`)
        if !working.contains(' ')
            && let Some(idx) = working.find("_-_")
            && parse_ep_or_range_prefix(working[idx + 3..].trim_start_matches('_')).is_some()
        {
            working = &working[..idx];
        }
    }

    // Truncate at first `[` or `{` (allow idx >= 1 so 1-char titles like `X[1080p]` strip `[` cleanly)
    for ch in ['[', '{'] {
        if let Some(idx) = working.find(ch)
            && idx >= 1
        {
            working = &working[..idx];
        }
    }

    // Truncate at the first parenthesized technical/batch/dual-audio metadata span
    // (scanning past legitimate title parens like `(US)` or `(TV)`).
    let mut scan_from = 0usize;
    while let Some(rel_open) = working[scan_from..].find('(') {
        let idx = scan_from + rel_open;
        if idx < 1 {
            scan_from = idx + 1;
            continue;
        }
        let Some(rel_end) = working[idx + 1..].find(')') else {
            break;
        };
        let inner = working[idx + 1..idx + 1 + rel_end].trim();
        let inner_upper = inner.to_ascii_uppercase();
        if inner.is_empty()
            || parse_ep_or_range_prefix(inner).is_some()
            || find_first_technical_token(&inner_upper).is_some()
            || inner_upper.contains("DUAL")
            || inner_upper.contains("BATCH")
            || inner_upper.contains("BD")
            || inner_upper.contains("1280X720")
            || inner_upper.contains("1920X1080")
        {
            working = &working[..idx];
            break;
        }
        scan_from = idx + 1 + rel_end + 1;
    }

    // Strip Pattern 3 trailing anime episode number (`One Piece 1071v2` -> `One Piece`)
    // ONLY when Pattern 3 actually matched (never mangling `Mob Psycho 100 - 01` or `Steins;Gate 0 - 01`).
    if had_leading_group && strip_trailing_anime_number {
        let trimmed = working.trim_end();
        if let Some((head, last_tok)) = trimmed.rsplit_once(char::is_whitespace)
            && !head.trim().is_empty()
            && parse_ep_or_range_prefix(last_tok).is_some()
        {
            working = head;
        }
    }

    // Truncate at the first technical quality/codec/source token when present.
    let tech_rel = precomputed_tech_idx
        .and_then(|t| t.checked_sub(trimmed_left))
        .filter(|&r| r < working.len() && working.is_char_boundary(r))
        .or_else(|| find_first_technical_token(&working.to_ascii_uppercase()));
    if let Some(idx) = tech_rel
        && idx >= 1
    {
        working = &working[..idx];
    }

    working
        .replace(['.', '_'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_end_matches(['-', '(', ' '])
        .trim()
        .to_string()
}
