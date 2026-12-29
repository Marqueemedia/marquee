//! Technical token classification and resolution, source, modifier, HDR, codec, and audio extractors.
//!
//! Owns `is_tech_token`, `find_first_technical_token`, and bounded extractors over
//! `metadata_start..metadata_end`. Does *not* own language (`language.rs`) or edition/revision
//! (`edition.rs`). Invariant: explicit numeric resolutions outrank `4K`/`UHD`/`8K` marketing tags.

use super::super::types::TokenSpan;

/// Compiler-optimized O(1) lookup for unambiguous technical release tokens.
#[inline]
pub(in crate::parser) fn is_tech_token(tok: &str) -> bool {
    matches!(
        tok,
        "2160P"
            | "1080P"
            | "1080I"
            | "720P"
            | "720I"
            | "480P"
            | "480I"
            | "576P"
            | "576I"
            | "4320P"
            | "4K"
            | "8K"
            | "UHD"
            | "BLURAY"
            | "BDRIP"
            | "BRRIP"
            | "REMUX"
            | "BDMV"
            | "BRDISK"
            | "BD25"
            | "BD50"
            | "BD66"
            | "BD100"
            | "WEBDL"
            | "WEBRIP"
            | "WEBDLRIP"
            | "HDTV"
            | "PDTV"
            | "TVRIP"
            | "SDTV"
            | "DVDRIP"
            | "HDCAM"
            | "CAMRIP"
            | "WORKPRINT"
            | "HDTS"
            | "TSRIP"
            | "HDTC"
            | "TELESYNC"
            | "TELECINE"
            | "DVDSCR"
            | "BDSCR"
            | "WEBSCR"
            | "SCREENER"
            | "X264"
            | "X265"
            | "H264"
            | "H265"
            | "AVC"
            | "HEVC"
            | "AV1"
            | "VP9"
            | "VC1"
            | "MPEG2"
            | "MPEG2VIDEO"
            | "MPEG4"
            | "MPEG1"
            | "MPEG1VIDEO"
            | "MSMPEG4"
            | "MSMPEG4V1"
            | "MSMPEG4V2"
            | "MSMPEG4V3"
            | "VP8"
            | "WMV1"
            | "WMV2"
            | "WMV3"
            | "THEORA"
            | "H263"
            | "H263P"
            | "FLV1"
            | "PRORES"
            | "DNXHD"
            | "DNXHR"
            | "XVID"
            | "DIVX"
            | "MP3"
            | "MP2"
            | "VORBIS"
            | "WMA"
            | "WMAV1"
            | "WMAV2"
            | "WMAPRO"
            | "ALAC"
            | "HDR"
            | "HDR10"
            | "HDR10P"
            | "HDR10PLUS"
            | "HLG"
            | "DOVI"
            | "DOLBYVISION"
            | "ATMOS"
            | "TRUEHD"
            | "DTS"
            | "DTSHD"
            | "DTSHDMA"
            | "DTSHDHR"
            | "DTSX"
            | "DDP"
            | "DDPA"
            | "EAC3"
            | "AC3"
            | "AAC"
            | "FLAC"
            | "LPCM"
            | "10BIT"
            | "12BIT"
            | "8BIT"
            | "HI10P"
            | "HI10"
            | "HI12P"
            | "PROPER2"
            | "PROPER3"
            | "REPACK"
            | "REPACK2"
            | "REPACK3"
            | "RERIP"
            | "RERIP2"
            | "UNCENSORED"
            | "MULTI"
    )
}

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
            if is_tech_token(tok) {
                return Some(start);
            }
            // Match channel-suffixed audio tags like DDP5, DDP51, DD5, AAC2, AC3, FLAC2, OPUS2
            for prefix in ["DDPA", "DDP", "EAC3", "LPCM", "TRUEHD", "FLAC", "OPUS", "DD", "AAC", "AC3", "DTS", "MP3"] {
                if let Some(rest) = tok.strip_prefix(prefix) {
                    let rb = rest.as_bytes();
                    if (rb.len() == 1
                        && matches!(rb[0], b'1' | b'2' | b'5' | b'6' | b'7' | b'8'))
                        || matches!(rest, "10" | "20" | "21" | "50" | "51" | "60" | "61" | "70" | "71")
                    {
                        return Some(start);
                    }
                }
            }
            // Handle hyphen/dot/colon compound tech tokens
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
                        | "WEB.RIP"
                        | "BLU-RAY"
                        | "H.264"
                        | "H-264"
                        | "H.265"
                        | "H-265"
                        | "X.264"
                        | "X-264"
                        | "X.265"
                        | "X-265"
                        | "DTS-HD"
                        | "DTS:X"
                        | "DTS-X"
                        | "VC-1"
                        | "MPEG-2"
                        | "MPEG.2"
                        | "MPEG-4"
                        | "MPEG.4"
                        | "MPEG-1"
                        | "MPEG.1"
                        | "AC-3"
                        | "E-AC3"
                        | "BR-DISK"
                        | "RAW-HD"
                        | "BD-25"
                        | "BD-50"
                        | "BD-66"
                        | "BD-100"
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

#[inline]
fn in_range(tok: &TokenSpan<'_>, start: usize, end: usize) -> bool {
    tok.start >= start && tok.start < end
}

#[inline]
fn tokens_has_range(tokens: &[TokenSpan<'_>], start: usize, end: usize, needle: &str) -> bool {
    tokens
        .iter()
        .any(|t| in_range(t, start, end) && t.text == needle)
}

#[inline]
fn tokens_has_seq_range(tokens: &[TokenSpan<'_>], start: usize, end: usize, seq: &[&str]) -> bool {
    if seq.is_empty() || tokens.len() < seq.len() {
        return false;
    }
    tokens.windows(seq.len()).any(|w| {
        in_range(&w[0], start, end)
            && w.last().is_some_and(|l| l.start < end)
            && w.iter().zip(seq.iter()).all(|(a, b)| a.text == *b)
    })
}

#[inline]
fn tokens_has_chan_range(tokens: &[TokenSpan<'_>], start: usize, end: usize, prefix: &str) -> bool {
    tokens.iter().any(|t| {
        if !in_range(t, start, end) {
            return false;
        }
        if t.text == prefix {
            return true;
        }
        if let Some(rest) = t.text.strip_prefix(prefix) {
            let b = rest.as_bytes();
            return (b.len() == 1 && matches!(b[0], b'1' | b'2' | b'5' | b'6' | b'7' | b'8'))
                || matches!(rest, "10" | "20" | "21" | "50" | "51" | "60" | "61" | "70" | "71");
        }
        false
    })
}

#[inline]
fn has_bounded_in_slice(slice: &str, pat: &str) -> bool {
    if pat.is_empty() || slice.is_empty() {
        return false;
    }
    let bytes = slice.as_bytes();
    let step = pat.chars().next().map_or(1, char::len_utf8);
    let mut offset = 0usize;
    while let Some(rel) = slice[offset..].find(pat) {
        let s = offset + rel;
        let e = s + pat.len();
        let left_ok = s == 0 || !bytes[s - 1].is_ascii_alphanumeric();
        let right_ok = e == bytes.len() || !bytes[e].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        offset = s + step;
    }
    false
}

#[inline]
fn has_bounded_num_in_slice(slice: &str, pat: &str) -> bool {
    if pat.is_empty() || slice.is_empty() {
        return false;
    }
    let bytes = slice.as_bytes();
    let step = pat.chars().next().map_or(1, char::len_utf8);
    let mut offset = 0usize;
    while let Some(rel) = slice[offset..].find(pat) {
        let s = offset + rel;
        let e = s + pat.len();
        let left_ok = s == 0 || !bytes[s - 1].is_ascii_digit();
        let right_ok = e == bytes.len() || !bytes[e].is_ascii_digit();
        if left_ok && right_ok {
            return true;
        }
        offset = s + step;
    }
    false
}

pub(in crate::parser) fn extract_resolution(
    upper: &str,
    tokens: &[TokenSpan<'_>],
    meta_start: usize,
    meta_end: usize,
) -> Option<String> {
    let slice = upper.get(meta_start..meta_end).unwrap_or("");
    let mut has_4k = false;
    let mut has_8k = false;
    let mut has_2160p = false;
    let mut has_1080p = false;
    let mut has_1080i = false;
    let mut has_720p = false;
    let mut has_720i = false;
    let mut has_576p = false;
    let mut has_576i = false;
    let mut has_480p = false;
    let mut has_480i = false;

    for t in tokens {
        if t.start >= meta_end {
            break;
        }
        if t.start < meta_start {
            continue;
        }
        match t.text {
            "4320P" => return Some("4320p".to_string()),
            "2160P" | "3840X2160" => has_2160p = true,
            "1080P" | "1920X1080" => has_1080p = true,
            "1080I" => has_1080i = true,
            "720P" | "1280X720" => has_720p = true,
            "720I" => has_720i = true,
            "576P" => has_576p = true,
            "576I" => has_576i = true,
            "480P" | "848X480" => has_480p = true,
            "480I" => has_480i = true,
            "8K" => has_8k = true,
            "4K" | "UHD" => has_4k = true,
            _ => {}
        }
    }

    // Explicit numeric resolutions always take precedence over marketing `4K`/`UHD`/`8K` tags
    // (e.g. `Jaws.1975.4K.Remastered.1080p.BluRay` -> `1080p`, not `2160p`).
    if has_2160p {
        Some("2160p".to_string())
    } else if has_1080p {
        Some("1080p".to_string())
    } else if has_1080i {
        Some("1080i".to_string())
    } else if has_720p {
        Some("720p".to_string())
    } else if has_720i {
        Some("720i".to_string())
    } else if has_576p {
        Some("576p".to_string())
    } else if has_576i {
        Some("576i".to_string())
    } else if has_480p {
        Some("480p".to_string())
    } else if has_480i || has_bounded_in_slice(slice, "848X480") {
        if has_480i {
            Some("480i".to_string())
        } else {
            Some("480p".to_string())
        }
    } else if has_8k {
        Some("4320p".to_string())
    } else if has_4k {
        Some("2160p".to_string())
    } else {
        None
    }
}

pub(in crate::parser) fn extract_quality_modifier(
    _upper: &str,
    tokens: &[TokenSpan<'_>],
    meta_start: usize,
    meta_end: usize,
) -> Option<String> {
    if tokens_has_range(tokens, meta_start, meta_end, "REMUX") {
        Some("REMUX".to_string())
    } else if tokens_has_range(tokens, meta_start, meta_end, "BRDISK")
        || tokens_has_seq_range(tokens, meta_start, meta_end, &["BR", "DISK"])
        || tokens_has_range(tokens, meta_start, meta_end, "BDMV")
        || tokens_has_range(tokens, meta_start, meta_end, "BD25")
        || tokens_has_range(tokens, meta_start, meta_end, "BD50")
        || tokens_has_range(tokens, meta_start, meta_end, "BD66")
        || tokens_has_range(tokens, meta_start, meta_end, "BD100")
        || tokens_has_seq_range(tokens, meta_start, meta_end, &["BD", "25"])
        || tokens_has_seq_range(tokens, meta_start, meta_end, &["BD", "50"])
        || tokens_has_seq_range(tokens, meta_start, meta_end, &["BD", "66"])
        || tokens_has_seq_range(tokens, meta_start, meta_end, &["BD", "100"])
    {
        Some("BRDISK".to_string())
    } else if tokens_has_range(tokens, meta_start, meta_end, "RAWHD")
        || tokens_has_seq_range(tokens, meta_start, meta_end, &["RAW", "HD"])
    {
        Some("RAWHD".to_string())
    } else if tokens_has_range(tokens, meta_start, meta_end, "REGIONAL") {
        Some("REGIONAL".to_string())
    } else {
        None
    }
}

pub(in crate::parser) fn extract_quality_source(
    _upper: &str,
    tokens: &[TokenSpan<'_>],
    meta_start: usize,
    meta_end: usize,
) -> Option<String> {
    let mut has_cam_strong = false;
    let mut has_ts_strong = false;
    let mut has_bluray = false;
    let mut has_webrip = false;
    let mut has_webdl = false;
    let mut has_web_bare = false;
    let mut has_hdtv = false;
    let mut has_dvd = false;
    let mut has_cam_weak = false;
    let mut has_ts_weak = false;

    for t in tokens {
        if t.start >= meta_end {
            break;
        }
        if t.start < meta_start {
            continue;
        }
        match t.text {
            "HDCAM" | "CAMRIP" | "WORKPRINT" => has_cam_strong = true,
            "HDTS" | "TSRIP" | "TELESYNC" | "TELECINE" | "HDTC" | "DVDSCR" | "BDSCR"
            | "WEBSCR" | "SCREENER" => has_ts_strong = true,
            "BLURAY" | "BDRIP" | "BRRIP" | "REMUX" | "BDMV" | "BRDISK" | "BD25" | "BD50"
            | "BD66" | "BD100" | "BD" => has_bluray = true,
            "WEBRIP" | "WEBDLRIP" => has_webrip = true,
            "WEBDL" => has_webdl = true,
            "WEB" => has_web_bare = true,
            "HDTV" | "PDTV" | "TVRIP" => has_hdtv = true,
            "DVDRIP" | "DVD" | "SDTV" => has_dvd = true,
            "CAM" | "WP" => has_cam_weak = true,
            "TS" | "TC" | "SCR" => has_ts_weak = true,
            _ => {}
        }
    }

    if !has_bluray
        && (tokens_has_seq_range(tokens, meta_start, meta_end, &["BLU", "RAY"])
            || tokens_has_seq_range(tokens, meta_start, meta_end, &["BR", "DISK"])
            || tokens_has_seq_range(tokens, meta_start, meta_end, &["BD", "25"])
            || tokens_has_seq_range(tokens, meta_start, meta_end, &["BD", "50"])
            || tokens_has_seq_range(tokens, meta_start, meta_end, &["BD", "66"])
            || tokens_has_seq_range(tokens, meta_start, meta_end, &["BD", "100"]))
    {
        has_bluray = true;
    }
    if !has_webrip
        && (tokens_has_seq_range(tokens, meta_start, meta_end, &["WEB", "RIP"])
            || tokens_has_seq_range(tokens, meta_start, meta_end, &["WEB", "DLRIP"]))
    {
        has_webrip = true;
    }
    if !has_webdl && tokens_has_seq_range(tokens, meta_start, meta_end, &["WEB", "DL"]) {
        has_webdl = true;
    }

    if has_cam_strong {
        Some("CAM".to_string())
    } else if has_ts_strong {
        Some("Telesync".to_string())
    } else if has_bluray {
        Some("BluRay".to_string())
    } else if has_webrip && !has_webdl {
        Some("WEBRip".to_string())
    } else if has_webdl || (has_web_bare && !has_webrip) {
        Some("WEB-DL".to_string())
    } else if has_webrip {
        Some("WEBRip".to_string())
    } else if has_hdtv {
        Some("HDTV".to_string())
    } else if has_dvd {
        Some("DVD".to_string())
    } else if has_cam_weak {
        Some("CAM".to_string())
    } else if has_ts_weak {
        Some("Telesync".to_string())
    } else {
        None
    }
}

pub(in crate::parser) fn extract_video_codec(
    _upper: &str,
    tokens: &[TokenSpan<'_>],
    meta_start: usize,
    meta_end: usize,
) -> Option<String> {
    if tokens_has_range(tokens, meta_start, meta_end, "AV1") {
        Some("AV1".to_string())
    } else if tokens_has_range(tokens, meta_start, meta_end, "HEVC")
        || tokens_has_range(tokens, meta_start, meta_end, "X265")
        || tokens_has_range(tokens, meta_start, meta_end, "H265")
        || tokens_has_seq_range(tokens, meta_start, meta_end, &["H", "265"])
        || tokens_has_seq_range(tokens, meta_start, meta_end, &["X", "265"])
    {
        Some("HEVC".to_string())
    } else if tokens_has_range(tokens, meta_start, meta_end, "X264")
        || tokens_has_range(tokens, meta_start, meta_end, "H264")
        || tokens_has_seq_range(tokens, meta_start, meta_end, &["H", "264"])
        || tokens_has_seq_range(tokens, meta_start, meta_end, &["X", "264"])
        || tokens_has_range(tokens, meta_start, meta_end, "AVC")
    {
        Some("H.264".to_string())
    } else if tokens_has_range(tokens, meta_start, meta_end, "VP9") {
        Some("VP9".to_string())
    } else if tokens_has_range(tokens, meta_start, meta_end, "VC1")
        || tokens_has_seq_range(tokens, meta_start, meta_end, &["VC", "1"])
    {
        Some("VC-1".to_string())
    } else if tokens_has_range(tokens, meta_start, meta_end, "MPEG2")
        || tokens_has_range(tokens, meta_start, meta_end, "MPEG2VIDEO")
        || tokens_has_seq_range(tokens, meta_start, meta_end, &["MPEG", "2"])
    {
        Some("MPEG2".to_string())
    } else if tokens_has_range(tokens, meta_start, meta_end, "XVID")
        || tokens_has_range(tokens, meta_start, meta_end, "DIVX")
    {
        Some("XviD".to_string())
    } else if tokens_has_range(tokens, meta_start, meta_end, "MPEG4")
        || tokens_has_seq_range(tokens, meta_start, meta_end, &["MPEG", "4"])
    {
        Some("MPEG4".to_string())
    } else if tokens_has_range(tokens, meta_start, meta_end, "MPEG1")
        || tokens_has_range(tokens, meta_start, meta_end, "MPEG1VIDEO")
        || tokens_has_seq_range(tokens, meta_start, meta_end, &["MPEG", "1"])
    {
        Some("MPEG1".to_string())
    } else if tokens_has_range(tokens, meta_start, meta_end, "VP8") {
        Some("VP8".to_string())
    } else {
        None
    }
}

pub(in crate::parser) fn extract_hdr_format(
    upper: &str,
    tokens: &[TokenSpan<'_>],
    meta_start: usize,
    meta_end: usize,
) -> Option<String> {
    let slice = upper.get(meta_start..meta_end).unwrap_or("");
    let has_dv = tokens_has_range(tokens, meta_start, meta_end, "DOVI")
        || tokens_has_range(tokens, meta_start, meta_end, "DOLBYVISION")
        || tokens_has_seq_range(tokens, meta_start, meta_end, &["DOLBY", "VISION"])
        || tokens_has_range(tokens, meta_start, meta_end, "DV");
    let has_hdr10_plus = tokens_has_range(tokens, meta_start, meta_end, "HDR10PLUS")
        || tokens_has_range(tokens, meta_start, meta_end, "HDR10P")
        || tokens_has_seq_range(tokens, meta_start, meta_end, &["HDR10", "PLUS"])
        || has_hdr10_plus_sign(slice);
    let has_hdr10 = tokens_has_range(tokens, meta_start, meta_end, "HDR10")
        || tokens_has_range(tokens, meta_start, meta_end, "HDR");
    let has_hlg = tokens_has_range(tokens, meta_start, meta_end, "HLG");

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

fn has_hdr10_plus_sign(slice: &str) -> bool {
    let bytes = slice.as_bytes();
    let mut off = 0usize;
    while let Some(rel) = slice[off..].find("HDR10+") {
        let s = off + rel;
        let e = s + 6;
        let left_ok = s == 0 || !bytes[s - 1].is_ascii_alphanumeric();
        let right_ok = e == bytes.len() || !bytes[e].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        off = s + 1;
    }
    false
}

pub(in crate::parser) fn extract_audio_codec(
    upper: &str,
    tokens: &[TokenSpan<'_>],
    meta_start: usize,
    meta_end: usize,
) -> Option<String> {
    let slice = upper.get(meta_start..meta_end).unwrap_or("");
    let has_atmos = tokens_has_range(tokens, meta_start, meta_end, "ATMOS")
        || tokens_has_chan_range(tokens, meta_start, meta_end, "DDPA");

    if tokens_has_chan_range(tokens, meta_start, meta_end, "TRUEHD") && has_atmos {
        Some("TrueHD Atmos".to_string())
    } else if tokens_has_chan_range(tokens, meta_start, meta_end, "TRUEHD") {
        Some("TrueHD".to_string())
    } else if has_bounded_in_slice(slice, "DTS:X")
        || has_bounded_in_slice(slice, "DTS-X")
        || tokens_has_range(tokens, meta_start, meta_end, "DTSX")
        || tokens_has_seq_range(tokens, meta_start, meta_end, &["DTS", "X"])
    {
        Some("DTS:X".to_string())
    } else if tokens_has_seq_range(tokens, meta_start, meta_end, &["DTS", "HD"])
        || tokens_has_range(tokens, meta_start, meta_end, "DTSHD")
        || tokens_has_range(tokens, meta_start, meta_end, "DTSHDMA")
        || tokens_has_range(tokens, meta_start, meta_end, "DTSHDHR")
        || tokens_has_seq_range(tokens, meta_start, meta_end, &["DTS", "HDMA"])
        || tokens_has_seq_range(tokens, meta_start, meta_end, &["DTS", "HDHR"])
    {
        let has_ma = tokens_has_range(tokens, meta_start, meta_end, "DTSHDMA")
            || tokens_has_seq_range(tokens, meta_start, meta_end, &["DTS", "HDMA"])
            || tokens_has_seq_range(tokens, meta_start, meta_end, &["DTS", "HD", "MA"])
            || tokens_has_seq_range(tokens, meta_start, meta_end, &["DTSHD", "MA"]);
        let has_hr = !has_ma
            && (tokens_has_seq_range(tokens, meta_start, meta_end, &["DTS", "HD", "HR"])
                || tokens_has_seq_range(tokens, meta_start, meta_end, &["DTS", "HD", "HRA"])
                || tokens_has_seq_range(tokens, meta_start, meta_end, &["DTS", "HDHR"])
                || tokens_has_seq_range(tokens, meta_start, meta_end, &["DTSHD", "HR"])
                || tokens_has_seq_range(tokens, meta_start, meta_end, &["DTSHD", "HRA"])
                || tokens_has_range(tokens, meta_start, meta_end, "DTSHDHR"));
        if has_hr {
            Some("DTS-HD HR".to_string())
        } else {
            Some("DTS-HD MA".to_string())
        }
    } else if tokens_has_chan_range(tokens, meta_start, meta_end, "DDPA")
        || tokens_has_chan_range(tokens, meta_start, meta_end, "DDP")
        || has_dd_plus(slice)
        || tokens_has_chan_range(tokens, meta_start, meta_end, "EAC3")
        || tokens_has_seq_range(tokens, meta_start, meta_end, &["E", "AC", "3"])
        || tokens_has_seq_range(tokens, meta_start, meta_end, &["E", "AC3"])
    {
        if has_atmos {
            Some("DDP Atmos".to_string())
        } else {
            Some("DDP".to_string())
        }
    } else if tokens_has_chan_range(tokens, meta_start, meta_end, "AC3")
        || has_bounded_in_slice(slice, "AC-3")
        || tokens_has_chan_range(tokens, meta_start, meta_end, "DD")
    {
        Some("AC3".to_string())
    } else if tokens_has_chan_range(tokens, meta_start, meta_end, "FLAC") {
        Some("FLAC".to_string())
    } else if tokens_has_chan_range(tokens, meta_start, meta_end, "AAC") {
        Some("AAC".to_string())
    } else if tokens_has_chan_range(tokens, meta_start, meta_end, "DTS") {
        Some("DTS".to_string())
    } else if tokens_has_chan_range(tokens, meta_start, meta_end, "OPUS") {
        Some("Opus".to_string())
    } else if tokens_has_chan_range(tokens, meta_start, meta_end, "LPCM")
        || tokens_has_chan_range(tokens, meta_start, meta_end, "PCM")
    {
        Some("PCM".to_string())
    } else if tokens_has_chan_range(tokens, meta_start, meta_end, "MP3") {
        Some("MP3".to_string())
    } else if tokens_has_chan_range(tokens, meta_start, meta_end, "MP2") {
        Some("MP2".to_string())
    } else if tokens_has_chan_range(tokens, meta_start, meta_end, "VORBIS") {
        Some("Vorbis".to_string())
    } else {
        None
    }
}

/// Bounded match for `DD+` so words like `ADD+` never false-positive as Dolby Digital Plus.
fn has_dd_plus(slice: &str) -> bool {
    let bytes = slice.as_bytes();
    let mut off = 0usize;
    while let Some(rel) = slice[off..].find("DD+") {
        let s = off + rel;
        let e = s + 3;
        let left_ok = s == 0 || !bytes[s - 1].is_ascii_alphanumeric();
        let right_ok = e == bytes.len()
            || !bytes[e].is_ascii_alphabetic();
        if left_ok && right_ok {
            return true;
        }
        off = s + 1;
    }
    false
}

pub(in crate::parser) fn extract_audio_channels(
    upper: &str,
    tokens: &[TokenSpan<'_>],
    meta_start: usize,
    meta_end: usize,
) -> Option<String> {
    let meta_upper = upper.get(meta_start..meta_end).unwrap_or("");
    for pat in ["7.1.4", "7.1.2", "5.1.4", "5.1.2"] {
        if has_bounded_num_in_slice(meta_upper, pat) {
            return Some(pat.to_string());
        }
    }
    for pat in ["7.1", "7.0", "6.1", "6.0", "5.1", "5.0", "2.1", "2.0", "1.0"] {
        if has_bounded_num_in_slice(meta_upper, pat) {
            return Some(pat.to_string());
        }
    }
    // Dotless channel suffixes attached to audio codecs (`DDP51`, `EAC351`, `AAC20`, `8CH`, `6CH`, `2CH`)
    for tok in tokens {
        if tok.start >= meta_end {
            break;
        }
        if tok.start < meta_start {
            continue;
        }
        match tok.text {
            "8CH" => return Some("7.1".to_string()),
            "6CH" => return Some("5.1".to_string()),
            "2CH" => return Some("2.0".to_string()),
            _ => {}
        }
        for prefix in ["DDPA", "DDP", "EAC3", "AC3", "DD", "AAC", "DTS", "FLAC", "OPUS", "LPCM", "TRUEHD", "MP3"] {
            if let Some(rest) = tok.text.strip_prefix(prefix) {
                match rest {
                    "71" => return Some("7.1".to_string()),
                    "70" => return Some("7.0".to_string()),
                    "61" => return Some("6.1".to_string()),
                    "60" => return Some("6.0".to_string()),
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

pub(in crate::parser) fn extract_bit_depth_with_tokens(
    upper: &str,
    tokens: &[TokenSpan<'_>],
    meta_start: usize,
    meta_end: usize,
) -> Option<u8> {
    let slice = upper.get(meta_start..meta_end).unwrap_or("");
    if tokens_has_range(tokens, meta_start, meta_end, "12BIT")
        || tokens_has_range(tokens, meta_start, meta_end, "HI12P")
        || has_bounded_num_in_slice(slice, "12-BIT")
        || has_bounded_num_in_slice(slice, "12 BIT")
    {
        Some(12)
    } else if tokens_has_range(tokens, meta_start, meta_end, "10BIT")
        || has_bounded_num_in_slice(slice, "10-BIT")
        || has_bounded_num_in_slice(slice, "10 BIT")
        || tokens_has_range(tokens, meta_start, meta_end, "HI10P")
        || tokens_has_range(tokens, meta_start, meta_end, "HI10")
    {
        Some(10)
    } else if tokens_has_range(tokens, meta_start, meta_end, "8BIT")
        || has_bounded_num_in_slice(slice, "8-BIT")
        || has_bounded_num_in_slice(slice, "8 BIT")
    {
        Some(8)
    } else {
        None
    }
}
