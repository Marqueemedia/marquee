//! Primary release scoring engine evaluating quality tiers, MB/min limits, and custom/simple rules.
//!
//! Owns `ScoreContext`, `MatchedFormat`, `ReleaseEvaluation`, `score_release`,
//! `score_release_with_bad_groups`, `score_release_with_context`, and zero-clone owned scoring.
//! Does *not* own condition internals (`conditions.rs`), upgrade decisions (`upgrade.rs`), or
//! Simple Mode rules (`simple/`). Invariant: lower `quality_rank` means higher priority.

#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::parser::{ParsedRelease, parse_release_name};

use super::compiled::CompiledRuleset;
use super::{QualityProfile, SeaDexMatch, effective_tier_rank, resolve_quality_name};

pub use super::conditions::{
    matches_custom_format, matches_custom_format_with_context, merge_probed_audio_languages,
    normalize_language_code_or_name, release_matches_profile_language,
};
pub use super::upgrade::{
    ProfileMatchFile, UpgradeDecision, is_upgrade, select_best_matching_simple_profile,
};

/// Optional contextual metadata passed into release scoring so `SizeSpecification`,
/// `IndexerFlagSpecification`, and `LanguageSpecification` (`Original`) evaluate accurately.
#[derive(Debug, Clone, Default)]
pub struct ScoreContext<'a> {
    pub size_bytes: Option<u64>,
    pub runtime_mins: Option<i32>,
    pub indexer_flags: &'a [String],
    pub original_language: Option<&'a str>,
    pub release_year: Option<i32>,
    pub community_bad_groups: &'a [String],
    pub seadex_match: Option<&'a SeaDexMatch>,
    pub seadex_best_bonus: Option<i32>,
    pub seadex_preferred_bonus: Option<i32>,
    /// When `true`, skips evaluating Custom Formats whose profile score is `0` and
    /// `include_when_renaming == false` (hot-path optimization for bulk search/RSS/rollup passes).
    pub skip_unscored_cfs: bool,
    /// Optional explicit quality tier name (e.g. persisted `media_files.quality_tier`) used in
    /// place of `resolve_quality_name(&parsed)` so allow-list, rank, and MB/min size checks all
    /// evaluate against the overridden tier consistently.
    pub quality_tier_override: Option<&'a str>,
    /// True for anime series, anime movies, or Movie items mapped to AniList/SeaDex.
    pub is_anime_content: bool,
    /// True for `SeriesType::Daily` shows (enables missing-runtime floor fallback and skips max
    /// ceiling rejections when `runtime_mins` is unavailable on air night).
    pub is_daily_series: bool,
    /// True when `parsed.languages` came from probed `media_files.audio_languages` metadata rather
    /// than parser fallback defaults, preventing foreign-title untagged heuristics from overriding
    /// known single-language dubs.
    pub languages_explicit: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct MatchedFormat {
    pub id: String,
    pub name: String,
    pub score: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct ReleaseEvaluation {
    pub raw_title: String,
    pub parsed: ParsedRelease,
    pub quality: String,
    /// Lower index in profile.qualities = higher rank (0 is highest).
    pub quality_rank: Option<usize>,
    pub quality_allowed: bool,
    pub matched_formats: Vec<MatchedFormat>,
    pub custom_format_score: i32,
    pub accepted: bool,
    pub rejection_reasons: Vec<String>,
    /// Absolute distance (in tenths of MB/min) from the tier's `preferred_mb_per_min` target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_size_delta_tenths: Option<u32>,
}

/// Evaluate a release name (plus optional size & runtime) against a QualityProfile and CompiledRuleset.
pub fn score_release(
    raw_title: &str,
    size_bytes: Option<u64>,
    runtime_mins: Option<i32>,
    profile: &QualityProfile,
    ruleset: &CompiledRuleset,
) -> ReleaseEvaluation {
    score_release_with_bad_groups(raw_title, size_bytes, runtime_mins, profile, ruleset, &[])
}

/// Evaluate a release name with an explicit list of community bad release groups (for Simple Lifecycle Mode).
pub fn score_release_with_bad_groups(
    raw_title: &str,
    size_bytes: Option<u64>,
    runtime_mins: Option<i32>,
    profile: &QualityProfile,
    ruleset: &CompiledRuleset,
    community_bad_groups: &[String],
) -> ReleaseEvaluation {
    let ctx = ScoreContext {
        size_bytes,
        runtime_mins,
        indexer_flags: &[],
        original_language: None,
        release_year: None,
        community_bad_groups,
        seadex_match: None,
        seadex_best_bonus: None,
        seadex_preferred_bonus: None,
        skip_unscored_cfs: false,
        quality_tier_override: None,
        is_anime_content: false,
        is_daily_series: false,
        languages_explicit: false,
    };
    score_release_with_context(raw_title, profile, ruleset, &ctx)
}

/// Evaluate a release name against a QualityProfile and CompiledRuleset using full `ScoreContext`.
pub fn score_release_with_context(
    raw_title: &str,
    profile: &QualityProfile,
    ruleset: &CompiledRuleset,
    ctx: &ScoreContext<'_>,
) -> ReleaseEvaluation {
    let parsed = parse_release_name(raw_title);
    score_parsed_release_owned(raw_title, parsed, profile, ruleset, ctx)
}

/// Evaluate a pre-parsed release (allowing probed `ffprobe` metadata overrides) against a
/// QualityProfile and CompiledRuleset using full `ScoreContext`.
pub fn score_parsed_release_with_context(
    raw_title: &str,
    parsed: &ParsedRelease,
    profile: &QualityProfile,
    ruleset: &CompiledRuleset,
    ctx: &ScoreContext<'_>,
) -> ReleaseEvaluation {
    score_parsed_release_owned(raw_title, parsed.clone(), profile, ruleset, ctx)
}

fn score_parsed_release_owned(
    raw_title: &str,
    parsed: ParsedRelease,
    profile: &QualityProfile,
    ruleset: &CompiledRuleset,
    ctx: &ScoreContext<'_>,
) -> ReleaseEvaluation {
    let quality = ctx
        .quality_tier_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| resolve_quality_name(&parsed));

    let mut rejection_reasons = Vec::new();

    // 1. Check quality tier allow-list and effective (group-aware) rank
    let tier_pos = profile
        .qualities
        .iter()
        .position(|t| t.name.eq_ignore_ascii_case(&quality));

    let (quality_allowed, quality_rank, preferred_size_delta_tenths) = match tier_pos {
        Some(idx) => {
            let tier = &profile.qualities[idx];
            if !tier.allowed {
                rejection_reasons.push(format!(
                    "Quality '{quality}' is not allowed in profile '{}'",
                    profile.name
                ));
            }
            let mut pref_delta = None;
            let is_daily_ctx = ctx.is_daily_series
                || profile.simple_config.as_ref().is_some_and(|c| {
                    c.enabled && c.archetype.trim().eq_ignore_ascii_case("tv_daily")
                });
            let unknown_runtime = ctx.runtime_mins.is_none_or(|m| m <= 0);
            let eff_runtime = if !unknown_runtime {
                ctx.runtime_mins
            } else if is_daily_ctx {
                Some(45)
            } else {
                None
            };
            if let (Some(bytes), Some(mins)) = (ctx.size_bytes, eff_runtime)
                && mins > 0
            {
                let mb_per_min = (bytes as f64 / (1024.0 * 1024.0)) / (mins as f64);
                if let Some(min_mb) = tier.min_mb_per_min
                    && min_mb.is_finite()
                    && mb_per_min < min_mb
                {
                    rejection_reasons.push(format!(
                        "Size {mb_per_min:.1} MB/min is below minimum {min_mb:.1} MB/min for {quality}"
                    ));
                }
                let skip_max = is_daily_ctx && unknown_runtime;
                if !skip_max
                    && let Some(max_mb) = tier.max_mb_per_min
                    && max_mb.is_finite()
                    && max_mb > 0.0
                    && mb_per_min > max_mb
                {
                    rejection_reasons.push(format!(
                        "Size {mb_per_min:.1} MB/min exceeds maximum {max_mb:.1} MB/min for {quality}"
                    ));
                }
                if let Some(pref_mb) = tier.preferred_mb_per_min
                    && pref_mb.is_finite()
                    && pref_mb >= 0.0
                {
                    pref_delta = Some(
                        ((mb_per_min - pref_mb).abs() * 10.0)
                            .round()
                            .clamp(0.0, u32::MAX as f64) as u32,
                    );
                }
            }
            (
                tier.allowed,
                Some(effective_tier_rank(&profile.qualities, idx)),
                pref_delta,
            )
        }
        None => {
            rejection_reasons.push(format!(
                "Quality '{quality}' is not defined in profile '{}'",
                profile.name
            ));
            (false, None, None)
        }
    };

    // 2. Evaluate either Simple Lifecycle Mode rules OR compiled Custom Formats
    let mut matched_formats = Vec::new();
    let mut custom_format_score = 0;

    let seadex_best_bonus = ctx.seadex_best_bonus.unwrap_or(3000);
    let seadex_preferred_bonus = ctx.seadex_preferred_bonus.unwrap_or(1500);

    if let Some(simple_cfg) = profile.simple_config.as_ref().filter(|c| c.enabled) {
        let is_anime_content = ctx.is_anime_content
            || profile.media_type.eq_ignore_ascii_case("anime")
            || matches!(
                simple_cfg.archetype.trim().to_ascii_lowercase().as_str(),
                "anime_series" | "anime_movie"
            )
            || simple_cfg
                .anime_preset
                .as_deref()
                .is_some_and(|p| !p.trim().is_empty())
            || ctx.seadex_match.is_some();
        let (s_score, s_matched, s_rejections) =
            super::simple::evaluate_simple_rules_with_context(
                raw_title,
                &parsed,
                simple_cfg,
                ctx.community_bad_groups,
                ctx.original_language,
                ctx.seadex_match,
                seadex_best_bonus,
                seadex_preferred_bonus,
                is_anime_content,
                ctx.languages_explicit,
            );
        custom_format_score = s_score;
        matched_formats = s_matched;
        rejection_reasons.extend(s_rejections);
    } else {
        for compiled_cf in &ruleset.custom_formats {
            let cf = &compiled_cf.format;
            let score = profile.format_scores.get(&cf.id).copied().unwrap_or(0);
            if ctx.skip_unscored_cfs && score == 0 && !cf.include_when_renaming {
                continue;
            }
            if matches_custom_format_with_context(raw_title, &parsed, compiled_cf, ctx) {
                custom_format_score = custom_format_score.saturating_add(score);
                matched_formats.push(MatchedFormat {
                    id: cf.id.to_string(),
                    name: cf.name.clone(),
                    score,
                });
            }
        }
        if let Some(sd) = ctx.seadex_match {
            let bonus = if sd.is_best {
                seadex_best_bonus
            } else {
                seadex_preferred_bonus
            };
            if bonus != 0 {
                custom_format_score = custom_format_score.saturating_add(bonus);
                matched_formats.push(MatchedFormat {
                    id: if sd.is_best {
                        "seadex:best".to_string()
                    } else {
                        "seadex:alt".to_string()
                    },
                    name: if sd.is_best {
                        "SeaDex Best".to_string()
                    } else {
                        "SeaDex Alt".to_string()
                    },
                    score: bonus,
                });
            }
        }

        if custom_format_score < profile.min_format_score {
            rejection_reasons.push(format!(
                "Custom format score ({custom_format_score}) is below minimum ({})",
                profile.min_format_score
            ));
        }

        let prof_lang = profile.language.trim();
        if !prof_lang.is_empty()
            && !prof_lang.eq_ignore_ascii_case("any")
            && !release_matches_profile_language(&parsed, prof_lang, ctx.original_language)
        {
            rejection_reasons.push(format!(
                "Release language does not match profile language '{prof_lang}'"
            ));
        }
    }

    let accepted = rejection_reasons.is_empty();

    ReleaseEvaluation {
        raw_title: raw_title.to_string(),
        parsed,
        quality,
        quality_rank,
        quality_allowed,
        matched_formats,
        custom_format_score,
        accepted,
        rejection_reasons,
        preferred_size_delta_tenths,
    }
}
