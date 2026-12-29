//! Simple Lifecycle Mode rule evaluator coordinator.
//!
//! Owns `evaluate_simple_rules`, `evaluate_simple_rules_with_bonuses`,
//! `evaluate_simple_rules_with_context`, and `post_title_metadata_region`. Delegates video/audio,
//! language/group/streaming-master, and anime/SeaDex scoring to submodules. Does *not* own catalog
//! loading (`catalog.rs`) or custom-format compilation (`compiled.rs`).

mod anime;
mod language_groups;
mod video_audio;

use crate::parser::ParsedRelease;
use crate::quality::SeaDexMatch;
use crate::quality::scorer::MatchedFormat;

use super::SimpleProfileConfig;

pub use self::language_groups::is_compact_safe_group_exempt;

fn is_metadata_boundary_token(tok_upper: &str, token_index: usize) -> bool {
    if matches!(
        tok_upper,
        "2160P"
            | "1080P"
            | "1080I"
            | "720P"
            | "576P"
            | "480P"
            | "4K"
            | "UHD"
            | "BLURAY"
            | "BDRIP"
            | "BRRIP"
            | "WEBDL"
            | "WEBRIP"
            | "HDTV"
            | "DVDRIP"
            | "DVD"
            | "REMUX"
            | "HDCAM"
            | "CAM"
            | "HDTS"
            | "TELESYNC"
            | "DVDSCR"
            | "SCREENER"
            | "WORKPRINT"
            | "X264"
            | "X265"
            | "H264"
            | "H265"
            | "HEVC"
            | "AVC"
            | "AV1"
            | "XVID"
            | "DIVX"
            | "AMZN"
            | "NF"
            | "ATVP"
            | "DSNP"
            | "HMAX"
    ) {
        return true;
    }

    if token_index > 0
        && tok_upper.len() == 4
        && tok_upper.bytes().all(|b| b.is_ascii_digit())
        && let Ok(yr) = tok_upper.parse::<u16>()
        && (1900..=2099).contains(&yr)
    {
        return true;
    }

    let bytes = tok_upper.as_bytes();
    if bytes.len() >= 3
        && bytes[0] == b'S'
        && bytes[1].is_ascii_digit()
        && bytes[2..]
            .iter()
            .all(|b| b.is_ascii_digit() || *b == b'E')
    {
        return true;
    }
    if token_index > 0
        && let Some((left, right)) = tok_upper.split_once('X')
        && !left.is_empty()
        && left.len() <= 2
        && right.len() >= 2
        && right.len() <= 3
        && left.bytes().all(|b| b.is_ascii_digit())
        && right.bytes().all(|b| b.is_ascii_digit())
    {
        return true;
    }

    false
}

/// Return the slice of `raw_title` starting at the first release metadata marker so ambiguous
/// tokens like `3D`, `HC`, `ISO`, `HOU`, `SAMPLE`, or `RAW` in titles do not false-positive.
pub(crate) fn post_title_metadata_region(raw_title: &str) -> &str {
    let bytes = raw_title.as_bytes();
    let mut i = 0usize;
    let mut token_index = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && !bytes[i].is_ascii_alphanumeric() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
            i += 1;
        }
        let tok_upper = raw_title[start..i].to_ascii_uppercase();
        if is_metadata_boundary_token(&tok_upper, token_index) {
            return &raw_title[start..];
        }
        token_index += 1;
    }
    ""
}

/// Evaluate plain-English Simple Lifecycle Mode rules against a parsed release.
pub fn evaluate_simple_rules(
    raw_title: &str,
    parsed: &ParsedRelease,
    cfg: &SimpleProfileConfig,
    community_bad_groups: &[String],
    original_language: Option<&str>,
    seadex_match: Option<&SeaDexMatch>,
) -> (i32, Vec<MatchedFormat>, Vec<String>) {
    evaluate_simple_rules_with_bonuses(
        raw_title,
        parsed,
        cfg,
        community_bad_groups,
        original_language,
        seadex_match,
        3000,
        1500,
    )
}

/// Evaluate Simple Lifecycle Mode rules with explicit SeaDex Best / Alt score bonuses.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_simple_rules_with_bonuses(
    raw_title: &str,
    parsed: &ParsedRelease,
    cfg: &SimpleProfileConfig,
    community_bad_groups: &[String],
    original_language: Option<&str>,
    seadex_match: Option<&SeaDexMatch>,
    seadex_best_bonus: i32,
    seadex_preferred_bonus: i32,
) -> (i32, Vec<MatchedFormat>, Vec<String>) {
    let is_anime_content = matches!(
        cfg.archetype.trim().to_ascii_lowercase().as_str(),
        "anime_series" | "anime_movie"
    ) || cfg
        .anime_preset
        .as_deref()
        .is_some_and(|p| !p.trim().is_empty())
        || seadex_match.is_some();
    evaluate_simple_rules_with_context(
        raw_title,
        parsed,
        cfg,
        community_bad_groups,
        original_language,
        seadex_match,
        seadex_best_bonus,
        seadex_preferred_bonus,
        is_anime_content,
        false,
    )
}

/// Full Simple Lifecycle Mode evaluator supporting mapped Anime Movies (`is_anime_content = true`)
/// inside standard Movie profiles and probed audio languages (`languages_explicit = true`).
#[allow(clippy::too_many_arguments)]
pub fn evaluate_simple_rules_with_context(
    raw_title: &str,
    parsed: &ParsedRelease,
    cfg: &SimpleProfileConfig,
    community_bad_groups: &[String],
    original_language: Option<&str>,
    seadex_match: Option<&SeaDexMatch>,
    seadex_best_bonus: i32,
    seadex_preferred_bonus: i32,
    is_anime_content: bool,
    languages_explicit: bool,
) -> (i32, Vec<MatchedFormat>, Vec<String>) {
    let mut score = 0i32;
    let mut matched = Vec::new();
    let mut rejections = Vec::new();
    let upper = raw_title.to_ascii_uppercase();

    video_audio::evaluate_video_hdr_audio_junk(
        raw_title,
        &upper,
        parsed,
        cfg,
        is_anime_content,
        &mut score,
        &mut matched,
        &mut rejections,
    );
    language_groups::evaluate_language_groups_and_sources(
        &upper,
        parsed,
        cfg,
        community_bad_groups,
        original_language,
        languages_explicit,
        &mut score,
        &mut matched,
        &mut rejections,
    );
    anime::evaluate_anime_and_seadex(
        raw_title,
        parsed,
        cfg,
        seadex_match,
        seadex_best_bonus,
        seadex_preferred_bonus,
        is_anime_content,
        languages_explicit,
        &mut score,
        &mut matched,
        &mut rejections,
    );

    (score, matched, rejections)
}
