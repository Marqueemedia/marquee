//! Technical release-metadata extractors (resolution, source, codecs, HDR, audio, edition, language, revision).
//!
//! Owns `TECH_TOKENS`, `find_first_technical_token`, `is_video_file`, `is_anime_extra_filename`,
//! `extract_languages`, and internal token-span extractors called by `parser/mod.rs`. Does *not*
//! own release-group extraction (`release_group.rs`) or episode parsing (`episodes.rs`).
//! Invariant: gates short/ambiguous tokens (`DV`, `Proper`, `Opus`, editions) to the post-title metadata span.

use std::path::Path;

use super::release_group::extract_release_group;
use super::types::{
    ReleaseRevision, TokenSpan, VIDEO_EXTENSIONS, has_bounded_pattern, strip_known_extension,
    tokenize_alnum, tokens_has, tokens_has_chan_since, tokens_has_seq, tokens_has_seq_since,
    tokens_has_since,
};

pub(super) const TECH_TOKENS: &[&str] = &[
    "2160P",
    "1080P",
    "1080I",
    "720P",
    "720I",
    "480P",
    "576P",
    "4320P",
    "4K",
    "8K",
    "UHD",
    "BLURAY",
    "BDRIP",
    "BRRIP",
    "REMUX",
    "BDMV",
    "BRDISK",
    "WEBDL",
    "WEBRIP",
    "HDTV",
    "PDTV",
    "TVRIP",
    "SDTV",
    "DVDRIP",
    "HDCAM",
    "CAMRIP",
    "WORKPRINT",
    "HDTS",
    "TELESYNC",
    "TELECINE",
    "DVDSCR",
    "BDSCR",
    "WEBSCR",
    "SCREENER",
    "X264",
    "X265",
    "H264",
    "H265",
    "AVC",
    "HEVC",
    "AV1",
    "VP9",
    "VC1",
    "MPEG2",
    "XVID",
    "DIVX",
    "HDR",
    "HDR10",
    "HDR10PLUS",
    "HLG",
    "DOVI",
    "ATMOS",
    "TRUEHD",
    "DTS",
    "DTSHD",
    "DTSHDMA",
    "DTSX",
    "DDP",
    "EAC3",
    "AC3",
    "AAC",
    "FLAC",
    "LPCM",
    "10BIT",
    "8BIT",
    "HI10P",
    "HI10",
    "PROPER2",
    "REPACK",
    "REPACK2",
    "REPACK3",
    "RERIP",
    "UNCENSORED",
    "MULTI",
];

pub fn find_first_technical_token(upper: &str) -> Option<usize> {
    let bytes = upper.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphanumeric() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
                i += 1;
            }
            let tok = &upper[start..i];
            if TECH_TOKENS.contains(&tok) {
                return Some(start);
            }
            // Match channel-suffixed audio tags like DDP5, DDP51, DD5, AAC2, AC3
            for prefix in ["DDP", "DD", "AAC", "AC3", "DTS"] {
                if let Some(rest) = tok.strip_prefix(prefix) {
                    let rb = rest.as_bytes();
                    if (rb.len() == 1
                        && matches!(rb[0], b'1' | b'2' | b'5' | b'6' | b'7' | b'8'))
                        || matches!(rest, "10" | "20" | "21" | "50" | "51" | "61" | "71")
                    {
                        return Some(start);
                    }
                }
            }
            // Handle hyphen/dot/colon compound tech tokens:
            // WEB-DL, WEB-RIP, BLU-RAY, H.264, H-264, H.265, H-265, DTS-HD, DTS:X, DTS-X,
            // VC-1, MPEG-2, AC-3, E-AC3, E-AC-3, DD+, BR-DISK, RAW-HD
            if i < bytes.len() && matches!(bytes[i], b'-' | b'.' | b':') && i + 1 < bytes.len() {
                let mut end = i + 1;
                while end < bytes.len() && bytes[end].is_ascii_alphanumeric() {
                    end += 1;
                }
                let combined = &upper[start..end];
                if matches!(
                    combined,
                    "WEB-DL"
                        | "WEB-RIP"
                        | "BLU-RAY"
                        | "H.264"
                        | "H-264"
                        | "H.265"
                        | "H-265"
                        | "DTS-HD"
                        | "DTS:X"
                        | "DTS-X"
                        | "VC-1"
                        | "MPEG-2"
                        | "AC-3"
                        | "E-AC3"
                        | "BR-DISK"
                        | "RAW-HD"
                ) {
                    return Some(start);
                }
                if combined == "E-AC" && upper[start..].starts_with("E-AC-3") {
                    return Some(start);
                }
            }
            if tok == "DD" && i < bytes.len() && bytes[i] == b'+' {
                return Some(start);
            }
        } else {
            i += 1;
        }
    }
    None
}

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

    // Pass 1: Prefer parenthesized year `(2024)` (preferring matches before `limit`).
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
    if let Some(found) = paren_before_limit.or(paren_any) {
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
    found
}

pub(super) fn extract_resolution(upper: &str, tokens: &[TokenSpan<'_>]) -> Option<String> {
    if tokens_has(tokens, "4320P") || tokens_has(tokens, "8K") {
        Some("4320p".to_string())
    } else if tokens_has(tokens, "2160P")
        || upper.contains("3840X2160")
        || tokens_has(tokens, "4K")
        || tokens_has(tokens, "UHD")
    {
        Some("2160p".to_string())
    } else if tokens_has(tokens, "1080P") || upper.contains("1920X1080") {
        Some("1080p".to_string())
    } else if tokens_has(tokens, "1080I") {
        Some("1080i".to_string())
    } else if tokens_has(tokens, "720P") || upper.contains("1280X720") {
        Some("720p".to_string())
    } else if tokens_has(tokens, "720I") {
        Some("720i".to_string())
    } else if tokens_has(tokens, "576P") {
        Some("576p".to_string())
    } else if tokens_has(tokens, "480P") || upper.contains("848X480") {
        Some("480p".to_string())
    } else {
        None
    }
}

pub(super) fn extract_quality_modifier(upper: &str, tokens: &[TokenSpan<'_>]) -> Option<String> {
    if tokens_has(tokens, "REMUX") {
        Some("REMUX".to_string())
    } else if tokens_has(tokens, "BRDISK")
        || upper.contains("BR-DISK")
        || tokens_has(tokens, "BDMV")
        || tokens_has(tokens, "BD25")
        || tokens_has(tokens, "BD50")
    {
        Some("BRDISK".to_string())
    } else if tokens_has(tokens, "RAWHD") || upper.contains("RAW-HD") {
        Some("RAWHD".to_string())
    } else if tokens_has(tokens, "REGIONAL") {
        Some("REGIONAL".to_string())
    } else {
        None
    }
}

pub(super) fn extract_quality_source(
    upper: &str,
    tokens: &[TokenSpan<'_>],
    metadata_start: usize,
) -> Option<String> {
    let has_unambiguous_cam = tokens_has(tokens, "HDCAM")
        || tokens_has(tokens, "CAMRIP")
        || tokens_has(tokens, "WORKPRINT");
    let has_unambiguous_ts = tokens_has(tokens, "HDTS")
        || tokens_has(tokens, "TSRIP")
        || tokens_has(tokens, "TELESYNC")
        || tokens_has(tokens, "TELECINE")
        || tokens_has(tokens, "HDTC")
        || tokens_has(tokens, "DVDSCR")
        || tokens_has(tokens, "BDSCR")
        || tokens_has(tokens, "WEBSCR")
        || tokens_has(tokens, "SCREENER");

    if has_unambiguous_cam {
        Some("CAM".to_string())
    } else if has_unambiguous_ts {
        Some("Telesync".to_string())
    } else if tokens_has(tokens, "BLURAY")
        || upper.contains("BLU-RAY")
        || tokens_has(tokens, "BDRIP")
        || tokens_has(tokens, "BRRIP")
        || tokens_has(tokens, "REMUX")
        || tokens_has(tokens, "BDMV")
        || tokens_has(tokens, "BRDISK")
        || upper.contains("BR-DISK")
        || tokens_has_since(tokens, metadata_start, "BD")
    {
        Some("BluRay".to_string())
    } else if upper.contains("WEB-DL")
        || tokens_has(tokens, "WEBDL")
        || (tokens_has_since(tokens, metadata_start, "WEB")
            && !tokens_has(tokens, "WEBRIP")
            && !upper.contains("WEB-RIP"))
    {
        Some("WEB-DL".to_string())
    } else if tokens_has(tokens, "WEBRIP") || upper.contains("WEB-RIP") {
        Some("WEBRip".to_string())
    } else if tokens_has(tokens, "HDTV")
        || tokens_has(tokens, "PDTV")
        || tokens_has(tokens, "TVRIP")
    {
        Some("HDTV".to_string())
    } else if tokens_has(tokens, "DVDRIP")
        || tokens_has_since(tokens, metadata_start, "DVD")
        || tokens_has(tokens, "SDTV")
    {
        Some("DVD".to_string())
    } else if tokens_has_since(tokens, metadata_start, "CAM")
        || tokens_has_since(tokens, metadata_start, "WP")
    {
        Some("CAM".to_string())
    } else if tokens_has_since(tokens, metadata_start, "TS")
        || tokens_has_since(tokens, metadata_start, "TC")
        || tokens_has_since(tokens, metadata_start, "SCR")
    {
        Some("Telesync".to_string())
    } else {
        None
    }
}

pub(super) fn extract_video_codec(upper: &str, tokens: &[TokenSpan<'_>]) -> Option<String> {
    if tokens_has(tokens, "AV1") {
        Some("AV1".to_string())
    } else if tokens_has(tokens, "HEVC")
        || tokens_has(tokens, "X265")
        || tokens_has(tokens, "H265")
        || tokens_has_seq(tokens, &["H", "265"])
    {
        Some("HEVC".to_string())
    } else if tokens_has(tokens, "X264")
        || tokens_has(tokens, "H264")
        || tokens_has_seq(tokens, &["H", "264"])
        || tokens_has(tokens, "AVC")
    {
        Some("H.264".to_string())
    } else if tokens_has(tokens, "VP9") {
        Some("VP9".to_string())
    } else if upper.contains("VC-1") || tokens_has(tokens, "VC1") {
        Some("VC-1".to_string())
    } else if tokens_has(tokens, "MPEG2") || upper.contains("MPEG-2") {
        Some("MPEG2".to_string())
    } else if tokens_has(tokens, "XVID") || tokens_has(tokens, "DIVX") {
        Some("XviD".to_string())
    } else {
        None
    }
}

pub(super) fn extract_hdr_format(
    upper: &str,
    tokens: &[TokenSpan<'_>],
    metadata_start: usize,
    trailing_group: Option<&str>,
) -> Option<String> {
    let trailing_group_is_dv = trailing_group.is_some_and(|g| g.eq_ignore_ascii_case("DV"));
    let dv_token_in_meta = tokens.iter().enumerate().any(|(idx, t)| {
        let is_trailing_hyphen_dv = idx + 1 == tokens.len()
            && t.start > 0
            && upper.as_bytes()[t.start - 1] == b'-';
        t.start >= metadata_start
            && t.text == "DV"
            && !is_trailing_hyphen_dv
            && !(trailing_group_is_dv && idx + 1 == tokens.len())
    });

    let has_dv = tokens_has(tokens, "DOVI")
        || tokens_has_seq(tokens, &["DOLBY", "VISION"])
        || dv_token_in_meta;
    let has_hdr10_plus = upper.contains("HDR10+") || tokens_has(tokens, "HDR10PLUS");
    let has_hdr10 = tokens_has(tokens, "HDR10") || tokens_has_since(tokens, metadata_start, "HDR");
    let has_hlg = tokens_has(tokens, "HLG");

    if has_dv && has_hdr10_plus {
        Some("DV HDR10+".to_string())
    } else if has_hdr10_plus {
        Some("HDR10+".to_string())
    } else if has_dv && has_hdr10 {
        Some("DV HDR10".to_string())
    } else if has_dv {
        Some("DV".to_string())
    } else if has_hdr10 {
        Some("HDR10".to_string())
    } else if has_hlg {
        Some("HLG".to_string())
    } else {
        None
    }
}

pub(super) fn extract_audio_codec(
    upper: &str,
    tokens: &[TokenSpan<'_>],
    metadata_start: usize,
) -> Option<String> {
    let has_atmos = tokens_has(tokens, "ATMOS");
    if tokens_has(tokens, "TRUEHD") && has_atmos {
        Some("TrueHD Atmos".to_string())
    } else if tokens_has(tokens, "TRUEHD") {
        Some("TrueHD".to_string())
    } else if upper.contains("DTS:X")
        || upper.contains("DTS-X")
        || tokens_has(tokens, "DTSX")
        || tokens_has_seq_since(tokens, metadata_start, &["DTS", "X"])
    {
        Some("DTS:X".to_string())
    } else if upper.contains("DTS-HD")
        || tokens_has(tokens, "DTSHD")
        || tokens_has(tokens, "DTSHDMA")
        || tokens_has_seq(tokens, &["DTS", "HD"])
    {
        let has_ma = tokens_has(tokens, "DTSHDMA")
            || tokens_has_seq(tokens, &["DTS", "HD", "MA"])
            || tokens_has_seq(tokens, &["DTSHD", "MA"]);
        let has_hr = !has_ma
            && (tokens_has_seq(tokens, &["DTS", "HD", "HR"])
                || tokens_has_seq(tokens, &["DTS", "HD", "HRA"])
                || tokens_has_seq(tokens, &["DTSHD", "HR"])
                || tokens_has_seq(tokens, &["DTSHD", "HRA"])
                || tokens_has(tokens, "DTSHDHR"));
        if has_hr {
            Some("DTS-HD HR".to_string())
        } else {
            Some("DTS-HD MA".to_string())
        }
    } else if tokens_has_chan_since(tokens, 0, "DDP")
        || upper.contains("DD+")
        || tokens_has(tokens, "EAC3")
        || upper.contains("E-AC-3")
        || upper.contains("E-AC3")
    {
        if has_atmos {
            Some("DDP Atmos".to_string())
        } else {
            Some("DDP".to_string())
        }
    } else if tokens_has_chan_since(tokens, metadata_start, "AC3")
        || upper.contains("AC-3")
        || tokens_has_chan_since(tokens, metadata_start, "DD")
    {
        Some("AC3".to_string())
    } else if tokens_has(tokens, "FLAC") {
        Some("FLAC".to_string())
    } else if tokens_has_chan_since(tokens, metadata_start, "AAC") {
        Some("AAC".to_string())
    } else if tokens_has_chan_since(tokens, metadata_start, "DTS") {
        Some("DTS".to_string())
    } else if tokens_has_since(tokens, metadata_start, "OPUS") {
        Some("Opus".to_string())
    } else if tokens_has(tokens, "LPCM") || tokens_has_since(tokens, metadata_start, "PCM") {
        Some("PCM".to_string())
    } else {
        None
    }
}

pub(super) fn extract_audio_channels(
    upper: &str,
    tokens: &[TokenSpan<'_>],
    metadata_start: usize,
) -> Option<String> {
    let meta_upper = upper.get(metadata_start..).unwrap_or("");
    if has_bounded_pattern(meta_upper, "7.1.4") {
        return Some("7.1.4".to_string());
    }
    for pat in ["7.1", "6.1", "5.1", "5.0", "2.1", "2.0", "1.0"] {
        if has_bounded_pattern(meta_upper, pat) {
            return Some(pat.to_string());
        }
    }
    // Dotless channel suffixes attached to audio codecs (e.g. `DDP51`, `DD51`, `AAC20`, `DDP71`)
    for tok in tokens.iter().filter(|t| t.start >= metadata_start) {
        for prefix in ["DDP", "EAC3", "AC3", "DD", "AAC", "DTS"] {
            if let Some(rest) = tok.text.strip_prefix(prefix) {
                match rest {
                    "71" => return Some("7.1".to_string()),
                    "61" => return Some("6.1".to_string()),
                    "51" => return Some("5.1".to_string()),
                    "50" => return Some("5.0".to_string()),
                    "21" => return Some("2.1".to_string()),
                    "20" => return Some("2.0".to_string()),
                    "10" => return Some("1.0".to_string()),
                    _ => {}
                }
            }
        }
    }
    None
}

pub fn extract_languages(upper: &str) -> Vec<String> {
    let tokens = tokenize_alnum(upper);
    extract_languages_with_tokens(upper, &tokens, 0)
}

pub(super) fn extract_languages_with_tokens(
    upper: &str,
    tokens: &[TokenSpan<'_>],
    metadata_start: usize,
) -> Vec<String> {
    let mut langs: Vec<String> = Vec::new();
    let mut push_unique = |name: &str| {
        if !langs.iter().any(|l| l.eq_ignore_ascii_case(name)) {
            langs.push(name.to_string());
        }
    };

    if tokens_has_since(tokens, metadata_start, "MULTI")
        || tokens_has_since(tokens, metadata_start, "MULTILINGUAL")
    {
        push_unique("Multi");
    }
    let meta_upper = upper.get(metadata_start..).unwrap_or("");
    if meta_upper.contains("DUAL.AUDIO")
        || meta_upper.contains("DUAL AUDIO")
        || meta_upper.contains("DUAL-AUDIO")
        || tokens_has_since(tokens, metadata_start, "DUALAUDIO")
    {
        push_unique("Dual Audio");
    }

    // Match all language words, scene tags, and 3-letter ISO codes strictly in the metadata region
    // (`metadata_start..`) so nationality words in media titles (`The French Dispatch`,
    // `The Italian Job`, `The Danish Girl`, `My Big Fat Greek Wedding`, `The Spanish Prisoner`,
    // `The Chi`) never trigger false non-English detection. Direct `extract_languages(upper)` calls
    // pass `metadata_start = 0` so metadata-only inputs continue to match.
    const LANG_ENTRIES: &[(&[&str], &[&str], &str)] = &[
        (&["ENGLISH"], &["ENG"], "English"),
        (
            &["FRENCH", "TRUEFRENCH", "VFF", "VFQ", "VFI", "VFB", "VF2", "SUBFRENCH"],
            &["FRA", "FRE"],
            "French",
        ),
        (&["GERMAN", "DEUTSCH"], &["GER", "DEU"], "German"),
        (
            &["SPANISH", "ESPANOL", "CASTELLANO"],
            &["SPA", "ESP"],
            "Spanish",
        ),
        (&["ITALIAN", "ITALIANO"], &["ITA"], "Italian"),
        (&["JAPANESE"], &["JAP", "JPN"], "Japanese"),
        (&["KOREAN"], &["KOR"], "Korean"),
        (&["CHINESE", "MANDARIN", "CANTONESE"], &["CHI", "ZHO"], "Chinese"),
        (&["RUSSIAN"], &["RUS"], "Russian"),
        (&["PORTUGUESE"], &["POR"], "Portuguese"),
        (&["POLISH", "PLDUB", "LEKTOR"], &["POL"], "Polish"),
        (&["DUTCH", "FLEMISH"], &["NLD", "DUT"], "Dutch"),
        (&["SWEDISH"], &["SWE"], "Swedish"),
        (&["NORWEGIAN"], &["NOR"], "Norwegian"),
        (&["DANISH"], &["DAN"], "Danish"),
        (&["FINNISH"], &["FIN"], "Finnish"),
        (&["HINDI"], &["HIN"], "Hindi"),
        (&["ARABIC"], &["ARA"], "Arabic"),
        (&["TURKISH"], &["TUR"], "Turkish"),
        (&["CZECH"], &["CZE", "CES"], "Czech"),
        (&["HUNGARIAN"], &["HUN"], "Hungarian"),
        (&["GREEK"], &["GRE", "ELL"], "Greek"),
        (&["HEBREW"], &["HEB"], "Hebrew"),
        (&["THAI"], &["THA"], "Thai"),
        (&["VIETNAMESE"], &["VIE"], "Vietnamese"),
        (&["UKRAINIAN"], &["UKR"], "Ukrainian"),
    ];

    for (long_toks, short_iso, label) in LANG_ENTRIES {
        if long_toks
            .iter()
            .any(|t| tokens_has_since(tokens, metadata_start, t))
            || short_iso
                .iter()
                .any(|t| tokens_has_since(tokens, metadata_start, t))
        {
            push_unique(label);
        }
    }

    // Distinguish regional Portuguese (Brazil) and Spanish (Latino) variants.
    if tokens_has_since(tokens, metadata_start, "BRAZILIAN")
        || tokens_has_since(tokens, metadata_start, "PTBR")
        || tokens_has_since(tokens, metadata_start, "DUBLADO")
        || tokens_has_seq_since(tokens, metadata_start, &["PT", "BR"])
    {
        push_unique("Portuguese (Brazil)");
    }
    if tokens_has_since(tokens, metadata_start, "LATINO")
        || tokens_has_since(tokens, metadata_start, "LAT")
        || tokens_has_seq_since(tokens, metadata_start, &["ES", "LA"])
        || tokens_has_seq_since(tokens, metadata_start, &["ES", "419"])
    {
        push_unique("Spanish (Latino)");
    }

    if langs.is_empty() {
        langs.push("English".to_string());
    }

    langs
}

pub(super) fn extract_edition(stem: &str, metadata_start: usize) -> Option<String> {
    // Explicit `{edition-...}` tag is always honored regardless of position.
    let lower = stem.to_ascii_lowercase();
    if let Some(idx) = lower.find("{edition-") {
        let rest = &stem[idx + 9..];
        if let Some(end) = rest.find('}') {
            let val = rest[..end].trim();
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }

    // Only scan the metadata region (after year / season / air_date / first tech marker)
    // so titles like `Uncut Gems`, `The Final Cut`, or `Super Hybrid` never false-positive.
    let meta_slice = stem.get(metadata_start..).unwrap_or("");
    if meta_slice.is_empty() {
        return None;
    }

    // Strip apostrophes so "Director's Cut" and "Directors.Cut" normalize identically.
    let normalized = meta_slice.replace(['\'', '’'], "");
    let tokens: Vec<String> = normalized
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
        .collect();

    let has_seq = |seq: &[&str]| -> bool {
        if seq.is_empty() || tokens.len() < seq.len() {
            return false;
        }
        tokens
            .windows(seq.len())
            .any(|w| w.iter().zip(seq.iter()).all(|(a, b)| a == b))
    };

    const MULTI_WORD_EDITIONS: &[(&[&str], &str)] = &[
        (&["imax", "enhanced"], "IMAX Enhanced"),
        (&["directors", "cut"], "Director's Cut"),
        (&["director", "cut"], "Director's Cut"),
        (&["extended", "cut"], "Extended Cut"),
        (&["extended", "edition"], "Extended Edition"),
        (&["final", "cut"], "Final Cut"),
        (&["ultimate", "cut"], "Ultimate Cut"),
        (&["ultimate", "edition"], "Ultimate Edition"),
        (&["special", "edition"], "Special Edition"),
        (&["collectors", "edition"], "Collector's Edition"),
        (&["anniversary", "edition"], "Anniversary Edition"),
        (&["theatrical", "cut"], "Theatrical"),
        (&["theatrical", "edition"], "Theatrical"),
        (&["open", "matte"], "Open Matte"),
        (&["criterion", "collection"], "Criterion"),
        (&["criterion", "edition"], "Criterion"),
        (&["rogue", "cut"], "Rogue Cut"),
        (&["assembly", "cut"], "Assembly Cut"),
        (&["unrated", "cut"], "Unrated"),
        (&["unrated", "edition"], "Unrated"),
    ];

    for (seq, label) in MULTI_WORD_EDITIONS {
        if has_seq(seq) {
            return Some((*label).to_string());
        }
    }

    const SINGLE_TOKEN_EDITIONS: &[(&str, &str)] = &[
        ("imax", "IMAX"),
        ("extended", "Extended"),
        ("unrated", "Unrated"),
        ("theatrical", "Theatrical"),
        ("uncut", "Uncut"),
        ("remastered", "Remastered"),
        ("redux", "Redux"),
        ("criterion", "Criterion"),
        ("hybrid", "Hybrid"),
    ];

    for (tok, label) in SINGLE_TOKEN_EDITIONS {
        if tokens.iter().any(|t| t == tok) {
            return Some((*label).to_string());
        }
    }

    None
}

/// Extract `PROPER`, `REPACK`, `REPACK2`, `RERIP`, `REAL`, and anime `v2`/`v3` revision metadata.
pub(super) fn extract_revision_with_tokens(
    tokens: &[TokenSpan<'_>],
    metadata_start: usize,
) -> ReleaseRevision {
    let mut rev = ReleaseRevision::default();
    for tok in tokens {
        if tok.start >= metadata_start {
            match tok.text {
                "REAL" => rev.real = rev.real.saturating_add(1),
                "PROPER" => rev.version = rev.version.max(2),
                "PROPER2" => rev.version = rev.version.max(3),
                "REPACK" | "RERIP" => {
                    rev.version = rev.version.max(2);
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
                // Standalone `v2`..`v9` in metadata region (e.g. `Show.S01E01.v2.1080p` or `Show - 01 v2 (1080p)`)
                t if t.len() == 2
                    && t.as_bytes()[0] == b'V'
                    && matches!(t.as_bytes()[1], b'2'..=b'9') =>
                {
                    let ver = t.as_bytes()[1] - b'0';
                    rev.version = rev.version.max(ver);
                }
                _ => {}
            }
        }

        // Attached episode version suffix: `01v2`, `E05v2`, `1071v3`, `S01E01v2`
        if let Some((prefix, ver_str)) = tok.text.rsplit_once('V')
            && !prefix.is_empty()
            && ver_str.len() == 1
            && let Ok(ver) = ver_str.parse::<u8>()
            && (2..=9).contains(&ver)
            && prefix.as_bytes().last().is_some_and(|b| b.is_ascii_digit())
            && is_episode_version_prefix(prefix)
        {
            rev.version = rev.version.max(ver);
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

pub(super) fn extract_bit_depth_with_tokens(
    upper: &str,
    tokens: &[TokenSpan<'_>],
) -> Option<u8> {
    if tokens_has(tokens, "10BIT")
        || upper.contains("10-BIT")
        || upper.contains("10 BIT")
        || tokens_has(tokens, "HI10P")
        || tokens_has(tokens, "HI10")
    {
        Some(10)
    } else if tokens_has(tokens, "8BIT") || upper.contains("8-BIT") || upper.contains("8 BIT") {
        Some(8)
    } else {
        None
    }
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

pub(super) fn is_anime_extra_with_group(raw_stem: &str, trailing_group: Option<&str>) -> bool {
    let stem = raw_stem.to_ascii_lowercase();
    let tokens: Vec<&str> = stem
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();

    if stem.contains("creditless") || stem.contains("textless") {
        return true;
    }

    // Never treat a trailing `-GROUP` release group (e.g. `...x264-CM`) as an anime extra.
    let trailing_group_lower = trailing_group.map(|g| g.to_ascii_lowercase());
    let last_idx = tokens.len().saturating_sub(1);
    let has_anime_bracket = raw_stem.contains('[');

    for (idx, tok) in tokens.iter().enumerate() {
        if *tok == "ncop"
            || *tok == "nced"
            || (tok.starts_with("ncop") && tok[4..].chars().all(|c| c.is_ascii_digit() || c == 'v'))
            || (tok.starts_with("nced") && tok[4..].chars().all(|c| c.is_ascii_digit() || c == 'v'))
            || *tok == "bdmenu"
            || *tok == "dvdmenu"
        {
            return true;
        }

        if idx == last_idx && trailing_group_lower.as_deref() == Some(*tok) {
            continue;
        }

        // Numbered `pv01`/`cm01` are unambiguously anime promo extras.
        // Bare `pv`/`cm` require standalone, delimited (` - pv`, `[pv]`, `(pv)`), or bracketed anime context
        // so non-anime titles like `CM Punk (2024)` or `100 cm (2020)` are not falsely flagged.
        let is_numbered_pv_cm = (tok.starts_with("pv") || tok.starts_with("cm"))
            && tok.len() > 2
            && tok.len() <= 4
            && tok[2..].chars().all(|c| c.is_ascii_digit());
        if is_numbered_pv_cm {
            return true;
        }
        if *tok == "pv" || *tok == "cm" {
            // Skip physical measurements such as `5 cm per Second` or `100 cm`.
            let prev = idx.checked_sub(1).and_then(|i| tokens.get(i)).copied();
            if *tok == "cm" && prev.is_some_and(|p| p.chars().all(|c| c.is_ascii_digit())) {
                continue;
            }
            let is_standalone = tokens.len() == 1;
            let is_delimited = stem.contains(&format!(" - {tok}"))
                || stem.contains(&format!("[{tok}]"))
                || stem.contains(&format!("({tok})"));
            if is_standalone || is_delimited || (has_anime_bracket && idx > 0) {
                return true;
            }
        }

        if *tok == "menu" || *tok == "menus" {
            let prev = idx.checked_sub(1).and_then(|i| tokens.get(i)).copied();
            let next = tokens.get(idx + 1).copied();
            let is_standalone = tokens.len() == 1;
            let has_disc_prefix = matches!(prev, Some("bd" | "dvd" | "disc" | "bluray" | "bdmv"));
            let has_number_suffix = next
                .map(|n| !n.is_empty() && n.len() <= 2 && n.chars().all(|c| c.is_ascii_digit()))
                .unwrap_or(false);
            let is_delimited_extra =
                stem.contains(" - menu") || stem.contains("[menu]") || stem.contains("(menu)");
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
            lower
                .strip_prefix(prefix)
                .is_some_and(|rest| !rest.is_empty() && rest.chars().take(1).all(|c| c.is_ascii_digit()))
        });
    let is_sample_suffix = lower.ends_with(".sample")
        || lower.ends_with("-sample")
        || lower.ends_with("_sample");
    let is_scene_sample_group = tokens.len() >= 3
        && lower.rsplit_once('-').is_some_and(|(prefix, group)| {
            !group.is_empty()
                && group.chars().all(|c| c.is_ascii_alphanumeric())
                && group.chars().any(|c| c.is_ascii_alphabetic())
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
            || (t.starts_with("ncop") && t[4..].chars().all(|c| c.is_ascii_digit() || c == 'v'))
            || (t.starts_with("nced") && t[4..].chars().all(|c| c.is_ascii_digit() || c == 'v'))
            || *t == "bdmenu"
            || *t == "dvdmenu"
    }) || lower.contains("creditless")
        || lower.contains("textless");
    !(is_sample || is_trailer || is_unambiguous_extra)
}
