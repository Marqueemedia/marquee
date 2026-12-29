//! Pure formatting and normalization helpers for Arr v3 media DTO serialization.
//!
//! Owns ID/string/date/audio/language/status formatting and `media_info_json` extraction helpers
//! shared across `media/*` submodules. Does *not* perform database or service calls.
//! Invariant: deterministic, side-effect-free conversions matching Radarr/Sonarr v3 wire types.

use std::collections::{HashMap, HashSet};
use std::path::Path as FsPath;

use chrono::{NaiveDate, Utc};
use serde_json::{Value, json};

use marquee_core::{LibraryView, MediaItemDetail, VersionTargetDetail};
use marquee_domain::parser::{ParsedRelease, parse_release_name};
use marquee_domain::quality::normalize_language_code_or_name;
use marquee_domain::{ExternalIdProvider, MinimumAvailability};

use crate::quality::quality_object_json;

pub(crate) fn ext_id_int(item: &MediaItemDetail, provider: ExternalIdProvider) -> Option<i32> {
    item.external_ids
        .iter()
        .find(|e| e.provider == provider)
        .and_then(|e| e.external_id.parse::<i32>().ok())
}

pub(crate) fn ext_id_str(item: &MediaItemDetail, provider: ExternalIdProvider) -> Option<String> {
    item.external_ids
        .iter()
        .find(|e| e.provider == provider)
        .map(|e| e.external_id.clone())
}

pub(crate) fn root_folder_path_map(libs: &[LibraryView]) -> HashMap<i64, String> {
    let mut map = HashMap::new();
    for l in libs {
        for rf in &l.root_folders {
            map.insert(rf.id.as_i64(), rf.path.clone());
        }
    }
    map
}

pub(crate) fn join_abs_path(root: &str, rel: &str) -> String {
    if rel.is_empty() {
        return root.to_string();
    }
    if FsPath::new(rel).is_absolute() {
        return rel.to_string();
    }
    format!(
        "{}/{}",
        root.trim_end_matches('/'),
        rel.trim_start_matches('/')
    )
}

pub(crate) fn arr_quality_payload(tier: Option<&str>) -> Value {
    let name = tier.unwrap_or("Unknown");
    json!({
        "quality": quality_object_json(name),
        "revision": {
            "version": 1,
            "real": 0,
            "isRepack": false,
        }
    })
}

pub(crate) fn make_clean_title(title: &str) -> String {
    title
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Converts a date-only string (`YYYY-MM-DD`) or ISO-8601 datetime into an ISO-8601 UTC timestamp
/// expected by Radarr/Sonarr v3 clients (e.g. `2024-03-01T00:00:00Z`).
pub(crate) fn format_arr_utc_datetime(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains('T') {
        return Some(trimmed.to_string());
    }
    if let Some(date_part) = trimmed.get(..10)
        && NaiveDate::parse_from_str(date_part, "%Y-%m-%d").is_ok()
    {
        return Some(format!("{date_part}T00:00:00Z"));
    }
    None
}

/// Parses Marquee's string audio channel layout (e.g. `"5.1"`, `"7.1"`, `"2.0"`, `"6"`, `""`) into
/// the numeric `double` (`audioChannels`) required by Radarr/Sonarr v3 `MediaInfoResource`.
pub(crate) fn parse_audio_channels_f64(raw: Option<&str>) -> f64 {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return 0.0;
    };
    if let Ok(v) = s.parse::<f64>()
        && v.is_finite()
        && v >= 0.0
    {
        return match s {
            "6" => 5.1,
            "8" => 7.1,
            _ => v,
        };
    }
    let lowered = s.to_ascii_lowercase();
    if lowered.contains("7.1") {
        7.1
    } else if lowered.contains("5.1") {
        5.1
    } else if lowered.contains("2.0") || lowered.contains("stereo") {
        2.0
    } else if lowered.contains("mono") || lowered.contains("1.0") {
        1.0
    } else {
        0.0
    }
}

pub(crate) fn lookup_arr_language(token: &str) -> Option<(i32, &'static str)> {
    let trimmed = token.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("multi") {
        return None;
    }
    let normalized = normalize_language_code_or_name(trimmed).unwrap_or(trimmed);
    let canonical = match normalized {
        "Portuguese (Brazil)" => "Portuguese",
        "Spanish (Latino)" => "Spanish",
        "Mandarin" | "Cantonese" => "Chinese",
        other if other.eq_ignore_ascii_case("multi") => return None,
        other => other,
    };
    crate::system::LANGUAGES
        .iter()
        .find(|(_, lname)| lname.eq_ignore_ascii_case(canonical))
        .copied()
}

pub(crate) fn arr_original_language(raw: Option<&str>) -> Value {
    if let Some((id, name)) = raw.and_then(lookup_arr_language) {
        return json!({ "id": id, "name": name });
    }
    json!({ "id": 1, "name": "English" })
}

pub(crate) fn make_title_slug(title: &str) -> String {
    let mut slug = String::with_capacity(title.len());
    let mut prev_dash = false;
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }
    slug.trim_end_matches('-').to_string()
}

pub(crate) fn normalize_radarr_status(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "released" => "released",
        "in cinemas" | "in_cinemas" | "incinemas" | "in production" => "inCinemas",
        "announced" | "planned" | "rumored" | "post production" | "upcoming" => "announced",
        "deleted" | "canceled" | "cancelled" => "deleted",
        _ => "tba",
    }
}

pub(crate) fn normalize_sonarr_status(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "ended" | "canceled" | "cancelled" => "ended",
        "upcoming" | "planned" | "announced" | "rumored" | "tba" => "upcoming",
        "deleted" => "deleted",
        _ => "continuing",
    }
}

pub(super) fn parse_iso_date(raw: Option<&str>) -> Option<NaiveDate> {
    let s = raw?.trim();
    let date_part = s.get(..10)?;
    NaiveDate::parse_from_str(date_part, "%Y-%m-%d").ok()
}

pub(super) fn compute_movie_is_available(
    target: &VersionTargetDetail,
    item: &MediaItemDetail,
    normalized_status: &str,
) -> bool {
    if target.summary.file_count > 0 {
        return true;
    }
    let today = Utc::now().date_naive();
    let in_cinemas = parse_iso_date(
        item.movie_details
            .as_ref()
            .and_then(|d| d.in_cinemas_date.as_deref()),
    );
    let digital = parse_iso_date(
        item.movie_details
            .as_ref()
            .and_then(|d| d.digital_release_date.as_deref()),
    );
    let physical = parse_iso_date(
        item.movie_details
            .as_ref()
            .and_then(|d| d.physical_release_date.as_deref()),
    );
    let earliest_release = match (digital, physical) {
        (Some(d), Some(p)) => Some(d.min(p)),
        (Some(d), None) => Some(d),
        (None, Some(p)) => Some(p),
        (None, None) => None,
    };

    match target.summary.minimum_availability {
        MinimumAvailability::Announced => true,
        MinimumAvailability::InCinemas => {
            if let Some(dt) = in_cinemas.or(earliest_release) {
                dt <= today
            } else {
                matches!(normalized_status, "inCinemas" | "released")
            }
        }
        MinimumAvailability::Released => {
            if let Some(dt) = earliest_release {
                dt <= today
            } else {
                normalized_status == "released"
            }
        }
    }
}

fn split_language_tokens(raw: Option<&str>) -> Vec<String> {
    let Some(s) = raw else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for part in s.split([',', '/', ';', '|']) {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let key = trimmed.to_ascii_lowercase();
        if seen.insert(key) {
            out.push(trimmed.to_string());
        }
    }
    out
}

pub(crate) fn arr_languages_from_audio(raw: Option<&str>) -> Vec<Value> {
    let mut seen_ids = HashSet::new();
    let mut out = Vec::new();
    for token in split_language_tokens(raw) {
        if let Some((id, name)) = lookup_arr_language(&token)
            && seen_ids.insert(id)
        {
            out.push(json!({ "id": id, "name": name }));
        }
    }
    if out.is_empty() {
        out.push(json!({ "id": 1, "name": "English" }));
    }
    out
}

pub(crate) fn arr_languages_from_parsed(parsed: &ParsedRelease) -> Vec<Value> {
    let mut seen_ids = HashSet::new();
    let mut out = Vec::new();
    for lang in &parsed.languages {
        if let Some((id, name)) = lookup_arr_language(lang)
            && seen_ids.insert(id)
        {
            out.push(json!({ "id": id, "name": name }));
        }
    }
    if parsed.dual_audio && seen_ids.insert(1) {
        out.push(json!({ "id": 1, "name": "English" }));
    }
    if out.is_empty() {
        out.push(json!({ "id": 1, "name": "English" }));
    }
    out
}

pub(crate) fn arr_languages_from_release_title(title: &str) -> Vec<Value> {
    arr_languages_from_parsed(&parse_release_name(title))
}

pub(crate) fn format_media_info_languages(raw: Option<&str>) -> String {
    split_language_tokens(raw).join("/")
}

/// Extracted technical fields from `media_files.media_info_json` when `ffprobe` data is stored.
#[derive(Debug, Default)]
pub(super) struct ExtractedMediaInfo {
    pub audio_bitrate: i64,
    pub audio_stream_count: i64,
    pub video_bit_depth: i64,
    pub video_bitrate: i64,
    pub video_fps: f64,
    pub run_time: String,
    pub scan_type: String,
}

pub(super) fn extract_media_info_json(raw: Option<&str>) -> ExtractedMediaInfo {
    let mut info = ExtractedMediaInfo {
        audio_stream_count: 1,
        video_bit_depth: 8,
        scan_type: "Progressive".to_string(),
        ..Default::default()
    };
    let Some(val) = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
    else {
        return info;
    };
    if let Some(v) = val.get("audioBitrate").or_else(|| val.get("audio_bitrate")).and_then(Value::as_i64).filter(|&v| v >= 0) {
        info.audio_bitrate = v;
    }
    if let Some(v) = val.get("audioStreamCount").or_else(|| val.get("audio_stream_count")).and_then(Value::as_i64).filter(|&v| v >= 0) {
        info.audio_stream_count = v;
    }
    if let Some(v) = val.get("videoBitDepth").or_else(|| val.get("video_bit_depth")).or_else(|| val.get("bit_depth")).and_then(Value::as_i64).filter(|&v| v > 0) {
        info.video_bit_depth = v;
    }
    if let Some(v) = val.get("videoBitrate").or_else(|| val.get("video_bitrate")).and_then(Value::as_i64).filter(|&v| v >= 0) {
        info.video_bitrate = v;
    }
    if let Some(v) = val.get("videoFps").or_else(|| val.get("video_fps")).or_else(|| val.get("fps")).and_then(Value::as_f64).filter(|v| v.is_finite() && *v >= 0.0) {
        info.video_fps = v;
    }
    if let Some(s) = val.get("runTime").or_else(|| val.get("run_time")).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        info.run_time = s.to_string();
    }
    if let Some(s) = val.get("scanType").or_else(|| val.get("scan_type")).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        info.scan_type = s.to_string();
    }
    info
}
