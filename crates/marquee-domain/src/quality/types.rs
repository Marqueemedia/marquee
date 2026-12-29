//! Core quality-profile data models, canonical tier list, size-limit presets, and group-rank helpers.
//!
//! Owns `CANONICAL_QUALITIES`, `QualityProfile`, `QualityTierConfig`, `CustomFormat`,
//! `FormatCondition`, `GlobalSizeLimits`, `TierSizeLimit`, `SeaDexMatch`, `preset_size_limits`,
//! and effective rank/cutoff functions. Does *not* own scoring (`scorer.rs`) or DB entities (`marquee-db`).
//! Invariant: quality tiers are ordered highest-first (rank `0` is best), and disallowed group members never skew effective group rank.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{CustomFormatId, QualityProfileId};

use super::simple::SimpleProfileConfig;

/// Canonical quality tiers ordered from highest to lowest priority.
pub const CANONICAL_QUALITIES: &[&str] = &[
    "Remux-2160p",
    "Bluray-2160p",
    "WEBDL-2160p",
    "WEBRip-2160p",
    "HDTV-2160p",
    "Remux-1080p",
    "Bluray-1080p",
    "WEBDL-1080p",
    "WEBRip-1080p",
    "Bluray-720p",
    "WEBDL-720p",
    "WEBRip-720p",
    "HDTV-1080p",
    "HDTV-720p",
    "SD",
    "Telesync",
    "CAM",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct SeaDexMatch {
    pub is_best: bool,
    pub dual_audio: bool,
    pub release_group: Option<String>,
    /// `"infohash"` | `"group"`
    pub matched_by: String,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ToSchema)]
pub struct TierSizeLimit {
    pub name: String,
    pub min_mb_per_min: f64,
    pub max_mb_per_min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_mb_per_min: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ToSchema)]
pub struct GlobalSizeLimits {
    pub preset: String,
    pub tiers: Vec<TierSizeLimit>,
}

pub fn preset_size_limits(preset: &str) -> GlobalSizeLimits {
    let normalized = match preset.trim().to_ascii_lowercase().as_str() {
        "balanced" => "balanced",
        "compact" | "space_saver" => "compact",
        "relaxed" | "dictionarry" | "permissive" => "relaxed",
        _ => "trash",
    };

    let strategies = &super::simple::simple_catalog().size_strategies;
    let strategy = strategies
        .iter()
        .find(|s| s.key.eq_ignore_ascii_case(normalized))
        .or_else(|| strategies.iter().find(|s| s.key.eq_ignore_ascii_case("trash")))
        .or_else(|| strategies.first())
        .expect("embedded simple_catalog.json must define at least one size strategy");

    GlobalSizeLimits {
        preset: strategy.key.clone(),
        tiers: strategy.tiers.clone(),
    }
}

/// Returns preset MB/min file size limits calibrated for an explicit scope key
/// (`"movie"`, `"tv_weekly"`, `"tv_daily"`, or `"anime"`) straight from `simple_catalog.json`.
pub fn preset_size_limits_for_scope(preset: &str, scope: &str) -> GlobalSizeLimits {
    let normalized = match preset.trim().to_ascii_lowercase().as_str() {
        "balanced" => "balanced",
        "compact" | "space_saver" => "compact",
        "relaxed" | "dictionarry" | "permissive" => "relaxed",
        _ => "trash",
    };

    let strategies = &super::simple::simple_catalog().size_strategies;
    let strategy = strategies
        .iter()
        .find(|s| s.key.eq_ignore_ascii_case(normalized))
        .or_else(|| strategies.iter().find(|s| s.key.eq_ignore_ascii_case("trash")))
        .or_else(|| strategies.first())
        .expect("embedded simple_catalog.json must define at least one size strategy");

    GlobalSizeLimits {
        preset: strategy.key.clone(),
        tiers: strategy.tiers_by_scope.for_scope(scope).to_vec(),
    }
}

/// Returns preset MB/min file size limits calibrated for `media_type` (`"movie"`, `"series"`, or
/// `"anime"`). Reads calibrated curves directly from `simple_catalog.json` `tiers_by_scope`.
pub fn preset_size_limits_for_media_type(preset: &str, media_type: &str) -> GlobalSizeLimits {
    let scope = match media_type.trim().to_ascii_lowercase().as_str() {
        "anime" => "anime",
        "series" | "tv" => "tv_weekly",
        _ => "movie",
    };
    preset_size_limits_for_scope(preset, scope)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ToSchema)]
pub struct QualityTierConfig {
    pub name: String,
    pub allowed: bool,
    #[serde(default)]
    pub min_mb_per_min: Option<f64>,
    #[serde(default)]
    pub max_mb_per_min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_mb_per_min: Option<f64>,
    /// Optional Quality Group name (e.g. `"WEB 1080p"`). All tiers sharing the same non-empty
    /// group name share an equal quality rank so Custom Format / Simple scores break ties.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

/// Compute the effective quality rank (lower = higher priority) for the tier at `idx`.
/// Allowed tiers belonging to the same non-empty `group` share the rank of the highest-ranked
/// (lowest-index) **allowed** member of that group so disallowed tiers never skew group rank.
pub fn effective_tier_rank(qualities: &[QualityTierConfig], idx: usize) -> usize {
    let Some(tier) = qualities.get(idx) else {
        return idx;
    };
    if let Some(group_name) = tier
        .group
        .as_deref()
        .map(str::trim)
        .filter(|g| !g.is_empty())
    {
        let match_group = |q: &QualityTierConfig| {
            q.group
                .as_deref()
                .map(str::trim)
                .is_some_and(|g| g.eq_ignore_ascii_case(group_name))
        };
        if tier.allowed {
            qualities
                .iter()
                .position(|q| q.allowed && match_group(q))
                .unwrap_or(idx)
        } else {
            qualities
                .iter()
                .position(match_group)
                .unwrap_or(idx)
        }
    } else {
        idx
    }
}

/// Resolve the effective quality rank for either a canonical tier name (e.g. `"WEBDL-1080p"`)
/// or a quality group name (e.g. `"WEB 1080p"`).
pub fn effective_quality_rank(
    qualities: &[QualityTierConfig],
    quality_or_group: &str,
) -> Option<usize> {
    let target = quality_or_group.trim();
    if target.is_empty() {
        return None;
    }
    if let Some(idx) = qualities
        .iter()
        .position(|q| q.name.eq_ignore_ascii_case(target))
    {
        return Some(effective_tier_rank(qualities, idx));
    }
    // Prefer an allowed member of the group so disallowed tiers don't skew cutoff rank.
    let group_match = |q: &QualityTierConfig| {
        q.group
            .as_deref()
            .map(str::trim)
            .is_some_and(|g| g.eq_ignore_ascii_case(target))
    };
    qualities
        .iter()
        .position(|q| q.allowed && group_match(q))
        .or_else(|| qualities.iter().position(group_match))
        .map(|idx| effective_tier_rank(qualities, idx))
}

/// Returns `true` if `cutoff_quality` matches an allowed quality tier directly or a non-empty
/// quality group that contains at least one allowed tier.
pub fn is_cutoff_allowed(qualities: &[QualityTierConfig], cutoff_quality: &str) -> bool {
    let target = cutoff_quality.trim();
    if target.is_empty() {
        return false;
    }
    if let Some(tier) = qualities
        .iter()
        .find(|q| q.name.eq_ignore_ascii_case(target))
    {
        return tier.allowed;
    }
    qualities.iter().any(|q| {
        q.allowed
            && q.group
                .as_deref()
                .map(str::trim)
                .is_some_and(|g| g.eq_ignore_ascii_case(target))
    })
}

/// Return the highest-priority (lowest-index) allowed quality tier name, if any.
pub fn highest_allowed_quality_name(qualities: &[QualityTierConfig]) -> Option<&str> {
    qualities.iter().find(|q| q.allowed).map(|q| q.name.as_str())
}

/// Resolve the effective cutoff tier or group name, self-healing when `cutoff_quality` points to
/// a disallowed tier or group:
/// 1. If `cutoff_quality` is allowed, returns it directly.
/// 2. If `cutoff_quality` names a disallowed tier belonging to a group with an allowed sibling,
///    returns the highest-priority allowed sibling in that group.
/// 3. Otherwise falls back to [`highest_allowed_quality_name`].
pub fn effective_cutoff_quality_name<'a>(
    qualities: &'a [QualityTierConfig],
    cutoff_quality: &'a str,
) -> Option<&'a str> {
    let target = cutoff_quality.trim();
    if is_cutoff_allowed(qualities, target) {
        return Some(target);
    }
    if !target.is_empty()
        && let Some(disallowed_tier) = qualities
            .iter()
            .find(|q| q.name.eq_ignore_ascii_case(target))
        && let Some(group_name) = disallowed_tier
            .group
            .as_deref()
            .map(str::trim)
            .filter(|g| !g.is_empty())
        && let Some(sibling) = qualities.iter().find(|q| {
            q.allowed
                && q.group
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|g| g.eq_ignore_ascii_case(group_name))
        })
    {
        return Some(sibling.name.as_str());
    }
    highest_allowed_quality_name(qualities)
}

/// Resolve the effective cutoff rank (lower = higher priority), falling back to an allowed sibling
/// or the highest allowed quality tier whenever `cutoff_quality` points to a disallowed tier.
pub fn effective_cutoff_rank(
    qualities: &[QualityTierConfig],
    cutoff_quality: &str,
) -> Option<usize> {
    effective_cutoff_quality_name(qualities, cutoff_quality)
        .and_then(|name| effective_quality_rank(qualities, name))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct FormatCondition {
    pub name: String,
    /// `release_title` | `release_group` | `resolution` | `source` | `hdr` | `audio_codec` | `video_codec` | `edition` | `language` | `size` | `indexer_flag`
    pub condition_type: String,
    /// Regex or exact/substring token depending on condition_type (all evaluated case-insensitively).
    pub pattern: String,
    #[serde(default)]
    pub negate: bool,
    #[serde(default = "default_true")]
    pub required: bool,
}

fn default_true() -> bool {
    true
}

fn default_profile_language() -> String {
    "any".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct QualityProfile {
    pub id: QualityProfileId,
    pub name: String,
    pub media_type: String,
    #[serde(default = "default_profile_language")]
    pub language: String,
    pub upgrade_allowed: bool,
    pub cutoff_quality: String,
    pub min_format_score: i32,
    pub cutoff_format_score: i32,
    pub min_upgrade_increment: i32,
    pub qualities: Vec<QualityTierConfig>,
    /// Map of custom_format_id -> score (positive or negative)
    #[schema(value_type = BTreeMap<String, i32>)]
    pub format_scores: BTreeMap<CustomFormatId, i32>,
    pub source: String,
    pub external_id: Option<String>,
    #[serde(default)]
    pub simple_config: Option<SimpleProfileConfig>,
}

impl QualityProfile {
    pub fn with_simple_config(mut self, cfg: SimpleProfileConfig) -> Self {
        self.simple_config = Some(cfg);
        self
    }

    /// Effective Custom Format score cutoff used for `cutoff_met` and upgrade-sweep checks.
    ///
    /// Simple Lifecycle Mode profiles do not expose a user-configurable CF score cutoff and only
    /// award small preference bonuses (historically seeded with `10000` from TRaSH defaults), so
    /// once the target quality tier is met they should be considered cutoff-met (`0`), except for:
    /// - SeaDex-enabled Simple profiles (`prefer_seadex == true`) when live SeaDex matching is
    ///   active, which target SeaDex Best (`+3000`);
    /// - Anime `dual_audio` (without active SeaDex matching), which targets Dual Audio (`+2000`).
    ///
    /// In Custom Format Mode, if no positive Custom Format scores are configured on the profile,
    /// an unreachable positive `cutoff_format_score` is also clamped to `0`.
    pub fn effective_cutoff_format_score(&self) -> i32 {
        self.effective_cutoff_format_score_with_seadex(true)
    }

    /// Variant of [`Self::effective_cutoff_format_score`] that allows callers to indicate whether
    /// live SeaDex matching is active (`seadex_active`).
    ///
    /// When `seadex_active` is `false` (offline rollups or live acquisition paths where
    /// `seadex_match` is not populated), Simple Mode profiles do not require the unreachable
    /// `+3000` SeaDex Best score to satisfy `cutoff_met`, preventing permanent cutoff-unmet
    /// sweep loops on Anime profiles.
    pub fn effective_cutoff_format_score_with_seadex(&self, seadex_active: bool) -> i32 {
        self.effective_cutoff_format_score_with_seadex_bonus(seadex_active, None)
    }

    /// Effective minimum format-score increment for same-stage upgrades. Simple profiles using
    /// `"major_improvements"` enforce a floor of `100` so minor `+25..+35` streaming-master
    /// tie-breakers never cause upgrade churn.
    pub fn effective_min_upgrade_increment(&self) -> i32 {
        if let Some(simple_cfg) = self.simple_config.as_ref().filter(|c| c.enabled)
            && simple_cfg
                .preference_upgrade_mode
                .trim()
                .eq_ignore_ascii_case("major_improvements")
        {
            return self.min_upgrade_increment.max(100);
        }
        self.min_upgrade_increment.max(1)
    }

    /// Variant of [`Self::effective_cutoff_format_score_with_seadex`] honoring an operator-configured
    /// `seadex_best_bonus` (defaulting to `3000`).
    pub fn effective_cutoff_format_score_with_seadex_bonus(
        &self,
        seadex_active: bool,
        seadex_best_bonus: Option<i32>,
    ) -> i32 {
        let best_bonus = seadex_best_bonus.unwrap_or(3000);
        if let Some(simple_cfg) = self.simple_config.as_ref().filter(|c| c.enabled) {
            let preset = simple_cfg.anime_preset.as_deref().map(str::trim);
            let is_dual_audio = preset.is_some_and(|p| p.eq_ignore_ascii_case("dual_audio"));
            let mut base = 0i32;

            if simple_cfg
                .preference_upgrade_mode
                .trim()
                .eq_ignore_ascii_case("major_improvements")
            {
                let eff_cutoff = effective_cutoff_quality_name(&self.qualities, &self.cutoff_quality)
                    .unwrap_or(&self.cutoff_quality);
                let cutoff_low = eff_cutoff.to_ascii_lowercase();
                if !simple_cfg
                    .archetype
                    .trim()
                    .eq_ignore_ascii_case("tv_daily")
                    && (cutoff_low.contains("webdl")
                        || cutoff_low.contains("webrip")
                        || cutoff_low.contains("web "))
                {
                    base += 100;
                }
                if cutoff_low.contains("2160p")
                    && matches!(
                        simple_cfg.hdr_mode.trim().to_ascii_lowercase().as_str(),
                        "prefer_dv_hdr10_fallback" | "prefer_any_hdr"
                    )
                {
                    base += 180;
                }
                match simple_cfg.audio_mode.trim().to_ascii_lowercase().as_str() {
                    "streaming_surround" => base += 140,
                    "home_theater_lossless" => base += 150,
                    _ => {}
                }
                let ed = simple_cfg.edition_preference.trim();
                if !ed.is_empty() && !ed.eq_ignore_ascii_case("any") {
                    base += 150;
                }
                if !simple_cfg.prefer_groups.is_empty() {
                    base += 300;
                }
            }

            if is_dual_audio {
                base = base.max(2000);
                if seadex_active && simple_cfg.prefer_seadex {
                    return 2000 + best_bonus.max(0);
                }
                return base;
            }
            if seadex_active && simple_cfg.prefer_seadex {
                return best_bonus.max(base);
            }
            return base;
        }
        // In Advanced mode, only bypass the unreachable positive cutoff clamp when live SeaDex
        // matching is active on an anime profile (or an explicit SeaDex bonus was passed).
        let has_seadex_score = seadex_active
            && best_bonus > 0
            && (self.media_type.eq_ignore_ascii_case("anime") || seadex_best_bonus.is_some());
        if self.cutoff_format_score > 0
            && !has_seadex_score
            && !self.format_scores.values().any(|&score| score > 0)
        {
            return 0;
        }
        self.cutoff_format_score
    }

    /// Resolve per-profile MB/min size limits: if Simple Mode specifies an explicit
    /// `size_strategy` (`!= "inherit"`), applies its calibrated archetype curve; otherwise merges
    /// `global`.
    pub fn with_resolved_size_limits(&self, global: &GlobalSizeLimits) -> Self {
        if let Some(cfg) = self.simple_config.as_ref().filter(|c| c.enabled) {
            let strat = cfg.size_strategy.trim().to_ascii_lowercase();
            if !strat.is_empty() && strat != "inherit" {
                let scoped = preset_size_limits_for_scope(&strat, cfg.size_scope_key(&self.media_type));
                return self.with_global_size_limits(&scoped);
            }
        }
        self.with_global_size_limits(global)
    }

    /// Return a copy of this profile where any tier missing an explicit min/max/preferred MB/min
    /// inherits the global file size limit without producing inverted `min > max` ranges.
    pub fn with_global_size_limits(&self, global: &GlobalSizeLimits) -> Self {
        let mut cloned = self.clone();
        for tier in &mut cloned.qualities {
            if let Some(g) = global
                .tiers
                .iter()
                .find(|t| t.name.eq_ignore_ascii_case(&tier.name))
            {
                let explicit_min = tier.min_mb_per_min;
                let explicit_max = tier.max_mb_per_min;
                if tier.min_mb_per_min.is_none() {
                    let inherited_min = match explicit_max {
                        Some(max_v) if max_v.is_finite() && g.min_mb_per_min > max_v => max_v,
                        _ => g.min_mb_per_min,
                    };
                    tier.min_mb_per_min = Some(inherited_min);
                }
                if tier.max_mb_per_min.is_none() {
                    tier.max_mb_per_min = g.max_mb_per_min.filter(|&g_max| {
                        !explicit_min.is_some_and(|min_v| min_v.is_finite() && g_max < min_v)
                    });
                }
                if tier.preferred_mb_per_min.is_none() {
                    tier.preferred_mb_per_min = g.preferred_mb_per_min.map(|mut p| {
                        if let Some(min_v) = tier.min_mb_per_min.filter(|v| v.is_finite()) {
                            p = p.max(min_v);
                        }
                        if let Some(max_v) =
                            tier.max_mb_per_min.filter(|v| v.is_finite() && *v > 0.0)
                        {
                            p = p.min(max_v);
                        }
                        p
                    });
                }
            }
        }
        cloned
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CustomFormat {
    pub id: CustomFormatId,
    pub name: String,
    pub description: Option<String>,
    pub category: String,
    pub include_when_renaming: bool,
    pub conditions: Vec<FormatCondition>,
    pub source: String,
    pub external_id: Option<String>,
}

pub fn default_all_tiers(allowed: bool) -> Vec<QualityTierConfig> {
    CANONICAL_QUALITIES
        .iter()
        .map(|name| QualityTierConfig {
            name: (*name).to_string(),
            allowed,
            min_mb_per_min: None,
            max_mb_per_min: None,
            preferred_mb_per_min: None,
            group: None,
        })
        .collect()
}
