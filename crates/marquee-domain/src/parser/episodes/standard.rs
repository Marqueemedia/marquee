//! Standard TV season/episode (`SxxExx`, `NxNN`, season packs, `Season N Episode M`) and daily air-date parsers.
//!
//! Owns `extract_season_episodes_with_pos`, `extract_season_from_folder`, `extract_air_date_with_pos`,
//! and `find_season_marker`. Does *not* own anime fansub numbering (`anime.rs`).
//! Invariant: caps expanded episode lists at 200 items, disambiguates product models (`S24 2024`),
//! and blocks audio-channel range collisions (`S01E01-5.1`).

use super::super::metadata::is_tech_token;
use super::anime::parse_ep_or_range_prefix;

const MAX_EXPANDED_EPISODES: usize = 200;

pub(in crate::parser) fn extract_season_episodes_with_pos(
    upper: &str,
    start_offset: usize,
) -> Option<(usize, i32, Option<i32>, Vec<i32>)> {
    let slice = upper.get(start_offset..)?;
    if let Some((rel, s, eps)) = find_sxxexx(slice) {
        return Some((start_offset + rel, s, None, eps));
    }
    if let Some((rel, s, eps)) = find_season_word_episode(slice) {
        return Some((start_offset + rel, s, None, eps));
    }
    if let Some((rel, s, eps)) = find_nxnn(slice) {
        return Some((start_offset + rel, s, None, eps));
    }
    if let Some((rel, s, s_end)) = find_season_pack_inner(slice, false, start_offset > 0) {
        return Some((start_offset + rel, s, s_end, Vec::new()));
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
    find_season_pack_inner(&upper, true, false).map(|(_, s, _)| s)
}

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

fn parse_season_range_after(upper: &str, idx: usize, start_season: i32) -> Option<i32> {
    let bytes = upper.as_bytes();
    let mut p = idx;
    while p < bytes.len() && bytes[p] == b' ' { p += 1; }
    if p >= bytes.len() || !matches!(bytes[p], b'-' | b'~') { return None; }
    p += 1;
    while p < bytes.len() && bytes[p] == b' ' { p += 1; }
    if p < bytes.len() && bytes[p] == b'S' { p += 1; }
    let start = p;
    while p < bytes.len() && bytes[p].is_ascii_digit() { p += 1; }
    let len = p - start;
    if !(1..=2).contains(&len) || (p < bytes.len() && bytes[p].is_ascii_alphanumeric()) { return None; }
    let end_season = upper[start..p].parse::<i32>().ok()?;
    (end_season > start_season && end_season - start_season <= 50).then_some(end_season)
}

fn is_season_pack_keyword(tok: &str) -> bool {
    matches!(
        tok,
        "COMPLETE" | "PACK" | "BATCH" | "REPACK" | "REPACK2" | "REPACK3"
            | "PROPER" | "PROPER2" | "PROPER3" | "REAL" | "RERIP"
    )
}

fn is_season_meta_boundary(rest: &str, tok: &str) -> bool {
    if is_season_pack_keyword(tok) || is_tech_token(tok) {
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

fn is_model_prefix(tok: Option<&str>) -> bool {
    matches!(
        tok,
        Some("MODEL" | "AUDI" | "GALAXY" | "IPHONE" | "PIXEL" | "SURFACE" | "BMW" | "MERCEDES")
    )
}

/// Matches `Season 1 Episode 05` / `Season.1.Ep.05` before `find_season_pack_inner` can treat it
/// as a full season pack.
fn find_season_word_episode(upper: &str) -> Option<(usize, i32, Vec<i32>)> {
    let bytes = upper.as_bytes();
    for i in 0..bytes.len() {
        if i > 0 && bytes[i - 1].is_ascii_alphanumeric() {
            continue;
        }
        if !bytes[i..].starts_with(b"SEASON") {
            continue;
        }
        let mut j = i + 6;
        if j >= bytes.len() || !matches!(bytes[j], b' ' | b'.' | b'_' | b'-') {
            continue;
        }
        while j < bytes.len() && matches!(bytes[j], b' ' | b'.' | b'_' | b'-') {
            j += 1;
        }
        let s_start = j;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if !(1..=2).contains(&(j - s_start)) || (j < bytes.len() && bytes[j].is_ascii_alphanumeric())
        {
            continue;
        }
        let Ok(season) = upper[s_start..j].parse::<i32>() else {
            continue;
        };
        let mut p = j;
        while p < bytes.len() && matches!(bytes[p], b' ' | b'.' | b'_' | b'-') {
            p += 1;
        }
        let ep_kw_len = if bytes[p..].starts_with(b"EPISODE") {
            7
        } else if bytes[p..].starts_with(b"EP") {
            2
        } else {
            continue;
        };
        let mut q = p + ep_kw_len;
        if q < bytes.len() && bytes[q].is_ascii_alphanumeric() {
            continue;
        }
        while q < bytes.len() && matches!(bytes[q], b' ' | b'.' | b'_' | b'-') {
            q += 1;
        }
        let ep_start = q;
        while q < bytes.len() && bytes[q].is_ascii_digit() {
            q += 1;
        }
        if (1..=4).contains(&(q - ep_start))
            && (q == bytes.len() || !bytes[q].is_ascii_alphanumeric())
            && let Ok(ep) = upper[ep_start..q].parse::<i32>()
        {
            return Some((i, season, vec![ep]));
        }
    }
    None
}

fn find_season_pack_inner(
    upper: &str,
    allow_at_start: bool,
    has_leading_group: bool,
) -> Option<(usize, i32, Option<i32>)> {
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
                let season_end = parse_season_range_after(upper, j, s);
                if allow_at_start {
                    return Some((i, s, season_end));
                }
                if i == 0 {
                    continue;
                }
                let (next_tok, rest_after_sep) = next_token_after(upper, j);
                let is_end_of_stem = next_tok.is_none();
                let prev_year = preceded_by_year(upper, i);
                let anime_ep = followed_by_anime_ep(upper, j);
                let is_partial_pack = matches!(next_tok, Some("PART" | "VOL" | "VOLUME" | "DISC"));
                let model = is_model_prefix(prev_token_before(upper, i));
                let valid_context = if season_end.is_some() {
                    !model
                } else if is_partial_pack {
                    false
                } else if len == 2 {
                    is_end_of_stem
                        || anime_ep
                        || prev_year
                        || next_tok.is_some_and(|t| is_season_meta_boundary(rest_after_sep, t))
                } else {
                    anime_ep
                        || prev_year
                        || next_tok.is_some_and(is_season_pack_keyword)
                        || ((has_leading_group || !model)
                            && next_tok.is_some_and(|t| is_season_meta_boundary(rest_after_sep, t)))
                        || (is_end_of_stem && !model)
                };
                if valid_context {
                    return Some((i, s, season_end));
                }
            }
        }
        // Form 2: SEASON 1 / SEASON.01 / SEASON_1 (reject `Open.Season.2.2008` when followed by a year)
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
                    && (allow_at_start || !immediately_followed_by_year(upper, j))
                    && let Ok(s) = upper[start_digits..j].parse::<i32>()
                {
                    let season_end = parse_season_range_after(upper, j, s);
                    let (next_tok, _) = next_token_after(upper, j);
                    let is_partial_pack =
                        matches!(next_tok, Some("PART" | "VOL" | "VOLUME" | "DISC"));
                    if season_end.is_none() && is_partial_pack && !allow_at_start {
                        continue;
                    }
                    return Some((i, s, season_end));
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

#[inline]
fn is_decimal_audio_channel_suffix(bytes: &[u8], m: usize) -> bool {
    // Reject unprefixed ranges whose end is immediately followed by `.<0|1>` (e.g. `S01E01-5.1.1080p`),
    // while keeping genuine ranges followed by `.1080p` / `.720p` (`S01E01-03.1080p`).
    m + 1 < bytes.len()
        && bytes[m] == b'.'
        && matches!(bytes[m + 1], b'0' | b'1')
        && (m + 2 == bytes.len() || !bytes[m + 2].is_ascii_alphanumeric())
}

fn push_unique_capped(eps: &mut Vec<i32>, ep: i32) {
    if eps.len() < MAX_EXPANDED_EPISODES && !eps.contains(&ep) {
        eps.push(ep);
    }
}

fn push_range_capped(eps: &mut Vec<i32>, prev: i32, next_ep: i32) {
    if next_ep <= prev || (next_ep - prev) > MAX_EXPANDED_EPISODES as i32 {
        return;
    }
    for ep in (prev + 1)..=next_ep {
        if eps.len() >= MAX_EXPANDED_EPISODES {
            break;
        }
        if !eps.contains(&ep) {
            eps.push(ep);
        }
    }
}

fn find_sxxexx(upper: &str) -> Option<(usize, i32, Vec<i32>)> {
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
            if !(1..=4).contains(&season_digits) {
                continue;
            }
            // Allow optional single separator (` `, `.`, `_`, `-`) between `S01` and `E05`
            // (e.g. `Show.S01.E05.1080p`, `Show.S01 E05.1080p`).
            let e_pos = if j < bytes.len() && bytes[j] == b'E' {
                j
            } else if j + 1 < bytes.len()
                && matches!(bytes[j], b' ' | b'.' | b'_' | b'-')
                && bytes[j + 1] == b'E'
            {
                j + 1
            } else {
                continue;
            };
            if e_pos + 1 < bytes.len() && bytes[e_pos + 1].is_ascii_digit() {
                let mut k = e_pos + 1;
                while k < bytes.len() && bytes[k].is_ascii_digit() {
                    k += 1;
                }
                let ep_digits = k - (e_pos + 1);
                if !(1..=4).contains(&ep_digits) || !has_valid_episode_boundary(bytes, k) {
                    continue;
                }
                if let (Ok(s), Ok(first_ep)) =
                    (upper[i + 1..j].parse::<i32>(), upper[e_pos + 1..k].parse::<i32>())
                {
                    let mut eps = vec![first_ep];
                    let mut pos = k;
                    while pos < bytes.len() && eps.len() < MAX_EXPANDED_EPISODES {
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
                                    if is_range && next_ep > prev {
                                        push_range_capped(&mut eps, prev, next_ep);
                                    } else {
                                        push_unique_capped(&mut eps, next_ep);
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
                                if is_range && next_ep > prev {
                                    push_range_capped(&mut eps, prev, next_ep);
                                } else {
                                    push_unique_capped(&mut eps, next_ep);
                                }
                                pos = m;
                                continue;
                            }
                        } else if is_range
                            && next_pos < bytes.len()
                            && bytes[next_pos].is_ascii_digit()
                        {
                            // Unprefixed range like `S01E01-02` / `S01E01 - 03` (guard against `-1080p`, `-2024`, `-5.1`)
                            let mut m = next_pos;
                            while m < bytes.len() && bytes[m].is_ascii_digit() {
                                m += 1;
                            }
                            let digit_len = m - next_pos;
                            let next_is_unit = m < bytes.len()
                                && matches!(bytes[m], b'P' | b'I' | b'X' | b'K');
                            if (1..=3).contains(&digit_len)
                                && !next_is_unit
                                && !is_decimal_audio_channel_suffix(bytes, m)
                                && (m == bytes.len() || !bytes[m].is_ascii_alphanumeric())
                                && let Ok(next_ep) = upper[next_pos..m].parse::<i32>()
                            {
                                let prev = *eps.last().unwrap_or(&first_ep);
                                if next_ep > prev && (next_ep - prev) <= MAX_EXPANDED_EPISODES as i32
                                {
                                    push_range_capped(&mut eps, prev, next_ep);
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

/// Matches `NxNN` / `NNxNN` (including `1x01-1x02`, `1x01x02`, and `[1x21]`).
/// Guards against movie titles like `10x10.2018.1080p`, resolutions, and audio channels (`1x01-5.1`).
fn find_nxnn(upper: &str) -> Option<(usize, i32, Vec<i32>)> {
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
                    && (k == bytes.len() || !bytes[k].is_ascii_alphanumeric() || bytes[k] == b'X')
                    && !(i == 0 && immediately_followed_by_year(upper, k))
                    && let (Ok(s), Ok(first_ep)) =
                        (upper[i..j].parse::<i32>(), upper[j + 1..k].parse::<i32>())
                {
                    let mut eps = vec![first_ep];
                    let mut pos = k;
                    while pos < bytes.len() && eps.len() < MAX_EXPANDED_EPISODES {
                        if bytes[pos] == b'X' && pos + 1 < bytes.len() && bytes[pos + 1].is_ascii_digit()
                        {
                            // Chained `1x01x02`
                            let mut m = pos + 1;
                            while m < bytes.len() && bytes[m].is_ascii_digit() {
                                m += 1;
                            }
                            if (1..=3).contains(&(m - (pos + 1)))
                                && (m == bytes.len()
                                    || !bytes[m].is_ascii_alphanumeric()
                                    || bytes[m] == b'X')
                                && let Ok(next_ep) = upper[pos + 1..m].parse::<i32>()
                            {
                                push_unique_capped(&mut eps, next_ep);
                                pos = m;
                                continue;
                            }
                        } else if bytes[pos] == b'-' && pos + 1 < bytes.len() && bytes[pos + 1].is_ascii_digit() {
                            let mut m = pos + 1;
                            while m < bytes.len() && bytes[m].is_ascii_digit() {
                                m += 1;
                            }
                            // Support `1x01-1x02`
                            if m < bytes.len()
                                && bytes[m] == b'X'
                                && m + 1 < bytes.len()
                                && bytes[m + 1].is_ascii_digit()
                                && let Ok(dup_s) = upper[pos + 1..m].parse::<i32>()
                                && dup_s == s
                            {
                                let mut n = m + 1;
                                while n < bytes.len() && bytes[n].is_ascii_digit() {
                                    n += 1;
                                }
                                if (1..=3).contains(&(n - (m + 1)))
                                    && (n == bytes.len() || !bytes[n].is_ascii_alphanumeric())
                                    && let Ok(next_ep) = upper[m + 1..n].parse::<i32>()
                                {
                                    let prev = *eps.last().unwrap_or(&first_ep);
                                    push_range_capped(&mut eps, prev, next_ep);
                                    pos = n;
                                    continue;
                                }
                            }
                            // Unprefixed `1x01-02` (guard against `1x01-5.1` audio channels)
                            let next_len = m - (pos + 1);
                            let next_is_unit = m < bytes.len()
                                && matches!(bytes[m], b'P' | b'I' | b'X' | b'K');
                            if (1..=3).contains(&next_len)
                                && !next_is_unit
                                && !is_decimal_audio_channel_suffix(bytes, m)
                                && (m == bytes.len() || !bytes[m].is_ascii_alphanumeric())
                                && let Ok(next_ep) = upper[pos + 1..m].parse::<i32>()
                            {
                                let prev = *eps.last().unwrap_or(&first_ep);
                                push_range_capped(&mut eps, prev, next_ep);
                                pos = m;
                                continue;
                            }
                        }
                        break;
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

/// Extract daily show air date (`YYYY-MM-DD`, `YYYY.MM.DD`, or `YYYY_MM_DD`) plus byte offset,
/// restricted to `post_group_start..scan_end` and skipping `[...]` bracketed tags.
pub(in crate::parser) fn extract_air_date_with_pos(
    stem: &str,
    post_group_start: usize,
    scan_end: usize,
) -> Option<(usize, String)> {
    let bytes = stem.as_bytes();
    let limit = scan_end.min(bytes.len());
    if limit.saturating_sub(post_group_start) < 10 {
        return None;
    }
    let mut bracket_depth = 0usize;
    let mut i = post_group_start;
    while i + 10 <= limit {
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
        let sep = bytes[i + 4];
        if matches!(sep, b'-' | b'.' | b'_' | b' ')
            && bytes[i + 7] == sep
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
            && (i + 10 == bytes.len() || !bytes[i + 10].is_ascii_alphanumeric())
            && bytes[i..i + 4].iter().all(|b| b.is_ascii_digit())
            && bytes[i + 5..i + 7].iter().all(|b| b.is_ascii_digit())
            && bytes[i + 8..i + 10].iter().all(|b| b.is_ascii_digit())
            && let (Ok(y), Ok(m), Ok(d)) = (
                stem[i..i + 4].parse::<i32>(),
                stem[i + 5..i + 7].parse::<u32>(),
                stem[i + 8..i + 10].parse::<u32>(),
            )
            && (1888..=2035).contains(&y)
            && is_valid_calendar_date(y, m, d)
        {
            return Some((i, format!("{y:04}-{m:02}-{d:02}")));
        }
        i += 1;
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

pub(in crate::parser) fn find_season_marker(upper: &str) -> Option<usize> {
    if let Some((idx, _, _)) = find_sxxexx(upper) {
        return Some(idx);
    }
    if let Some((idx, _, _)) = find_season_word_episode(upper) {
        return Some(idx);
    }
    if let Some((idx, _, _)) = find_nxnn(upper) {
        return Some(idx);
    }
    if let Some((idx, _, _)) = find_season_pack_inner(upper, false, false) {
        return Some(idx);
    }
    None
}
