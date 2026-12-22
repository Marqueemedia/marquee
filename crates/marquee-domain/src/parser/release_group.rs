//! Scene, P2P, and anime fansub release-group extraction from normalized release stems.
//!
//! Owns `extract_release_group`, handling leading `[Group]` anime tags, trailing `-GROUP` tags,
//! `KNOWN_HYPHENATED_GROUPS`, and tracker/revision suffix stripping. Does *not* own bad-group
//! scoring (`quality/simple.rs`) or technical token extraction (`metadata.rs`).
//! Invariant: never splits `COMPOUND_TECH_SUFFIXES` (e.g. `WEB-DL`, `DTS-HD`, `VC-1`) or CRC32 brackets as groups.

use super::metadata::find_first_technical_token;
use super::types::TokenSpan;

fn is_non_group_bracket_tag(grp: &str) -> bool {
    let trimmed = grp.trim();
    if trimmed.is_empty() {
        return true;
    }
    let up = trimmed.to_ascii_uppercase();
    // Skip 8-char hex CRC32 tags like `[A1B2C3D4]`
    if up.len() == 8 && up.bytes().all(|b| b.is_ascii_hexdigit()) {
        return true;
    }
    matches!(
        up.as_str(),
        "1080P"
            | "2160P"
            | "720P"
            | "480P"
            | "576P"
            | "1080I"
            | "720I"
            | "4K"
            | "UHD"
            | "REQ"
            | "TGX"
            | "EZTV"
            | "RARTV"
            | "RARBG"
            | "MULTI"
            | "DUAL"
            | "DUAL AUDIO"
            | "BATCH"
            | "BD"
            | "X264"
            | "X265"
            | "HEVC"
            | "AV1"
            | "HDR"
            | "HDR10"
            | "HDR10+"
            | "DV"
            | "FLAC"
    ) || up.bytes().all(|b| b.is_ascii_digit())
        || find_first_technical_token(&up).is_some()
}

fn is_tech_or_tracker_paren(inner: &str) -> bool {
    let trimmed = inner.trim();
    if trimmed.is_empty() {
        return true;
    }
    let up = trimmed.to_ascii_uppercase();
    find_first_technical_token(&up).is_some()
        || matches!(up.as_str(), "TGX" | "EZTV" | "RARTV" | "RARBG" | "REQ")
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
    "MPEG-2",
    "AC-3",
    "E-AC-3",
    "E-AC3",
    "DTS-X",
    "DTS-HD",
    "10-BIT",
    "8-BIT",
    "DUAL-AUDIO",
    "BR-DISK",
    "RAW-HD",
    "WEB-DL",
    "WEB-RIP",
    "BLU-RAY",
    "H-264",
    "H-265",
];

fn strip_trailing_revision_suffixes(mut tail: &str) -> &str {
    loop {
        let mut stripped = false;
        for suffix in [
            ".REPACK3",
            ".REPACK2",
            ".REPACK",
            ".PROPER2",
            ".PROPER",
            ".RERIP",
            ".REAL",
            " REPACK",
            " PROPER",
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
            break;
        }
    }
    tail.trim()
}

pub(super) fn extract_release_group(
    stem: &str,
    tokens: &[TokenSpan<'_>],
    first_tech_idx: Option<usize>,
) -> Option<String> {
    // Leading bracketed anime group `[SubsPlease]` (ignore non-group tags like `[1080p]` / `[REQ]`)
    if let Some(rest) = stem.strip_prefix('[')
        && let Some(end) = rest.find(']')
    {
        let grp = rest[..end].trim();
        if !grp.is_empty() && grp.len() <= 32 && !is_non_group_bracket_tag(grp) {
            return Some(grp.to_string());
        }
    }

    // Strip trailing bracketed tracker tags like `[rartv]`, `[eztv]`, `[TGx]` or `(1080p)`,
    // remembering a single trailing non-tech bracketed group like `[QxR]` as a fallback.
    let mut cleaned = stem.trim();
    let mut trailing_bracket_group: Option<&str> = None;
    loop {
        if let Some(open) = cleaned.rfind('[')
            && cleaned.ends_with(']')
            && open > 0
        {
            let inner = cleaned[open + 1..cleaned.len() - 1].trim();
            if trailing_bracket_group.is_none()
                && !inner.is_empty()
                && inner.len() <= 24
                && inner
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
                && !is_non_group_bracket_tag(inner)
            {
                trailing_bracket_group = Some(inner);
            }
            cleaned = cleaned[..open].trim_end();
            continue;
        }
        if let Some(open) = cleaned.rfind('(')
            && cleaned.ends_with(')')
            && open > 0
            && is_tech_or_tracker_paren(&cleaned[open + 1..cleaned.len() - 1])
        {
            cleaned = cleaned[..open].trim_end();
            continue;
        }
        break;
    }
    cleaned = cleaned.trim_end_matches([']', ')']);

    // Check known hyphenated groups first (e.g. `...-D-Z0N3`, `...-Hi-Fi`, `...-Erai-raws`),
    // still requiring release context before the leading `-` so ordinary titles never false-match.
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
                return Some(cleaned_no_rev[start..].to_string());
            }
        }
    }

    // Reject if the cleaned string ends in a compound technical token like `VC-1`, `MPEG-2`, `E-AC-3`, `10-bit`.
    let cleaned_upper = cleaned_no_rev.to_ascii_uppercase();
    for compound in COMPOUND_TECH_SUFFIXES {
        if cleaned_upper.ends_with(compound) {
            let prefix_end = cleaned_upper.len() - compound.len();
            if prefix_end == 0 || !cleaned_upper.as_bytes()[prefix_end - 1].is_ascii_alphanumeric()
            {
                return trailing_bracket_group.map(str::to_string);
            }
        }
    }

    // Trailing `-GROUP` (also tolerating dotted groups like `-YTS.MX`, `-E.N.D` and trailing
    // revision tags like `-NTb.REPACK` or `-NTb.PROPER.REAL`).
    // Reject `" - "` (whitespace adjacent to the hyphen) so episode titles like
    // `House (2004) - S01E01 - Pilot` are never misread as `-GROUP`.
    if let Some((prefix, raw_tail)) = cleaned.rsplit_once('-') {
        if prefix.ends_with(char::is_whitespace) || raw_tail.starts_with(char::is_whitespace) {
            return trailing_bracket_group.map(str::to_string);
        }
        // Require a whole-token technical marker before `-GROUP` (or bracketed metadata `]`)
        // so hyphenated episode titles like `Isaac - S01E01 - Half-Wit` or
        // `The.Withdrawal - S01E01 - Spider-Man` never false-match `aac`/`hdr` substrings.
        let prefix_len = prefix.len();
        let has_release_context = prefix.ends_with(']')
            || first_tech_idx.is_some_and(|idx| idx < prefix_len)
            || tokens.iter().any(|t| {
                t.start < prefix_len && matches!(t.text, "WEB" | "BD" | "DVD" | "SD")
            });
        if !has_release_context {
            return trailing_bracket_group.map(str::to_string);
        }

        let grp = strip_trailing_revision_suffixes(raw_tail.trim());
        let valid_group_chars = !grp.is_empty()
            && grp.len() <= 24
            && !grp.starts_with('.')
            && !grp.ends_with('.')
            && !grp.contains("..")
            && grp
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.'))
            // Reject pure-digit tails like `-1` / `-2` / `-2024`
            && grp.chars().any(|c| c.is_ascii_alphabetic());

        if valid_group_chars
            && !matches!(
                grp.to_ascii_uppercase().as_str(),
                "DL" | "RIP"
                    | "HD"
                    | "MA"
                    | "RAY"
                    | "WEB"
                    | "BLURAY"
                    | "1080P"
                    | "2160P"
                    | "720P"
                    | "480P"
                    | "576P"
                    | "X264"
                    | "X265"
                    | "H264"
                    | "H265"
                    | "HEVC"
                    | "AV1"
                    | "XVID"
                    | "DIVX"
                    | "ATMOS"
                    | "HDR"
                    | "HDR10"
                    | "DV"
                    | "DOVI"
                    | "10BIT"
                    | "8BIT"
                    | "BIT"
                    | "DTS"
                    | "AAC"
                    | "AC3"
                    | "EAC3"
                    | "FLAC"
                    | "PROPER"
                    | "REPACK"
                    | "REAL"
                    | "AUDIO"
                    | "DISK"
                    | "X"
            )
        {
            return Some(grp.to_string());
        }
    }

    trailing_bracket_group.map(str::to_string)
}
