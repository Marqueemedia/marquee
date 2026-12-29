//! Pure rollup scoring, metadata-overlay, air-date, and cutoff evaluation helpers.
//!
//! Owns `episode_has_aired`, `resolution_rank`, `hdr_rank`, `evaluate_file_simple`,
//! `compute_file_cf_score`, `file_meets_cutoff`, and `compute_series_target_cutoff_met`.
//! Does *not* perform DB queries (`rollups::mod`, `rollups::profile_loader`).
//! Invariant: overlays persisted `media_files` probed columns onto `ParsedRelease`, evaluates
//! Advanced cutoffs with `seadex_active = false`, and enforces profile language gating.

use chrono::Utc;

use marquee_domain::parser::{ParsedRelease, parse_release_name};
use marquee_domain::quality::{
    CompiledRuleset, QualityProfile, ScoreContext, SimpleProfileConfig, effective_cutoff_rank,
    effective_quality_rank, evaluate_simple_rules_with_context, release_matches_profile_language,
    resolve_quality_name, score_parsed_release_with_context,
};

use crate::entities::media_files;

pub(super) fn episode_has_aired(
    air_date: Option<&str>,
    air_timestamp: Option<chrono::DateTime<chrono::FixedOffset>>,
    now: chrono::DateTime<Utc>,
) -> bool {
    if let Some(ts) = air_timestamp {
        return ts.with_timezone(&Utc) <= now;
    }
    if let Some(date_str) = air_date.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(d) = chrono::NaiveDate::parse_from_str(date_str, "%Y-%m-%d") {
            return d <= now.date_naive();
        }
        if let Ok(ts) = chrono::DateTime::parse_from_rfc3339(date_str) {
            return ts.with_timezone(&Utc) <= now;
        }
    }
    false
}

pub(super) fn resolution_rank(raw: &str) -> u8 {
    match raw.trim().to_ascii_lowercase().as_str() {
        "4320p" | "8k" => 12,
        "2160p" | "4k" | "uhd" => 10,
        "1080p" => 8,
        "1080i" => 7,
        "720p" => 6,
        "720i" => 5,
        "576p" => 4,
        "576i" => 3,
        "480p" => 2,
        "480i" | "sd" => 1,
        _ => 0,
    }
}

pub(super) fn hdr_rank(raw: &str) -> u8 {
    let lower = raw.trim().to_ascii_lowercase();
    let has_dv = lower.contains("dolby vision")
        || lower.contains("dovi")
        || lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|tok| tok == "dv");
    let has_hdr10_plus = lower.contains("hdr10+") || lower.contains("hdr10plus");
    let has_hdr10 = lower.contains("hdr10");
    let has_hlg = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| tok == "hlg");

    if has_dv && has_hdr10_plus {
        7
    } else if has_dv && has_hdr10 {
        6
    } else if has_dv {
        5
    } else if has_hdr10_plus {
        4
    } else if has_hdr10 {
        3
    } else if has_hlg {
        2
    } else if lower.contains("hdr") {
        1
    } else {
        0
    }
}

pub fn file_source_name(file: &media_files::Model) -> &str {
    file.original_filename
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&file.relative_path)
}

/// Parses persisted `media_files.audio_languages` (JSON array or comma-separated CSV) and returns
/// only non-empty, trimmed explicit language entries. Empty JSON arrays (`"[]"`), blank tokens,
/// and malformed JSON return an empty vec so parser fallback defaults never leak as explicit.
pub fn extract_explicit_audio_languages(raw: Option<&str>) -> Vec<String> {
    let Some(langs_raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    if langs_raw.starts_with('[') {
        serde_json::from_str::<Vec<String>>(langs_raw)
            .unwrap_or_default()
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    } else {
        langs_raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    }
}

/// Parses `file_source_name(file)` and overlays persisted probed/edited `media_files` columns
/// so offline rollup scoring respects `ffprobe` streams and manual file edits.
pub fn parse_file_with_metadata(file: &media_files::Model) -> ParsedRelease {
    let mut parsed = parse_release_name(file_source_name(file));
    if let Some(v) = file.resolution.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        parsed.resolution = Some(v.to_string());
    }
    if let Some(v) = file.video_codec.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        parsed.video_codec = Some(v.to_string());
    }
    if let Some(v) = file.hdr_format.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        parsed.hdr_format = Some(v.to_string());
    }
    if let Some(v) = file.audio_codec.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        parsed.audio_codec = Some(v.to_string());
    }
    if let Some(v) = file
        .audio_channels
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parsed.audio_channels = Some(v.to_string());
    }
    if let Some(v) = file
        .release_group
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parsed.release_group = Some(v.to_string());
    }
    if let Some(v) = file
        .quality_source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parsed.quality_source = Some(v.to_string());
    }
    if let Some(v) = file.edition.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        parsed.edition = Some(v.to_string());
    }
    let parsed_langs = extract_explicit_audio_languages(file.audio_languages.as_deref());
    if !parsed_langs.is_empty() {
        parsed.languages = marquee_domain::quality::merge_probed_audio_languages(
            &parsed.languages,
            &parsed_langs,
        );
    }
    parsed
}

pub(super) fn evaluate_file_simple(
    file: &media_files::Model,
    original_language: Option<&str>,
    simple_cfg: &SimpleProfileConfig,
    community_bad_groups: &[String],
    is_anime_content: bool,
) -> (i32, bool) {
    let source_name = file_source_name(file);
    let parsed = parse_file_with_metadata(file);
    let languages_explicit = !extract_explicit_audio_languages(file.audio_languages.as_deref()).is_empty();
    let anime = is_anime_content
        || matches!(
            simple_cfg.archetype.trim().to_ascii_lowercase().as_str(),
            "anime_series" | "anime_movie"
        )
        || simple_cfg
            .anime_preset
            .as_deref()
            .is_some_and(|p| !p.trim().is_empty());
    let (score, _matched, rejections) = evaluate_simple_rules_with_context(
        source_name,
        &parsed,
        simple_cfg,
        community_bad_groups,
        original_language,
        None,
        3000,
        1500,
        anime,
        languages_explicit,
    );
    (score, rejections.is_empty())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn compute_file_cf_score(
    file: &media_files::Model,
    covered_ep_count: usize,
    runtime_mins: Option<i32>,
    original_language: Option<&str>,
    profile: &QualityProfile,
    ruleset: &CompiledRuleset,
    community_bad_groups: &[String],
    is_anime_content: bool,
) -> i32 {
    let source_name = file_source_name(file);
    let parsed = parse_file_with_metadata(file);
    let languages_explicit = !extract_explicit_audio_languages(file.audio_languages.as_deref()).is_empty();
    let stored_flags: Vec<String> = file
        .indexer_flags_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
        .unwrap_or_default();
    let raw_size = u64::try_from(file.size_bytes).ok().filter(|&s| s > 0);
    let size_bytes = if covered_ep_count > 1 {
        raw_size.map(|b| (b / (covered_ep_count as u64)).max(1))
    } else {
        raw_size
    };
    let ctx = ScoreContext {
        size_bytes,
        runtime_mins,
        original_language,
        indexer_flags: &stored_flags,
        community_bad_groups,
        skip_unscored_cfs: true,
        is_anime_content,
        languages_explicit,
        ..Default::default()
    };
    score_parsed_release_with_context(source_name, &parsed, profile, ruleset, &ctx)
        .custom_format_score
}

#[allow(clippy::too_many_arguments)]
pub(super) fn file_meets_cutoff(
    file: &media_files::Model,
    covered_ep_count: usize,
    runtime_mins: Option<i32>,
    original_language: Option<&str>,
    profile: Option<&QualityProfile>,
    ruleset: Option<&CompiledRuleset>,
    community_bad_groups: &[String],
    seadex_min_bonus_delta: i32,
    is_anime_content: bool,
) -> bool {
    let Some(profile) = profile else {
        return true;
    };

    let parsed = parse_file_with_metadata(file);
    let tier = file
        .quality_tier
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| resolve_quality_name(&parsed));

    let is_allowed = profile
        .qualities
        .iter()
        .find(|q| q.name.eq_ignore_ascii_case(&tier))
        .is_some_and(|q| q.allowed);
    if !is_allowed {
        return false;
    }

    let Some(file_rank) = effective_quality_rank(&profile.qualities, &tier) else {
        return false;
    };

    if !profile.upgrade_allowed {
        return true;
    }

    let Some(cutoff_rank) = effective_cutoff_rank(&profile.qualities, &profile.cutoff_quality)
    else {
        return false;
    };

    // Lower rank index = higher quality. Any file below cutoff quality does not meet cutoff.
    if file_rank > cutoff_rank {
        return false;
    }

    if let Some(simple_cfg) = profile.simple_config.as_ref().filter(|c| c.enabled) {
        let (computed_score, accepted) = evaluate_file_simple(
            file,
            original_language,
            simple_cfg,
            community_bad_groups,
            is_anime_content,
        );
        if !accepted {
            return false;
        }
        let file_score = if simple_cfg.allows_seadex_for_content(is_anime_content)
            && seadex_min_bonus_delta > 0
            && let Some(prev) = file.custom_format_score
            && prev >= computed_score.saturating_add(seadex_min_bonus_delta)
        {
            prev
        } else {
            computed_score
        };
        return file_score >= profile.effective_cutoff_format_score_with_seadex(false);
    }

    // Advanced mode: enforce profile language gating consistently with live scoring.
    if !release_matches_profile_language(&parsed, &profile.language, original_language) {
        return false;
    }

    let file_score = match file.custom_format_score {
        Some(score) => score,
        None => ruleset
            .map(|rs| {
                compute_file_cf_score(
                    file,
                    covered_ep_count,
                    runtime_mins,
                    original_language,
                    profile,
                    rs,
                    community_bad_groups,
                    is_anime_content,
                )
            })
            .unwrap_or(0),
    };

    // Use `seadex_active = false` for offline rollup evaluation so Advanced profiles without
    // positive CF scores clamp unreachable TRaSH default cutoffs (e.g. `10000`) to `0`.
    file_score >= profile.min_format_score
        && file_score >= profile.effective_cutoff_format_score_with_seadex(false)
}

pub(super) fn compute_series_target_cutoff_met(
    aired_mon_cnt: i32,
    mon_cnt: i32,
    mon_avail_cnt: i32,
    regular_avail_cnt: i32,
    all_monitored_met: bool,
    all_regular_available_met: bool,
) -> bool {
    if aired_mon_cnt > 0 {
        all_monitored_met
    } else if mon_cnt > 0 {
        (mon_avail_cnt > 0 || regular_avail_cnt > 0) && all_monitored_met
    } else {
        regular_avail_cnt > 0 && all_regular_available_met
    }
}
