//! UI-facing custom-format categorization, score-to-stance mapping, and quality display labels.
//!
//! Owns `categorize_custom_format`, `score_to_stance`, and `quality_display_label` for presenting
//! quality tiers and TRaSH/custom formats in plain English. Does *not* own custom-format condition
//! matching (`conditions.rs`) or narrative summaries (`summary.rs`).
//! Invariant: uses ASCII word-boundary token matching (`text_has_token`) to avoid substring misclassification.

use super::types::FormatCondition;

fn text_has_token(text: &str, token: &str) -> bool {
    let tb = token.as_bytes();
    let hb = text.as_bytes();
    if tb.is_empty() || hb.len() < tb.len() {
        return false;
    }
    let step = token.chars().next().map_or(1, char::len_utf8);
    let mut start = 0usize;
    while let Some(rel) = text[start..].find(token) {
        let idx = start + rel;
        let end = idx + tb.len();
        let left_ok = idx == 0 || !hb[idx - 1].is_ascii_alphanumeric();
        let right_ok = end == hb.len() || !hb[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        start = idx + step;
    }
    false
}

/// Map a custom format into a plain-English UI category.
pub fn categorize_custom_format(
    name: &str,
    description: Option<&str>,
    conditions: &[FormatCondition],
) -> &'static str {
    let text = format!(
        "{} {}",
        name.to_ascii_lowercase(),
        description.unwrap_or("").to_ascii_lowercase()
    );

    if text_has_token(&text, "lq")
        || text_has_token(&text, "cam")
        || text.contains("telesync")
        || text.contains("br-disk")
        || text_has_token(&text, "3d")
        || text.contains("bad dual")
        || text.contains("notorious")
        || text_has_token(&text, "extras")
        || text.contains("upscaled")
        || text.contains("hardsub")
        || text.contains("obfuscated")
    {
        return "junk";
    }

    if text.contains("tier")
        || text.contains("repack")
        || text.contains("proper")
        || text_has_token(&text, "scene")
        || text_has_token(&text, "p2p")
        || conditions
            .iter()
            .any(|c| c.condition_type.eq_ignore_ascii_case("release_group"))
    {
        return "release_groups";
    }

    if text.contains("atmos")
        || text.contains("truehd")
        || text_has_token(&text, "dts")
        || text.contains("dts-hd")
        || text.contains("dd+")
        || text_has_token(&text, "ddp")
        || text_has_token(&text, "flac")
        || text_has_token(&text, "aac")
        || text_has_token(&text, "pcm")
        || text.contains("surround")
        || text.contains("audio")
        || conditions.iter().any(|c| {
            c.condition_type.eq_ignore_ascii_case("audio_codec")
                || c.condition_type.eq_ignore_ascii_case("audio_channels")
        })
    {
        return "audio";
    }

    if text_has_token(&text, "dv")
        || text.contains("dolby vision")
        || text_has_token(&text, "hdr")
        || text.contains("hdr10")
        || text.contains("x265")
        || text.contains("hevc")
        || text.contains("x264")
        || text_has_token(&text, "av1")
        || text.contains("10bit")
        || text.contains("mpeg2")
        || text.contains("vc-1")
        || conditions.iter().any(|c| {
            c.condition_type.eq_ignore_ascii_case("hdr")
                || c.condition_type.eq_ignore_ascii_case("video_codec")
        })
    {
        return "video_hdr";
    }

    if text.contains("imax")
        || text.contains("remaster")
        || text.contains("director")
        || text.contains("extended")
        || text.contains("uncut")
        || text.contains("criterion")
        || text.contains("hybrid")
        || text.contains("open matte")
        || conditions
            .iter()
            .any(|c| c.condition_type.eq_ignore_ascii_case("edition"))
    {
        return "editions";
    }

    if text_has_token(&text, "amzn")
        || text.contains("amazon")
        || text_has_token(&text, "atvp")
        || text.contains("apple")
        || text_has_token(&text, "nf")
        || text.contains("netflix")
        || text_has_token(&text, "dsnp")
        || text.contains("disney")
        || text_has_token(&text, "hmax")
        || text_has_token(&text, "max")
        || text_has_token(&text, "hulu")
        || text_has_token(&text, "ma")
        || text.contains("movies anywhere")
        || text_has_token(&text, "pcok")
        || text.contains("peacock")
    {
        return "streaming";
    }

    "other"
}

pub fn score_to_stance(score: i32) -> &'static str {
    if score <= -5000 {
        "never"
    } else if score < 0 {
        "avoid"
    } else if score == 0 {
        "ignore"
    } else if score < 1200 {
        "prefer"
    } else {
        "top"
    }
}

pub fn quality_display_label(canonical: &str) -> String {
    match canonical {
        "Remux-2160p" => "4K Remux".to_string(),
        "Bluray-2160p" => "4K Blu-ray".to_string(),
        "WEBDL-2160p" => "4K WEB-DL".to_string(),
        "WEBRip-2160p" => "4K WEBRip".to_string(),
        "HDTV-2160p" => "4K HDTV".to_string(),
        "Remux-1080p" => "1080p Remux".to_string(),
        "Bluray-1080p" => "1080p Blu-ray".to_string(),
        "WEBDL-1080p" => "1080p WEB-DL".to_string(),
        "WEBRip-1080p" => "1080p WEBRip".to_string(),
        "Bluray-720p" => "720p Blu-ray".to_string(),
        "WEBDL-720p" => "720p WEB-DL".to_string(),
        "WEBRip-720p" => "720p WEBRip".to_string(),
        "HDTV-1080p" => "1080p HDTV".to_string(),
        "HDTV-720p" => "720p HDTV".to_string(),
        "SD" => "SD / DVD".to_string(),
        "Telesync" => "Telesync / Screener".to_string(),
        "CAM" => "CAM / Workprint".to_string(),
        other => other.to_string(),
    }
}
