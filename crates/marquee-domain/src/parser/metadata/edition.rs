//! Zero-allocation edition and revision (`PROPER`, `REPACK`, `REAL`, anime `v2`–`v9`) extractors.
//!
//! Owns `extract_edition` and `extract_revision_with_tokens`, operating over pre-tokenized
//! `TokenSpan` slices confined to `meta_start..meta_end`. Does *not* own target edition matching
//! (`target_match.rs`). Invariant: honors explicit `{edition-...}` tags anywhere in the stem.

use super::super::types::{ReleaseRevision, TokenSpan};

pub(in crate::parser) fn extract_edition(
    stem: &str,
    tokens: &[TokenSpan<'_>],
    meta_start: usize,
    meta_end: usize,
) -> Option<String> {
    // Explicit `{edition-...}` tag is always honored regardless of position.
    if let Some(idx) = find_ascii_ci(stem, "{edition-") {
        let rest = &stem[idx + 9..];
        if let Some(end) = rest.find('}') {
            let val = rest[..end].trim();
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }

    // Collect slices of pre-tokenized uppercase spans inside `meta_start..meta_end`
    // (avoids allocating lowercase Strings or replacing apostrophes on every filename).
    let meta_tokens: Vec<&str> = tokens
        .iter()
        .filter(|t| t.start >= meta_start && t.start < meta_end)
        .map(|t| t.text)
        .collect();
    if meta_tokens.is_empty() {
        return None;
    }

    // Multi-word editions checked first (handles apostrophes in `Director's Cut` / `Collector's Edition`
    // because `tokenize_alnum` splits `DIRECTOR'S` into `["DIRECTOR", "S"]`).
    for w in meta_tokens.windows(3) {
        match w {
            ["DIRECTOR", "S", "CUT"] => return Some("Director's Cut".to_string()),
            ["COLLECTOR", "S", "EDITION"] => return Some("Collector's Edition".to_string()),
            _ => {}
        }
    }
    for w in meta_tokens.windows(2) {
        match w {
            ["IMAX", "ENHANCED"] => return Some("IMAX Enhanced".to_string()),
            ["DIRECTORS", "CUT"] | ["DIRECTOR", "CUT"] => {
                return Some("Director's Cut".to_string());
            }
            ["EXTENDED", "CUT"] => return Some("Extended Cut".to_string()),
            ["EXTENDED", "EDITION"] => return Some("Extended Edition".to_string()),
            ["FINAL", "CUT"] => return Some("Final Cut".to_string()),
            ["ULTIMATE", "CUT"] => return Some("Ultimate Cut".to_string()),
            ["ULTIMATE", "EDITION"] => return Some("Ultimate Edition".to_string()),
            ["SPECIAL", "EDITION"] => return Some("Special Edition".to_string()),
            ["COLLECTORS", "EDITION"] | ["COLLECTOR", "EDITION"] => {
                return Some("Collector's Edition".to_string());
            }
            ["ANNIVERSARY", "EDITION"] => return Some("Anniversary Edition".to_string()),
            ["THEATRICAL", "CUT"] | ["THEATRICAL", "EDITION"] => {
                return Some("Theatrical".to_string());
            }
            ["OPEN", "MATTE"] => return Some("Open Matte".to_string()),
            ["CRITERION", "COLLECTION"] | ["CRITERION", "EDITION"] => {
                return Some("Criterion".to_string());
            }
            ["ROGUE", "CUT"] => return Some("Rogue Cut".to_string()),
            ["ASSEMBLY", "CUT"] => return Some("Assembly Cut".to_string()),
            ["UNRATED", "CUT"] | ["UNRATED", "EDITION"] => return Some("Unrated".to_string()),
            _ => {}
        }
    }

    for &tok in &meta_tokens {
        match tok {
            "IMAX" => return Some("IMAX".to_string()),
            "EXTENDED" => return Some("Extended".to_string()),
            "UNRATED" => return Some("Unrated".to_string()),
            "THEATRICAL" => return Some("Theatrical".to_string()),
            "UNCUT" => return Some("Uncut".to_string()),
            "REMASTERED" | "REMASTER" => return Some("Remastered".to_string()),
            "REDUX" => return Some("Redux".to_string()),
            "CRITERION" => return Some("Criterion".to_string()),
            "HYBRID" => return Some("Hybrid".to_string()),
            "DC" => return Some("Director's Cut".to_string()),
            _ => {}
        }
    }

    None
}

fn find_ascii_ci(haystack: &str, needle: &str) -> Option<usize> {
    let hb = haystack.as_bytes();
    let nb = needle.as_bytes();
    if nb.is_empty() || nb.len() > hb.len() {
        return None;
    }
    hb.windows(nb.len())
        .position(|w| w.eq_ignore_ascii_case(nb))
}

/// Extract `PROPER`, `REPACK`, `REPACK2`/`3`, `RERIP`, `REAL`, and anime `v2`–`v9` revision metadata.
///
/// `strict_meta_start` gates standalone words like `REAL`/`PROPER`/`REPACK` so TV episode titles
/// (e.g. `Buffy.S05E02.Real.Me.1080p`) never inflate `revision`. `ep_meta_start` permits anime
/// `v2`–`v9` immediately after the episode number (e.g. `[SubsPlease] Show - 01 v2 (1080p).mkv`).
pub(in crate::parser) fn extract_revision_with_tokens(
    tokens: &[TokenSpan<'_>],
    strict_meta_start: usize,
    ep_meta_start: usize,
    meta_end: usize,
    trailing_group: Option<(&str, usize)>,
    matched_abs_ep: Option<i32>,
) -> ReleaseRevision {
    let mut rev = ReleaseRevision::default();
    let group_end = trailing_group.map(|(g, s)| s + 1 + g.len());
    for (idx, tok) in tokens.iter().enumerate() {
        if tok.start >= meta_end {
            break;
        }
        // Skip the trailing `-GROUP` token itself while still scanning `.REPACK`/`.PROPER` after it.
        if let (Some((_, g_start)), Some(g_end)) = (trailing_group, group_end)
            && tok.start >= g_start
            && tok.start < g_end
        {
            continue;
        }
        let next_num = tokens
            .get(idx + 1)
            .filter(|n| n.start < meta_end)
            .and_then(|n| match n.text {
                "2" => Some(3u8),
                "3" => Some(4u8),
                _ => None,
            });
        if tok.start >= strict_meta_start {
            match tok.text {
                "REAL" => rev.real = rev.real.saturating_add(1),
                "PROPER" => {
                    rev.version = rev.version.max(next_num.unwrap_or(2));
                }
                "PROPER2" => rev.version = rev.version.max(3),
                "PROPER3" => rev.version = rev.version.max(4),
                "REPACK" | "RERIP" => {
                    rev.version = rev.version.max(next_num.unwrap_or(2));
                    rev.is_repack = true;
                }
                "REPACK2" | "RERIP2" => {
                    rev.version = rev.version.max(3);
                    rev.is_repack = true;
                }
                "REPACK3" | "RERIP3" => {
                    rev.version = rev.version.max(4);
                    rev.is_repack = true;
                }
                t if t.len() == 2
                    && t.as_bytes()[0] == b'V'
                    && matches!(t.as_bytes()[1], b'2'..=b'9') =>
                {
                    let ver = t.as_bytes()[1] - b'0';
                    rev.version = rev.version.max(ver);
                }
                _ => {}
            }
        } else if matched_abs_ep.is_some()
            && tok.text.len() == 2
            && tok.text.as_bytes()[0] == b'V'
            && matches!(tok.text.as_bytes()[1], b'2'..=b'9')
            && idx > 0
            && tokens[idx - 1]
                .text
                .bytes()
                .all(|b| b.is_ascii_digit())
            && tokens[idx - 1].text.parse::<i32>().ok() == matched_abs_ep
        {
            let ver = tok.text.as_bytes()[1] - b'0';
            rev.version = rev.version.max(ver);
        }

        // Attached episode version suffix: `01v2`, `E05v2`, `1071v3`, `S01E01v2`.
        // Guard against title tokens like `32v8.2024.1080p` by requiring either metadata region
        // OR matching the detected anime absolute episode number.
        if let Some((prefix, ver_str)) = tok.text.rsplit_once('V')
            && !prefix.is_empty()
            && ver_str.len() == 1
            && let Ok(ver) = ver_str.parse::<u8>()
            && (2..=9).contains(&ver)
            && prefix.as_bytes().last().is_some_and(|b| b.is_ascii_digit())
            && is_episode_version_prefix(prefix)
        {
            let matches_abs = matched_abs_ep.is_some()
                && prefix.trim_start_matches('E').parse::<i32>().ok() == matched_abs_ep;
            if tok.start >= ep_meta_start || matches_abs {
                rev.version = rev.version.max(ver);
            }
        }
    }

    rev
}

fn is_episode_version_prefix(prefix: &str) -> bool {
    if prefix.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    if let Some(rest) = prefix.strip_prefix('E')
        && !rest.is_empty()
        && rest.bytes().all(|b| b.is_ascii_digit())
    {
        return true;
    }
    if let Some(rest) = prefix.strip_prefix('S')
        && let Some((s, e)) = rest.split_once('E')
    {
        return !s.is_empty()
            && !e.is_empty()
            && s.bytes().all(|b| b.is_ascii_digit())
            && e.bytes().all(|b| b.is_ascii_digit());
    }
    false
}
