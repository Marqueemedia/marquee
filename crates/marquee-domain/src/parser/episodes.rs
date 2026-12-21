//! Season, episode, multi-episode, daily air-date, and anime batch/range token extractors.
//!
//! Owns `extract_season_from_folder`, `extract_bare_episode_number`, and internal `SxxExx`,
//! `NxNN`, season-pack, air-date, and fansub episode parsers used by `parser/mod.rs`. Does *not*
//! own codec/quality metadata (`metadata.rs`) or title cleanup (`title.rs`).
//! Invariant: disambiguates product/year tokens (e.g. `S24 2024`) from TV seasons without false positives.

use std::borrow::Cow;

use super::metadata::{TECH_TOKENS, extract_crc32, find_first_technical_token};
use super::types::strip_known_extension;

pub(super) fn extract_season_episodes_with_pos(
    upper: &str,
    start_offset: usize,
) -> Option<(usize, i32, Vec<i32>)> {
    let slice = upper.get(start_offset..)?;
    if let Some((rel, s, eps)) = find_sxxexx(slice) {
        return Some((start_offset + rel, s, eps));
    }
    if let Some((rel, s, eps)) = find_nxnn(slice) {
        return Some((start_offset + rel, s, eps));
    }
    if let Some((rel, s)) = find_season_pack_inner(slice, false, start_offset > 0) {
        return Some((start_offset + rel, s, Vec::new()));
    }
    None
}

/// Extract a season number from a parent folder name such as `Season 01`, `S02`, or `Specials`.
pub fn extract_season_from_folder(folder_name: &str) -> Option<i32> {
    let trimmed = folder_name.trim();
    if trimmed.eq_ignore_ascii_case("specials") || trimmed.eq_ignore_ascii_case("special") {
        return Some(0);
    }
    let upper = trimmed.to_ascii_uppercase();
    find_season_pack_inner(&upper, true, false).map(|(_, s)| s)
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

    // Form 3: ` - 01` or anime style (inside a known season folder, allow bare `Show - 01`)
    if let (Some(num), None) = extract_anime_episode_or_range_inner(stem, true) {
        return Some(num);
    }

    None
}

/// Check if the immediate next token after `idx` is a standalone 4-digit movie release year
/// (e.g. `Samsung.Galaxy.S24.2024.1080p`), which distinguishes product model numbers like `S24`
/// from TV season packs.
fn immediately_followed_by_year(upper: &str, idx: usize) -> bool {
    let bytes = upper.as_bytes();
    let mut p = idx;
    while p < bytes.len() && matches!(bytes[p], b' ' | b'.' | b'_' | b'-' | b'(') {
        p += 1;
    }
    if p + 4 <= bytes.len() && bytes[p..p + 4].iter().all(|b| b.is_ascii_digit()) {
        let end = p + 4;
        let boundary_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if boundary_ok
            && let Ok(y) = upper[p..end].parse::<i32>()
            && (1888..=2035).contains(&y)
        {
            return true;
        }
    }
    false
}

/// Check if the token immediately preceding `idx` is a standalone 4-digit release year
/// (e.g. `Show.2022.S2.1080p` or `Show (2022) S2 1080p`).
fn preceded_by_year(upper: &str, idx: usize) -> bool {
    let bytes = upper.as_bytes();
    let mut end = idx;
    while end > 0 && matches!(bytes[end - 1], b' ' | b'.' | b'_' | b'-' | b')') {
        end -= 1;
    }
    let mut start = end;
    while start > 0 && bytes[start - 1].is_ascii_digit() {
        start -= 1;
    }
    if end - start == 4
        && (start == 0 || !bytes[start - 1].is_ascii_alphanumeric())
        && let Ok(y) = upper[start..end].parse::<i32>()
        && (1888..=2035).contains(&y)
    {
        return true;
    }
    false
}

fn prev_token_before(upper: &str, idx: usize) -> Option<&str> {
    let bytes = upper.as_bytes();
    let mut end = idx;
    while end > 0 && matches!(bytes[end - 1], b' ' | b'.' | b'_' | b'-' | b')' | b']') {
        end -= 1;
    }
    let mut start = end;
    while start > 0 && bytes[start - 1].is_ascii_alphanumeric() {
        start -= 1;
    }
    (start < end).then(|| &upper[start..end])
}

fn next_token_after(upper: &str, idx: usize) -> (Option<&str>, &str) {
    let bytes = upper.as_bytes();
    let mut p = idx;
    while p < bytes.len() && matches!(bytes[p], b' ' | b'.' | b'_' | b'-' | b'(' | b'[') {
        p += 1;
    }
    let rest = &upper[p..];
    let mut q = p;
    while q < bytes.len() && bytes[q].is_ascii_alphanumeric() {
        q += 1;
    }
    if q > p {
        (Some(&upper[p..q]), rest)
    } else {
        (None, rest)
    }
}

fn followed_by_anime_ep(upper: &str, idx: usize) -> bool {
    let tail = &upper[idx..];
    let after_dash = tail
        .strip_prefix(" - ")
        .or_else(|| tail.strip_prefix("_-_"));
    after_dash
        .map(str::trim)
        .is_some_and(|rest| parse_ep_or_range_prefix(rest).is_some())
}

fn is_season_pack_keyword(tok: &str) -> bool {
    matches!(
        tok,
        "COMPLETE"
            | "PACK"
            | "BATCH"
            | "REPACK"
            | "REPACK2"
            | "REPACK3"
            | "PROPER"
            | "PROPER2"
            | "REAL"
            | "RERIP"
            | "PART"
            | "VOL"
            | "VOLUME"
            | "DISC"
    )
}

fn is_season_meta_boundary(rest: &str, tok: &str) -> bool {
    if is_season_pack_keyword(tok) || TECH_TOKENS.contains(&tok) {
        return true;
    }
    if matches!(
        tok,
        "WEB"
            | "BD"
            | "DVD"
            | "SD"
            | "NF"
            | "AMZN"
            | "DSNP"
            | "ATVP"
            | "HMAX"
            | "MAX"
            | "HULU"
            | "PCOK"
            | "PMTP"
            | "CR"
            | "FUNI"
            | "ADN"
            | "BGLOBAL"
            | "IT"
            | "STAN"
            | "CRAV"
            | "INTERNAL"
            | "EXTENDED"
            | "UNRATED"
            | "HYBRID"
            | "DUAL"
            | "FRENCH"
            | "TRUEFRENCH"
            | "GERMAN"
            | "SPANISH"
            | "ITALIAN"
            | "JAPANESE"
            | "KOREAN"
            | "ENGLISH"
            | "SUB"
            | "SUBBED"
            | "DUB"
            | "DUBBED"
            | "VOSTFR"
    ) {
        return true;
    }
    for prefix in [
        "WEB-DL",
        "WEB-RIP",
        "BLU-RAY",
        "H.264",
        "H-264",
        "H.265",
        "H-265",
        "DTS-HD",
        "DTS:X",
        "DTS-X",
        "AC-3",
        "E-AC-3",
        "E-AC3",
        "BR-DISK",
        "RAW-HD",
        "DUAL-AUDIO",
        "DUAL.AUDIO",
        "DUAL AUDIO",
    ] {
        if rest.starts_with(prefix) {
            return true;
        }
    }
    false
}

/// Matches season-only pack markers like `S01`, `S1`, `Season.1`, or `Season 01`
/// (never matching `S01E01`, which `find_sxxexx` handles first).
fn find_season_pack_inner(
    upper: &str,
    allow_at_start: bool,
    has_leading_group: bool,
) -> Option<(usize, i32)> {
    let bytes = upper.as_bytes();
    for i in 0..bytes.len() {
        if i > 0 && bytes[i - 1].is_ascii_alphanumeric() {
            continue;
        }
        // Form 1: S01 / S1 (1-2 digits, bounded by non-alphanumeric)
        if bytes[i] == b'S' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit() {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            let len = j - (i + 1);
            if (1..=2).contains(&len)
                && (j == bytes.len() || !bytes[j].is_ascii_alphanumeric())
                && !immediately_followed_by_year(upper, j)
                && let Ok(s) = upper[i + 1..j].parse::<i32>()
            {
                if allow_at_start {
                    return Some((i, s));
                }
                // In release names, require non-title-start (`i > 0`) plus genuine season/pack
                // boundary context so product/vehicle model names like `Audi.S4.Documentary.1080p`
                // and `Tesla.Model.S3.1080p` do not falsely match as season packs.
                if i == 0 {
                    continue;
                }
                let (next_tok, rest_after_sep) = next_token_after(upper, j);
                let is_end_of_stem = next_tok.is_none();
                let prev_year = preceded_by_year(upper, i);
                let anime_ep = followed_by_anime_ep(upper, j);
                let valid_context = if len == 2 {
                    is_end_of_stem
                        || anime_ep
                        || prev_year
                        || next_tok.is_some_and(|t| is_season_meta_boundary(rest_after_sep, t))
                } else {
                    let prev_tok = prev_token_before(upper, i);
                    let is_model_prefix = matches!(
                        prev_tok,
                        Some(
                            "MODEL"
                                | "AUDI"
                                | "GALAXY"
                                | "IPHONE"
                                | "PIXEL"
                                | "SURFACE"
                                | "BMW"
                                | "MERCEDES"
                        )
                    );
                    anime_ep
                        || prev_year
                        || next_tok.is_some_and(is_season_pack_keyword)
                        || (has_leading_group
                            && next_tok.is_some_and(|t| is_season_meta_boundary(rest_after_sep, t)))
                        || (is_end_of_stem && !is_model_prefix)
                };
                if valid_context {
                    return Some((i, s));
                }
            }
        }
        // Form 2: SEASON 1 / SEASON.01 / SEASON_1
        if bytes[i..].starts_with(b"SEASON") {
            let mut j = i + 6;
            if j < bytes.len() && matches!(bytes[j], b' ' | b'.' | b'_' | b'-') {
                while j < bytes.len() && matches!(bytes[j], b' ' | b'.' | b'_' | b'-') {
                    j += 1;
                }
                let start_digits = j;
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                let len = j - start_digits;
                if (1..=2).contains(&len)
                    && (j == bytes.len() || !bytes[j].is_ascii_alphanumeric())
                    && let Ok(s) = upper[start_digits..j].parse::<i32>()
                {
                    return Some((i, s));
                }
            }
        }
    }
    None
}

fn has_valid_episode_boundary(bytes: &[u8], pos: usize) -> bool {
    if pos >= bytes.len() {
        return true;
    }
    let b = bytes[pos];
    if !b.is_ascii_alphanumeric() || b == b'E' {
        return true;
    }
    // Allow version suffix like `S01E01v2`
    b == b'V'
        && pos + 1 < bytes.len()
        && bytes[pos + 1].is_ascii_digit()
        && (pos + 2 == bytes.len() || !bytes[pos + 2].is_ascii_alphanumeric())
}

pub(super) fn find_sxxexx(upper: &str) -> Option<(usize, i32, Vec<i32>)> {
    let bytes = upper.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'S'
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
            && i + 1 < bytes.len()
            && bytes[i + 1].is_ascii_digit()
        {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            let season_digits = j - (i + 1);
            if (1..=4).contains(&season_digits)
                && j < bytes.len()
                && bytes[j] == b'E'
                && j + 1 < bytes.len()
                && bytes[j + 1].is_ascii_digit()
            {
                let mut k = j + 1;
                while k < bytes.len() && bytes[k].is_ascii_digit() {
                    k += 1;
                }
                let ep_digits = k - (j + 1);
                if !(1..=4).contains(&ep_digits) || !has_valid_episode_boundary(bytes, k) {
                    continue;
                }
                if let (Ok(s), Ok(first_ep)) =
                    (upper[i + 1..j].parse::<i32>(), upper[j + 1..k].parse::<i32>())
                {
                    let mut eps = vec![first_ep];
                    let mut pos = k;
                    // Consume chained multi-episode markers:
                    // E01E02, E01-E02, E01 - E02, E01.E02, E01-03, AND S01E01.S01E02 / S01E01-S01E02
                    while pos < bytes.len() {
                        let mut scan = pos;
                        let mut is_range = false;
                        if bytes[scan] == b'-' {
                            is_range = true;
                            scan += 1;
                            while scan < bytes.len() && bytes[scan] == b' ' {
                                scan += 1;
                            }
                        } else if matches!(bytes[scan], b'.' | b'_') {
                            scan += 1;
                        } else if bytes[scan] == b' ' {
                            // Support `S01E01 - E02` / `S01E01 S01E02`
                            let mut sp = scan;
                            while sp < bytes.len() && bytes[sp] == b' ' {
                                sp += 1;
                            }
                            if sp < bytes.len() && bytes[sp] == b'-' {
                                is_range = true;
                                sp += 1;
                                while sp < bytes.len() && bytes[sp] == b' ' {
                                    sp += 1;
                                }
                                scan = sp;
                            } else {
                                scan = sp;
                            }
                        }
                        let next_pos = scan;

                        // Duplicate style: `.S01E02` / `-S01E02` / ` S01E02` for matching season `s`
                        if next_pos < bytes.len()
                            && bytes[next_pos] == b'S'
                            && next_pos + 1 < bytes.len()
                            && bytes[next_pos + 1].is_ascii_digit()
                        {
                            let mut sj = next_pos + 1;
                            while sj < bytes.len() && bytes[sj].is_ascii_digit() {
                                sj += 1;
                            }
                            if (1..=4).contains(&(sj - (next_pos + 1)))
                                && sj < bytes.len()
                                && bytes[sj] == b'E'
                                && sj + 1 < bytes.len()
                                && bytes[sj + 1].is_ascii_digit()
                                && let Ok(dup_s) = upper[next_pos + 1..sj].parse::<i32>()
                                && dup_s == s
                            {
                                let mut sm = sj + 1;
                                while sm < bytes.len() && bytes[sm].is_ascii_digit() {
                                    sm += 1;
                                }
                                if (1..=4).contains(&(sm - (sj + 1)))
                                    && has_valid_episode_boundary(bytes, sm)
                                    && let Ok(next_ep) = upper[sj + 1..sm].parse::<i32>()
                                {
                                    let prev = *eps.last().unwrap_or(&first_ep);
                                    if is_range && next_ep > prev && (next_ep - prev) <= 200 {
                                        for ep in (prev + 1)..=next_ep {
                                            if !eps.contains(&ep) {
                                                eps.push(ep);
                                            }
                                        }
                                    } else if !eps.contains(&next_ep) {
                                        eps.push(next_ep);
                                    }
                                    pos = sm;
                                    continue;
                                }
                            }
                        }

                        if (!matches!(bytes[pos], b' ') || is_range)
                            && next_pos < bytes.len()
                            && bytes[next_pos] == b'E'
                            && next_pos + 1 < bytes.len()
                            && bytes[next_pos + 1].is_ascii_digit()
                        {
                            let mut m = next_pos + 1;
                            while m < bytes.len() && bytes[m].is_ascii_digit() {
                                m += 1;
                            }
                            if (1..=4).contains(&(m - (next_pos + 1)))
                                && has_valid_episode_boundary(bytes, m)
                                && let Ok(next_ep) = upper[next_pos + 1..m].parse::<i32>()
                            {
                                let prev = *eps.last().unwrap_or(&first_ep);
                                if is_range && next_ep > prev && (next_ep - prev) <= 200 {
                                    for ep in (prev + 1)..=next_ep {
                                        if !eps.contains(&ep) {
                                            eps.push(ep);
                                        }
                                    }
                                } else if !eps.contains(&next_ep) {
                                    eps.push(next_ep);
                                }
                                pos = m;
                                continue;
                            }
                        } else if is_range
                            && bytes[pos] == b'-'
                            && next_pos < bytes.len()
                            && bytes[next_pos].is_ascii_digit()
                        {
                            // Unprefixed range like `S01E01-02` / `S01E01-12` (guard against `-1080p` / `-2024`)
                            let mut m = next_pos;
                            while m < bytes.len() && bytes[m].is_ascii_digit() {
                                m += 1;
                            }
                            let digit_len = m - next_pos;
                            let next_is_unit = m < bytes.len()
                                && matches!(bytes[m], b'P' | b'I' | b'X' | b'K');
                            if (1..=3).contains(&digit_len)
                                && !next_is_unit
                                && (m == bytes.len() || !bytes[m].is_ascii_alphanumeric())
                                && let Ok(next_ep) = upper[next_pos..m].parse::<i32>()
                            {
                                let prev = *eps.last().unwrap_or(&first_ep);
                                if next_ep > prev && (next_ep - prev) <= 200 {
                                    for ep in (prev + 1)..=next_ep {
                                        if !eps.contains(&ep) {
                                            eps.push(ep);
                                        }
                                    }
                                    pos = m;
                                    continue;
                                }
                            }
                        }
                        break;
                    }
                    return Some((i, s, eps));
                }
            }
        }
    }
    None
}

/// Matches `NxNN` / `NNxNN` (including bracketed forms like `[1x21]`, `01x05`).
/// Guards against resolutions (`1920x1080`, `720x480`), aspect ratios (`4x3`, `16x9`),
/// and codec tags (`x264`, `x265`).
pub(super) fn find_nxnn(upper: &str) -> Option<(usize, i32, Vec<i32>)> {
    let bytes = upper.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric()) {
            let mut j = i;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            let season_len = j - i;
            if (1..=2).contains(&season_len)
                && j < bytes.len()
                && bytes[j] == b'X'
                && j + 1 < bytes.len()
                && bytes[j + 1].is_ascii_digit()
            {
                let mut k = j + 1;
                while k < bytes.len() && bytes[k].is_ascii_digit() {
                    k += 1;
                }
                let ep_len = k - (j + 1);
                if (2..=3).contains(&ep_len)
                    && (k == bytes.len() || !bytes[k].is_ascii_alphanumeric())
                    && let (Ok(s), Ok(first_ep)) =
                        (upper[i..j].parse::<i32>(), upper[j + 1..k].parse::<i32>())
                {
                    let mut eps = vec![first_ep];
                    // Optional range `1x01-02` / `1x01-12`
                    if k + 1 < bytes.len()
                        && bytes[k] == b'-'
                        && bytes[k + 1].is_ascii_digit()
                    {
                        let mut m = k + 1;
                        while m < bytes.len() && bytes[m].is_ascii_digit() {
                            m += 1;
                        }
                        let next_len = m - (k + 1);
                        let next_is_unit = m < bytes.len()
                            && matches!(bytes[m], b'P' | b'I' | b'X' | b'K');
                        if (1..=3).contains(&next_len)
                            && !next_is_unit
                            && (m == bytes.len() || !bytes[m].is_ascii_alphanumeric())
                            && let Ok(next_ep) = upper[k + 1..m].parse::<i32>()
                            && next_ep > first_ep
                            && (next_ep - first_ep) <= 200
                        {
                            for ep in (first_ep + 1)..=next_ep {
                                eps.push(ep);
                            }
                        }
                    }
                    let marker_start = if i > 0 && matches!(bytes[i - 1], b'[' | b'(') {
                        i - 1
                    } else {
                        i
                    };
                    return Some((marker_start, s, eps));
                }
            }
            i = j;
        } else {
            i += 1;
        }
    }
    None
}

/// Extract daily show air date (`YYYY-MM-DD`, `YYYY.MM.DD`, or `YYYY_MM_DD`) plus byte offset.
pub(super) fn extract_air_date_with_pos(stem: &str) -> Option<(usize, String)> {
    let bytes = stem.as_bytes();
    if bytes.len() < 10 {
        return None;
    }
    for i in 0..=bytes.len() - 10 {
        let sep = bytes[i + 4];
        if !matches!(sep, b'-' | b'.' | b'_') || bytes[i + 7] != sep {
            continue;
        }
        if i > 0 && bytes[i - 1].is_ascii_alphanumeric() {
            continue;
        }
        if i + 10 < bytes.len() && bytes[i + 10].is_ascii_alphanumeric() {
            continue;
        }
        let y_ok = bytes[i..i + 4].iter().all(|b| b.is_ascii_digit());
        let m_ok = bytes[i + 5..i + 7].iter().all(|b| b.is_ascii_digit());
        let d_ok = bytes[i + 8..i + 10].iter().all(|b| b.is_ascii_digit());
        if !(y_ok && m_ok && d_ok) {
            continue;
        }
        if let (Ok(y), Ok(m), Ok(d)) = (
            stem[i..i + 4].parse::<i32>(),
            stem[i + 5..i + 7].parse::<u32>(),
            stem[i + 8..i + 10].parse::<u32>(),
        ) && (1950..=2099).contains(&y)
            && is_valid_calendar_date(y, m, d)
        {
            return Some((i, format!("{y:04}-{m:02}-{d:02}")));
        }
    }
    None
}

fn is_valid_calendar_date(year: i32, month: u32, day: u32) -> bool {
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            let is_leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
            if is_leap { 29 } else { 28 }
        }
        _ => return false,
    };
    (1..=max_day).contains(&day)
}

pub(super) fn parse_ep_or_range_prefix(s: &str) -> Option<(i32, Option<i32>)> {
    let trimmed = s.trim_start_matches(['#', 'E', 'e']);
    let digits: String = trimmed.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() || digits.len() > 4 {
        return None;
    }
    let start = digits.parse::<i32>().ok()?;
    let rest = &trimmed[digits.len()..];
    let is_res_unit = rest
        .as_bytes()
        .first()
        .is_some_and(|b| matches!(b, b'p' | b'P' | b'i' | b'I'));
    // Reject decimal half/recap episodes like `05.5` so they aren't misread as Episode 5.
    let is_decimal = rest.as_bytes().first() == Some(&b'.')
        && rest.as_bytes().get(1).is_some_and(|b| b.is_ascii_digit());
    if is_res_unit || is_decimal || !(0..=2000).contains(&start) || (1950..=2099).contains(&start) {
        return None;
    }

    // Check for batch/range separator (`01-12`, `01~24`, `01 - 12`)
    let rest_trim = rest.trim_start();
    if let Some(after_sep) = rest_trim
        .strip_prefix('-')
        .or_else(|| rest_trim.strip_prefix('~'))
    {
        let after_sep = after_sep.trim_start().trim_start_matches(['#', 'E', 'e']);
        let end_digits: String = after_sep
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        let after_end = &after_sep[end_digits.len()..];
        let end_is_res = after_end
            .as_bytes()
            .first()
            .is_some_and(|b| matches!(b, b'p' | b'P' | b'i' | b'I'));
        let end_is_decimal = after_end.as_bytes().first() == Some(&b'.')
            && after_end
                .as_bytes()
                .get(1)
                .is_some_and(|b| b.is_ascii_digit());
        if !end_digits.is_empty()
            && end_digits.len() <= 4
            && !end_is_res
            && !end_is_decimal
            && let Ok(end) = end_digits.parse::<i32>()
            && end > start
            && (end - start) <= 2000
            && !(1950..=2099).contains(&end)
        {
            return Some((start, Some(end)));
        }
    }

    // Validate token boundary after single episode number (space, bracket, end, or `v2`)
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

/// Returns `true` when `part` consists only of an episode/range/version number plus optional
/// bracketed/parenthesized metadata (e.g. `05`, `05v2 (1080p) [HASH]`), rather than prose
/// starting with a number like `100 Years Ago (1080p)`.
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
    // Optional `v2`
    if i + 1 < bytes.len() && matches!(bytes[i], b'v' | b'V') && bytes[i + 1].is_ascii_digit() {
        i += 2;
    }
    // Optional `-12` / `~12` range
    let rest = trimmed[i..].trim_start();
    let rest = if let Some(after_sep) = rest.strip_prefix('-').or_else(|| rest.strip_prefix('~')) {
        let after_sep = after_sep.trim_start().trim_start_matches(['#', 'E', 'e']);
        let end_len = after_sep
            .bytes()
            .take_while(|b| b.is_ascii_digit())
            .count();
        after_sep[end_len..].trim_start()
    } else {
        rest
    };
    rest.is_empty() || matches!(rest.as_bytes()[0], b'(' | b'[' | b'{')
}

/// Returns `true` when `part` starts with an episode number immediately followed by a
/// parenthesized release year (e.g. `3 (2006) 1080p` in `Mission Impossible - 3 (2006) 1080p`).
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

/// Returns `true` when `work` contains bracketed or parenthesized technical tags typical of
/// anime/fansub releases (e.g. `(1080p)`, `[1080p]`, `(BD 1080p)`, `[HEVC]`).
fn has_bracketed_tech_marker(work: &str) -> bool {
    let bytes = work.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'(' || bytes[i] == b'[' {
            let close = if bytes[i] == b'(' { ')' } else { ']' };
            if let Some(rel_end) = work[i + 1..].find(close) {
                let inner = work[i + 1..i + 1 + rel_end].trim();
                if !inner.is_empty()
                    && find_first_technical_token(&inner.to_ascii_uppercase()).is_some()
                {
                    return true;
                }
                i += rel_end + 2;
                continue;
            }
        }
        i += 1;
    }
    false
}

pub(super) fn extract_anime_episode_or_range(stem: &str) -> (Option<i32>, Option<i32>) {
    extract_anime_episode_or_range_inner(stem, false)
}

fn extract_anime_episode_or_range_inner(stem: &str, allow_bare: bool) -> (Option<i32>, Option<i32>) {
    // Support underscore-delimited fansub names like `[HorribleSubs]_One_Piece_-_1000_[1080p]`.
    let normalized: Cow<'_, str> = if !stem.contains(' ') && stem.contains('_') {
        Cow::Owned(stem.replace('_', " "))
    } else {
        Cow::Borrowed(stem)
    };
    let work = normalized.as_ref();

    let has_leading_group = work.starts_with('[') && work.contains(']');
    let has_crc32 = extract_crc32(work).is_some();
    let has_fansub_markers =
        has_leading_group || has_crc32 || has_bracketed_tech_marker(work);

    // Pattern 1: `[SubsPlease] Title - 01 (1080p)` or multi-dash
    // `[SubsPlease] Bleach - Thousand-Year Blood War - 01 (1080p)` or
    // `[SubsPlease] Show - 05 - 100 Years Ago (1080p)` (prefer pure episode segment over title prose).
    // Gate hyphenated numbers so movie sequel titles (`Mission Impossible - 3 (2006) 1080p`,
    // `Dune - 2 - Part Two.1080p`) do not falsely set `absolute_episode`.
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
                    return (Some(start), end);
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
                    return (Some(start), end);
                }
            }
        }
    }

    // Pattern 2: Bracketed or parenthesized batch range `(01-12)` / `[01-24]` / `(01~12)`
    let bytes = work.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'(' || bytes[i] == b'[' {
            let close = if bytes[i] == b'(' { b')' } else { b']' };
            if let Some(rel_end) = work[i + 1..].find(close as char) {
                let inner = work[i + 1..i + 1 + rel_end].trim();
                if let Some((start, Some(end))) = parse_ep_or_range_prefix(inner) {
                    return (Some(start), Some(end));
                }
            }
        }
    }

    // Pattern 3: Leading `[SubGroup] Title 01 [1080p]` / `[SubGroup] Title 01v2 (1080p)`
    if work.starts_with('[')
        && let Some(end) = work.find(']')
    {
        let rest = work[end + 1..].trim();
        let head = rest.split(['[', '(']).next().unwrap_or(rest).trim();
        if let Some(last_tok) = head.split_whitespace().last()
            && let Some((start, end_ep)) = parse_ep_or_range_prefix(last_tok)
            && (end_ep.is_some()
                || last_tok
                    .trim_start_matches(['#', 'E', 'e'])
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .count()
                    >= 2)
        {
            return (Some(start), end_ep);
        }
    }
    (None, None)
}

pub(super) fn find_season_marker(upper: &str) -> Option<usize> {
    if let Some((idx, _, _)) = find_sxxexx(upper) {
        return Some(idx);
    }
    if let Some((idx, _, _)) = find_nxnn(upper) {
        return Some(idx);
    }
    if let Some((idx, _)) = find_season_pack_inner(upper, false, false) {
        return Some(idx);
    }
    None
}
