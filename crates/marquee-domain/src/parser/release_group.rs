//! Scene, P2P, and anime fansub release-group extraction from normalized release stems.
//!
//! Owns `extract_release_group`, handling leading `[Group]` anime tags, trailing `-GROUP` tags,
//! `KNOWN_HYPHENATED_GROUPS`, and tracker/revision suffix stripping. Does *not* own bad-group
//! scoring (`quality/simple.rs`) or technical token extraction (`metadata.rs`).
//! Invariant: never splits `COMPOUND_TECH_SUFFIXES` (e.g. `WEB-DL`, `DTS-HD`, `VC-1`) or CRC32 brackets as groups.

use super::metadata::{find_first_technical_token, is_tech_token};
use super::types::TokenSpan;

fn is_tracker_or_crc_bracket_tag(inner: &str) -> bool {
    let trimmed = inner.trim();
    if trimmed.is_empty() {
        return false;
    }
    let up = trimmed.to_ascii_uppercase();
    // 8-char hex CRC32 tags like `[A1B2C3D4]`
    if up.len() == 8 && up.bytes().all(|b| b.is_ascii_hexdigit()) {
        return true;
    }
    matches!(up.as_str(), "REQ" | "TGX" | "EZTV" | "RARTV" | "RARBG")
}

fn is_tracker_paren(inner: &str) -> bool {
    let trimmed = inner.trim();
    matches!(
        trimmed.to_ascii_uppercase().as_str(),
        "TGX" | "EZTV" | "RARTV" | "RARBG" | "REQ"
    )
}

fn is_id_prefix_tag(up: &str) -> bool {
    up.starts_with("TMDBID-")
        || up.starts_with("TMDB-")
        || up.starts_with("TVDBID-")
        || up.starts_with("TVDB-")
        || up.starts_with("IMDBID-")
        || up.starts_with("IMDB-")
        || up.starts_with("ANIDB-")
        || up.starts_with("EDITION-")
}

fn is_non_group_bracket_tag(grp: &str) -> bool {
    let trimmed = grp.trim();
    if trimmed.is_empty() {
        return true;
    }
    if KNOWN_HYPHENATED_GROUPS
        .iter()
        .any(|g| g.eq_ignore_ascii_case(trimmed))
    {
        return false;
    }
    let up = trimmed.to_ascii_uppercase();
    is_tracker_or_crc_bracket_tag(trimmed)
        || !up.bytes().any(|b| b.is_ascii_alphabetic())
        || is_id_prefix_tag(&up)
        || is_excluded_group_token(&up)
        || COMPOUND_TECH_SUFFIXES.contains(&up.as_str())
        || matches!(
            up.as_str(),
            "4K" | "UHD" | "DUAL AUDIO" | "BATCH" | "RAW" | "JAP" | "JPN" | "SUB" | "DUB" | "HDR10+" | "DV"
        )
        || find_first_technical_token(&up).is_some()
}

/// Returns `true` when `raw` is a known non-group technical, tracker, CRC32, edition, or ID tag
/// rather than a release group name.
///
/// Known hyphenated release groups (e.g. `HONE-HDR`) always return `false`. Intentionally does
/// not reject `DV` or run substring technical-token scanning so custom/scene group names stay valid.
pub fn is_non_release_group_token(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return true;
    }
    if KNOWN_HYPHENATED_GROUPS
        .iter()
        .any(|g| g.eq_ignore_ascii_case(trimmed))
    {
        return false;
    }
    let up = trimmed.to_ascii_uppercase();
    !up.bytes().any(|b| b.is_ascii_alphabetic())
        || is_tracker_or_crc_bracket_tag(trimmed)
        || is_id_prefix_tag(&up)
        || is_excluded_group_token(&up)
        || COMPOUND_TECH_SUFFIXES.contains(&up.as_str())
        || matches!(
            up.as_str(),
            "H.264"
                | "H.265"
                | "X.264"
                | "X.265"
                | "MPEG.2"
                | "MPEG.4"
                | "MPEG.1"
                | "DTS:X"
                | "HDR10+"
                | "DUAL AUDIO"
        )
}

/// Returns `true` when `rg` should be rejected as a release group because it is empty, matches
/// [`is_non_release_group_token`], or equals the file's detected/probed `video_codec`,
/// `audio_codec`, or `resolution` (case-insensitive).
pub fn is_suspect_release_group(
    rg: &str,
    video_codec: Option<&str>,
    audio_codec: Option<&str>,
    resolution: Option<&str>,
) -> bool {
    let trimmed = rg.trim();
    if trimmed.is_empty() || is_non_release_group_token(trimmed) {
        return true;
    }
    video_codec.is_some_and(|v| v.trim().eq_ignore_ascii_case(trimmed))
        || audio_codec.is_some_and(|a| a.trim().eq_ignore_ascii_case(trimmed))
        || resolution.is_some_and(|r| r.trim().eq_ignore_ascii_case(trimmed))
}

fn is_tech_or_tracker_paren(inner: &str) -> bool {
    let trimmed = inner.trim();
    if trimmed.is_empty() {
        return true;
    }
    let up = trimmed.to_ascii_uppercase();
    find_first_technical_token(&up).is_some()
        || matches!(
            up.as_str(),
            "TGX" | "EZTV" | "RARTV" | "RARBG" | "REQ" | "PROPER" | "REAL" | "DUAL AUDIO" | "DUAL-AUDIO"
        )
}

/// Known hyphenated and special release groups whose names contain an internal `-`
/// (e.g., `-Hi-Fi`, `-Erai-raws`, `-Tsundere-Raws`, `-DON-HD`, `-WiKi-HD`, `-D-Z0N3`, `-E-N-D`).
const KNOWN_HYPHENATED_GROUPS: &[&str] = &[
    "Hi-Fi",
    "Erai-raws",
    "Tsundere-Raws",
    "Ohys-Raws",
    "Leopard-Raws",
    "Beatrice-Raws",
    "LowPower-Raws",
    "Snow-Raws",
    "VCB-Studio",
    "DON-HD",
    "WiKi-HD",
    "D-Z0N3",
    "E-N-D",
    "HONE-HDR",
    "BMF-HD",
    "SubsPlease",
    "KRaLiMaRKo",
    "BLUTONiUM",
    "HD-MaNiAcS",
    "B-Global",
];

/// Compound technical tokens ending in `-<suffix>` that must NEVER be split as a `-GROUP`.
const COMPOUND_TECH_SUFFIXES: &[&str] = &[
    "VC-1",
    "MPEG-1",
    "MPEG-2",
    "MPEG-4",
    "AC-3",
    "E-AC-3",
    "E-AC3",
    "DTS-X",
    "DTS-HD",
    "10-BIT",
    "8-BIT",
    "12-BIT",
    "DUAL-AUDIO",
    "BR-DISK",
    "RAW-HD",
    "WEB-DL",
    "WEB-RIP",
    "BLU-RAY",
    "H-264",
    "H-265",
    "X-264",
    "X-265",
    "BD-25",
    "BD-50",
    "BD-66",
    "BD-100",
];

/// Usenet obfuscation, re-tag, and hyphenated revision suffixes stripped before `-GROUP` extraction.
const USENET_AND_REV_HYPHEN_SUFFIXES: &[&str] = &[
    "-OBFUSCATED",
    "-SCRAMBLED",
    "-XPOST",
    "-POSTBOT",
    "-ASREQUESTED",
    "-RAKUV",
    "-NZBGEEK",
    "-CHAMELE0N",
    "-BUYMORE",
    "-WHITEREV",
    "-WRTEAM",
    "-RP",
    "-REPACK3",
    "-REPACK2",
    "-REPACK",
    "-PROPER3",
    "-PROPER2",
    "-PROPER",
    "-RERIP2",
    "-RERIP",
    "-REAL",
    "-1",
    "-2",
    "-3",
    "-4",
    "-5",
    "-6",
    "-7",
    "-8",
    "-9",
];

fn strip_trailing_revision_suffixes(mut tail: &str) -> &str {
    loop {
        let mut stripped = false;
        for suffix in [
            ".REPACK3",
            ".REPACK2",
            ".REPACK",
            ".PROPER3",
            ".PROPER2",
            ".PROPER",
            ".RERIP2",
            ".RERIP",
            ".REAL",
            " REPACK3",
            " REPACK2",
            " REPACK",
            " PROPER3",
            " PROPER2",
            " PROPER",
            " RERIP",
            " REAL",
        ] {
            if tail.len() > suffix.len()
                && tail.as_bytes()[tail.len() - suffix.len()..]
                    .eq_ignore_ascii_case(suffix.as_bytes())
            {
                tail = tail[..tail.len() - suffix.len()].trim();
                stripped = true;
                break;
            }
        }
        if !stripped {
            for suffix in USENET_AND_REV_HYPHEN_SUFFIXES {
                if tail.len() > suffix.len()
                    && tail.as_bytes()[tail.len() - suffix.len()..]
                        .eq_ignore_ascii_case(suffix.as_bytes())
                {
                    tail = tail[..tail.len() - suffix.len()].trim();
                    stripped = true;
                    break;
                }
            }
        }
        if !stripped {
            break;
        }
    }
    tail.trim()
}

fn is_compound_split(prefix: &str, raw_tail: &str) -> bool {
    let left = prefix
        .rsplit(|c: char| !c.is_ascii_alphanumeric())
        .next()
        .unwrap_or("");
    let right = raw_tail
        .split(|c: char| !c.is_ascii_alphanumeric())
        .next()
        .unwrap_or("");
    if left.is_empty() || right.is_empty() {
        return false;
    }
    let combined = format!("{}-{}", left.to_ascii_uppercase(), right.to_ascii_uppercase());
    COMPOUND_TECH_SUFFIXES.contains(&combined.as_str())
        || combined == "E-AC"
        || combined == "AC-3"
}

fn is_excluded_group_token(up: &str) -> bool {
    if is_tech_token(up) {
        return true;
    }
    matches!(
        up,
        "DL" | "RIP"
            | "HD"
            | "MA"
            | "RAY"
            | "WEB"
            | "BLURAY"
            | "REMUX"
            | "PROPER"
            | "PROPER2"
            | "PROPER3"
            | "REPACK"
            | "REPACK2"
            | "REPACK3"
            | "RERIP"
            | "RERIP2"
            | "REAL"
            | "AUDIO"
            | "DISK"
            | "X"
            | "BIT"
            | "OPUS"
            | "PCM"
            | "LPCM"
            | "MP3"
            | "MP2"
            | "VORBIS"
            | "WMA"
            | "WMAV1"
            | "WMAV2"
            | "WMAPRO"
            | "ALAC"
            | "SDR"
            | "3D"
            | "HSBS"
            | "FSBS"
            | "SBS"
            | "HOU"
            | "UNCUT"
            | "THEATRICAL"
            | "REMASTERED"
            | "REMASTER"
            | "HYBRID"
            | "REDUX"
            | "CRITERION"
            | "DDP"
            | "DD"
            | "TRUEHD"
            | "EXTENDED"
            | "IMAX"
            | "UNRATED"
            | "INTERNAL"
            | "MULTI"
            | "DUAL"
            | "ENG"
            | "ENGLISH"
            | "FRENCH"
            | "GERMAN"
            | "SPANISH"
            | "ITALIAN"
            | "JAPANESE"
            | "KOREAN"
            | "CHINESE"
            | "RUSSIAN"
            | "DUTCH"
            | "POLISH"
            | "DAN"
            | "NOR"
            | "FIN"
            | "SWE"
            | "POL"
            | "LAT"
            | "BD"
            | "DVD"
            | "SD"
            | "TS"
            | "TC"
            | "CAM"
            | "WP"
            | "SCR"
    )
}

pub(super) fn extract_release_group(
    stem: &str,
    tokens: &[TokenSpan<'_>],
    first_tech_idx: Option<usize>,
) -> Option<String> {
    extract_release_group_with_span(stem, tokens, first_tech_idx).0
}

/// Extract `(group_name, trailing_hyphen_group_start_byte)`.
/// `trailing_hyphen_group_start_byte` is `Some(offset)` only when extracted from a trailing
/// `-GROUP` suffix so `parser/mod.rs` can set `metadata_end` strictly before the group name.
pub(super) fn extract_release_group_with_span(
    stem: &str,
    tokens: &[TokenSpan<'_>],
    first_tech_idx: Option<usize>,
) -> (Option<String>, Option<usize>) {
    // Leading bracketed anime group `[SubsPlease]` (ignore non-group tags like `[1080p]` / `[REQ]`)
    if let Some(rest) = stem.strip_prefix('[')
        && let Some(end) = rest.find(']')
    {
        let grp = rest[..end].trim();
        if !grp.is_empty() && grp.len() <= 32 && !is_non_group_bracket_tag(grp) {
            return (Some(grp.to_string()), None);
        }
    }

    // Strip trailing bracketed tracker tags like `[rartv]`, `[eztv]`, `[TGx]` or `(1080p)`,
    // remembering a single trailing non-tech bracketed group like `[QxR]` as a fallback only
    // before any non-tracker/non-CRC bracket is seen.
    let mut cleaned = stem.trim();
    let mut trailing_bracket_group: Option<(&str, usize)> = None;
    let mut seen_non_tracker_bracket = false;
    loop {
        if let Some(open) = cleaned.rfind('[')
            && cleaned.ends_with(']')
            && open > 0
        {
            let inner = cleaned[open + 1..cleaned.len() - 1].trim();
            if !seen_non_tracker_bracket
                && trailing_bracket_group.is_none()
                && !inner.is_empty()
                && inner.len() <= 24
                && !inner.starts_with('.')
                && !inner.ends_with('.')
                && !inner.contains("..")
                && inner
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
                && inner.chars().any(|c| c.is_ascii_alphabetic())
                && !is_non_group_bracket_tag(inner)
            {
                trailing_bracket_group = Some((inner, open));
            }
            if !is_tracker_or_crc_bracket_tag(inner) {
                seen_non_tracker_bracket = true;
            }
            cleaned = cleaned[..open].trim_end();
            continue;
        }
        if let Some(open) = cleaned.rfind('(')
            && cleaned.ends_with(')')
            && open > 0
            && is_tech_or_tracker_paren(&cleaned[open + 1..cleaned.len() - 1])
        {
            let inner = &cleaned[open + 1..cleaned.len() - 1];
            if !is_tracker_paren(inner) {
                seen_non_tracker_bracket = true;
            }
            cleaned = cleaned[..open].trim_end();
            continue;
        }
        break;
    }
    cleaned = cleaned.trim_end_matches([']', ')']);

    // Strip Usenet re-tags and revision suffixes iteratively before checking hyphenated groups
    // or `rsplit_once('-')`.
    let cleaned_no_rev = strip_trailing_revision_suffixes(cleaned);

    for known in KNOWN_HYPHENATED_GROUPS {
        let needle_len = known.len() + 1;
        if cleaned_no_rev.len() > needle_len
            && cleaned_no_rev.as_bytes()[cleaned_no_rev.len() - needle_len] == b'-'
            && cleaned_no_rev.as_bytes()[cleaned_no_rev.len() - known.len()..]
                .eq_ignore_ascii_case(known.as_bytes())
        {
            let prefix_len = cleaned_no_rev.len() - needle_len;
            let prefix = &cleaned_no_rev[..prefix_len];
            let has_release_context = prefix.ends_with(']')
                || first_tech_idx.is_some_and(|idx| idx < prefix_len)
                || tokens.iter().any(|t| {
                    t.start < prefix_len && matches!(t.text, "WEB" | "BD" | "DVD" | "SD")
                });
            if has_release_context {
                let start = cleaned_no_rev.len() - known.len();
                return (Some(cleaned_no_rev[start..].to_string()), Some(prefix_len));
            }
        }
    }

    // Reject if the cleaned string ends in a compound technical token like `VC-1`, `MPEG-2`, `10-bit`.
    let cleaned_upper = cleaned_no_rev.to_ascii_uppercase();
    for compound in COMPOUND_TECH_SUFFIXES {
        if cleaned_upper.ends_with(compound) {
            let prefix_end = cleaned_upper.len() - compound.len();
            if prefix_end == 0 || !cleaned_upper.as_bytes()[prefix_end - 1].is_ascii_alphanumeric()
            {
                return match trailing_bracket_group {
                    Some((g, span)) => (Some(g.to_string()), Some(span)),
                    None => (None, None),
                };
            }
        }
    }

    // Trailing `-GROUP` (also tolerating dotted groups like `-YTS.MX`, `-E.N.D`).
    if let Some((prefix, raw_tail)) = cleaned_no_rev.rsplit_once('-') {
        if prefix.ends_with(char::is_whitespace) || raw_tail.starts_with(char::is_whitespace) {
            return match trailing_bracket_group {
                Some((g, span)) => (Some(g.to_string()), Some(span)),
                None => (None, None),
            };
        }
        // Never split inside compound technical tokens (`WEB-DL.DDP5.1`, `DTS-HD.MA.5.1`, `10-bit.x265`).
        if is_compound_split(prefix, raw_tail) {
            return match trailing_bracket_group {
                Some((g, span)) => (Some(g.to_string()), Some(span)),
                None => (None, None),
            };
        }
        let prefix_len = prefix.len();
        let has_release_context = prefix.ends_with(']')
            || first_tech_idx.is_some_and(|idx| idx < prefix_len)
            || tokens.iter().any(|t| {
                t.start < prefix_len && matches!(t.text, "WEB" | "BD" | "DVD" | "SD")
            });
        if !has_release_context {
            return match trailing_bracket_group {
                Some((g, span)) => (Some(g.to_string()), Some(span)),
                None => (None, None),
            };
        }

        let grp = raw_tail.trim();
        let grp_upper = grp.to_ascii_uppercase();
        let valid_group_chars = !grp.is_empty()
            && grp.len() <= 24
            && !grp.starts_with('.')
            && !grp.ends_with('.')
            && !grp.contains("..")
            && grp
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.'))
            && grp.chars().any(|c| c.is_ascii_alphabetic());

        if valid_group_chars
            && !is_excluded_group_token(&grp_upper)
            && find_first_technical_token(&grp_upper).is_none()
        {
            return (Some(grp.to_string()), Some(prefix_len));
        }
    }

    match trailing_bracket_group {
        Some((g, span)) => (Some(g.to_string()), Some(span)),
        None => (None, None),
    }
}
