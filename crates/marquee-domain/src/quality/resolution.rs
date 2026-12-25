//! Canonical quality-tier resolution from parsed releases and external Arr/TRaSH quality names.
//!
//! Owns `resolve_quality_name` and `normalize_external_quality`, mapping parsed resolution,
//! source, and modifier fields onto `CANONICAL_QUALITIES` names. Does *not* own tier ordering
//! or group ranks (`types.rs`) or Arr numeric ID mapping (`marquee-arr-v3::quality`).
//! Invariant: always resolves to a canonical tier name (never empty) with deterministic fallbacks.

use crate::parser::ParsedRelease;

/// Map a parsed release into its canonical quality tier name (e.g. `Remux-2160p`, `WEBDL-1080p`, `SD`).
pub fn resolve_quality_name(parsed: &ParsedRelease) -> String {
    let raw_res = parsed
        .resolution
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let res = match raw_res.as_str() {
        "4320p" | "8k" => "2160p",
        "2160p" | "4k" | "uhd" => "2160p",
        "1080p" | "1080i" => "1080p",
        "720p" | "720i" => "720p",
        "576p" | "576i" | "480p" | "480i" | "sd" => "480p",
        other => other,
    };
    let src = parsed
        .quality_source
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let is_remux = parsed
        .quality_modifier
        .as_deref()
        .is_some_and(|m| m.eq_ignore_ascii_case("REMUX"))
        || src == "remux";

    if src == "cam" {
        return "CAM".to_string();
    }
    if src == "telesync" {
        return "Telesync".to_string();
    }
    if src == "dvd" || res == "480p" {
        return "SD".to_string();
    }
    if is_remux {
        return match res {
            "2160p" => "Remux-2160p".to_string(),
            "720p" => "Bluray-720p".to_string(),
            _ => "Remux-1080p".to_string(),
        };
    }

    match (res, src.as_str()) {
        ("2160p", "bluray") => "Bluray-2160p".to_string(),
        ("2160p", "web-dl" | "webdl") => "WEBDL-2160p".to_string(),
        ("2160p", "webrip") => "WEBRip-2160p".to_string(),
        ("2160p", "hdtv") => "HDTV-2160p".to_string(),
        ("2160p", _) => "WEBDL-2160p".to_string(),

        ("1080p", "bluray") => "Bluray-1080p".to_string(),
        ("1080p", "web-dl" | "webdl") => "WEBDL-1080p".to_string(),
        ("1080p", "webrip") => "WEBRip-1080p".to_string(),
        ("1080p", "hdtv") => "HDTV-1080p".to_string(),
        ("1080p", _) => "WEBDL-1080p".to_string(),

        ("720p", "bluray") => "Bluray-720p".to_string(),
        ("720p", "web-dl" | "webdl") => "WEBDL-720p".to_string(),
        ("720p", "webrip") => "WEBRip-720p".to_string(),
        ("720p", "hdtv") => "HDTV-720p".to_string(),
        ("720p", _) => "WEBDL-720p".to_string(),

        (_, "bluray") => "Bluray-1080p".to_string(),
        (_, "web-dl" | "webdl") => "WEBDL-1080p".to_string(),
        (_, "webrip") => "WEBRip-1080p".to_string(),
        (_, "hdtv") => "HDTV-720p".to_string(),
        _ => "SD".to_string(),
    }
}

/// Normalize external quality names (from TRaSH / Profilarr / Radarr / Sonarr) to Marquee canonical names.
pub fn normalize_external_quality(raw: &str) -> Option<String> {
    let clean = raw
        .trim()
        .to_ascii_lowercase()
        .replace([' ', '_'], "-");

    let mapped = match clean.as_str() {
        "remux-2160p" | "bluray-2160p-remux" => "Remux-2160p",
        "bluray-2160p" | "uhd-bluray-2160p" => "Bluray-2160p",
        "webdl-2160p" | "web-dl-2160p" | "web-2160p" => "WEBDL-2160p",
        "webrip-2160p" => "WEBRip-2160p",
        "hdtv-2160p" => "HDTV-2160p",
        "remux-1080p" | "bluray-1080p-remux" => "Remux-1080p",
        "bluray-1080p" => "Bluray-1080p",
        "webdl-1080p" | "web-dl-1080p" | "web-1080p" => "WEBDL-1080p",
        "webrip-1080p" => "WEBRip-1080p",
        "bluray-720p" | "remux-720p" | "bluray-720p-remux" => "Bluray-720p",
        "webdl-720p" | "web-dl-720p" | "web-720p" => "WEBDL-720p",
        "webrip-720p" => "WEBRip-720p",
        "hdtv-1080p" | "hdtv-1080i" | "raw-hd" | "rawhd" => "HDTV-1080p",
        "br-disk" | "brdisk" => "Bluray-1080p",
        "hdtv-720p" => "HDTV-720p",
        "sd" | "dvd" | "dvd-r" | "dvdr" | "dvd-screener" | "regional" | "sdtv" | "webdl-480p"
        | "webrip-480p" | "bluray-480p" | "576p" => "SD",
        "telesync" | "ts" | "hdts" | "tsrip" | "telecine" | "tc" | "hdtc" | "dvdscr" | "bdscr"
        | "webscr" | "screener" | "scr" => "Telesync",
        "cam" | "hdcam" | "camrip" | "workprint" | "wp" => "CAM",
        _ => return None,
    };
    Some(mapped.to_string())
}
