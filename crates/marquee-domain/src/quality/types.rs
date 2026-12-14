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
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ToSchema)]
pub struct GlobalSizeLimits {
    pub preset: String,
    pub tiers: Vec<TierSizeLimit>,
}

pub fn preset_size_limits(preset: &str) -> GlobalSizeLimits {
    let normalized = match preset.to_ascii_lowercase().as_str() {
        "balanced" => "balanced",
        "compact" | "space_saver" => "compact",
        "relaxed" | "dictionarry" | "permissive" => "relaxed",
        _ => "trash",
    };

    let spec: &[(&str, f64, Option<f64>)] = match normalized {
        "relaxed" => &[
            ("Remux-2160p", 60.0, None),
            ("Bluray-2160p", 10.0, None),
            ("WEBDL-2160p", 8.0, None),
            ("WEBRip-2160p", 8.0, None),
            ("Remux-1080p", 40.0, None),
            ("Bluray-1080p", 5.0, None),
            ("WEBDL-1080p", 4.0, None),
            ("WEBRip-1080p", 4.0, None),
            ("Bluray-720p", 3.0, None),
            ("WEBDL-720p", 2.0, None),
            ("WEBRip-720p", 2.0, None),
            ("HDTV-1080p", 3.0, None),
            ("HDTV-720p", 2.0, None),
            ("SD", 1.0, None),
            ("Telesync", 0.5, None),
            ("CAM", 0.5, None),
        ],
        "balanced" => &[
            ("Remux-2160p", 180.0, Some(520.0)),
            ("Bluray-2160p", 80.0, Some(260.0)),
            ("WEBDL-2160p", 30.0, Some(180.0)),
            ("WEBRip-2160p", 25.0, Some(160.0)),
            ("Remux-1080p", 90.0, Some(260.0)),
            ("Bluray-1080p", 35.0, Some(150.0)),
            ("WEBDL-1080p", 12.0, Some(95.0)),
            ("WEBRip-1080p", 12.0, Some(85.0)),
            ("Bluray-720p", 18.0, Some(80.0)),
            ("WEBDL-720p", 10.0, Some(60.0)),
            ("WEBRip-720p", 10.0, Some(55.0)),
            ("HDTV-1080p", 10.0, Some(80.0)),
            ("HDTV-720p", 8.0, Some(50.0)),
            ("SD", 2.0, Some(30.0)),
            ("Telesync", 0.5, Some(30.0)),
            ("CAM", 0.5, Some(25.0)),
        ],
        "compact" => &[
            ("Remux-2160p", 150.0, Some(400.0)),
            ("Bluray-2160p", 40.0, Some(160.0)),
            ("WEBDL-2160p", 20.0, Some(110.0)),
            ("WEBRip-2160p", 18.0, Some(100.0)),
            ("Remux-1080p", 70.0, Some(180.0)),
            ("Bluray-1080p", 15.0, Some(85.0)),
            ("WEBDL-1080p", 8.0, Some(55.0)),
            ("WEBRip-1080p", 8.0, Some(45.0)),
            ("Bluray-720p", 10.0, Some(45.0)),
            ("WEBDL-720p", 6.0, Some(35.0)),
            ("WEBRip-720p", 6.0, Some(30.0)),
            ("HDTV-1080p", 8.0, Some(50.0)),
            ("HDTV-720p", 5.0, Some(30.0)),
            ("SD", 1.5, Some(20.0)),
            ("Telesync", 0.5, Some(25.0)),
            ("CAM", 0.5, Some(20.0)),
        ],
        // Exact TRaSH Guides recommended quality definitions (MB/min)
        _ => &[
            ("Remux-2160p", 187.4, None),
            ("Bluray-2160p", 102.0, None),
            ("WEBDL-2160p", 34.5, None),
            ("WEBRip-2160p", 34.5, None),
            ("Remux-1080p", 102.0, None),
            ("Bluray-1080p", 50.8, Some(255.0)),
            ("WEBDL-1080p", 12.5, Some(137.3)),
            ("WEBRip-1080p", 12.5, Some(137.3)),
            ("Bluray-720p", 25.7, Some(137.3)),
            ("WEBDL-720p", 12.5, Some(137.3)),
            ("WEBRip-720p", 12.5, Some(137.3)),
            ("HDTV-1080p", 15.0, Some(137.3)),
            ("HDTV-720p", 10.0, Some(68.0)),
            ("SD", 2.0, Some(40.0)),
            ("Telesync", 0.5, Some(30.0)),
            ("CAM", 0.5, Some(25.0)),
        ],
    };

    GlobalSizeLimits {
        preset: normalized.to_string(),
        tiers: spec
            .iter()
            .map(|(name, min, max)| TierSizeLimit {
                name: (*name).to_string(),
                min_mb_per_min: *min,
                max_mb_per_min: *max,
            })
            .collect(),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ToSchema)]
pub struct QualityTierConfig {
    pub name: String,
    pub allowed: bool,
    #[serde(default)]
    pub min_mb_per_min: Option<f64>,
    #[serde(default)]
    pub max_mb_per_min: Option<f64>,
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

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct QualityProfile {
    pub id: QualityProfileId,
    pub name: String,
    pub media_type: String,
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
        if let Some(simple_cfg) = self.simple_config.as_ref().filter(|c| c.enabled) {
            let preset = simple_cfg.anime_preset.as_deref().map(str::trim);
            if seadex_active && simple_cfg.prefer_seadex {
                return 3000;
            }
            if preset.is_some_and(|p| p.eq_ignore_ascii_case("dual_audio")) {
                return 2000;
            }
            return 0;
        }
        if self.cutoff_format_score > 0
            && !self.format_scores.values().any(|&score| score > 0)
        {
            return 0;
        }
        self.cutoff_format_score
    }

    /// Return a copy of this profile where any tier missing an explicit min/max MB/min
    /// inherits the global file size limit for that tier.
    pub fn with_global_size_limits(&self, global: &GlobalSizeLimits) -> Self {
        let mut cloned = self.clone();
        for tier in &mut cloned.qualities {
            if let Some(g) = global
                .tiers
                .iter()
                .find(|t| t.name.eq_ignore_ascii_case(&tier.name))
            {
                if tier.min_mb_per_min.is_none() {
                    tier.min_mb_per_min = Some(g.min_mb_per_min);
                }
                if tier.max_mb_per_min.is_none() {
                    tier.max_mb_per_min = g.max_mb_per_min;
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
            group: None,
        })
        .collect()
}
