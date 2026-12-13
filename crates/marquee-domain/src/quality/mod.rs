pub mod compiled;
pub mod release_profiles;
pub mod scorer;
pub mod simple;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::parser::ParsedRelease;
use crate::{CustomFormatId, QualityProfileId};

pub use compiled::CompiledRuleset;
pub use release_profiles::ReleaseProfileRule;
pub use scorer::{
    MatchedFormat, ProfileMatchFile, ReleaseEvaluation, ScoreContext, UpgradeDecision, is_upgrade,
    matches_custom_format, matches_custom_format_with_context, normalize_language_code_or_name,
    score_release, score_release_with_bad_groups, score_release_with_context,
    select_best_matching_simple_profile,
};
pub use simple::{
    AnimeSimplePreset, BadGroupsFeed, FALLBACK_BAD_GROUPS, SimpleProfileConfig,
    anime_simple_presets, apply_simple_stage_groups, evaluate_simple_rules,
    simple_stage_group_for_tier,
};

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
/// Tiers belonging to the same non-empty `group` share the rank of the highest-ranked
/// (lowest-index) member of that group.
pub fn effective_tier_rank(qualities: &[QualityTierConfig], idx: usize) -> usize {
    if let Some(group_name) = qualities
        .get(idx)
        .and_then(|q| q.group.as_deref())
        .map(str::trim)
        .filter(|g| !g.is_empty())
    {
        qualities
            .iter()
            .position(|q| {
                q.group
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|g| g.eq_ignore_ascii_case(group_name))
            })
            .unwrap_or(idx)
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
    qualities
        .iter()
        .position(|q| {
            q.group
                .as_deref()
                .map(str::trim)
                .is_some_and(|g| g.eq_ignore_ascii_case(target))
        })
        .map(|idx| effective_tier_rank(qualities, idx))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct FormatCondition {
    pub name: String,
    /// `release_title` | `release_group` | `resolution` | `source` | `hdr` | `audio_codec` | `video_codec` | `edition`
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
    /// - SeaDex-enabled Simple profiles (`prefer_seadex` or `archival_bd`), which target SeaDex
    ///   Best (`+3000`);
    /// - Anime `dual_audio` without SeaDex preference, which targets Dual Audio (`+2000`).
    ///
    /// In Custom Format Mode, if no positive Custom Format scores are configured on the profile,
    /// an unreachable positive `cutoff_format_score` is also clamped to `0`.
    pub fn effective_cutoff_format_score(&self) -> i32 {
        if let Some(simple_cfg) = self.simple_config.as_ref().filter(|c| c.enabled) {
            let preset = simple_cfg.anime_preset.as_deref().map(str::trim);
            if simple_cfg.prefer_seadex
                || preset.is_some_and(|p| p.eq_ignore_ascii_case("archival_bd"))
            {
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

fn text_has_token(text: &str, token: &str) -> bool {
    let tb = token.as_bytes();
    let hb = text.as_bytes();
    if tb.is_empty() || hb.len() < tb.len() {
        return false;
    }
    let mut start = 0usize;
    while let Some(rel) = text[start..].find(token) {
        let idx = start + rel;
        let end = idx + tb.len();
        let left_ok = idx == 0 || !hb[idx - 1].is_ascii_alphanumeric();
        let right_ok = end == hb.len() || !hb[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        start = idx + 1;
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
        || conditions
            .iter()
            .any(|c| c.condition_type.eq_ignore_ascii_case("audio_codec"))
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

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ProfileOutcomeSummary {
    pub narrative: String,
    pub will_download: Vec<String>,
    pub will_block: Vec<String>,
    pub upgrade_story: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SimulatedReleaseVerdict {
    pub label: String,
    pub raw_title: String,
    pub quality: String,
    pub quality_label: String,
    pub size_gb: f64,
    pub accepted: bool,
    pub custom_format_score: i32,
    pub matched_formats: Vec<MatchedFormat>,
    pub rejection_reasons: Vec<String>,
    pub rank: Option<usize>,
    pub is_best_pick: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SimulationResponse {
    pub summary: ProfileOutcomeSummary,
    pub best_pick: Option<SimulatedReleaseVerdict>,
    pub releases: Vec<SimulatedReleaseVerdict>,
}

pub fn build_profile_summary(
    profile: &QualityProfile,
    formats: &[CustomFormat],
) -> ProfileOutcomeSummary {
    let allowed: Vec<&QualityTierConfig> = profile.qualities.iter().filter(|q| q.allowed).collect();
    let blocked: Vec<&QualityTierConfig> =
        profile.qualities.iter().filter(|q| !q.allowed).collect();

    let will_download: Vec<String> = allowed
        .iter()
        .map(|q| quality_display_label(&q.name))
        .collect();

    let mut will_block: Vec<String> = Vec::new();
    for key in [
        "SD",
        "HDTV-720p",
        "Remux-2160p",
        "Bluray-2160p",
        "WEBDL-2160p",
        "Bluray-1080p",
    ] {
        if blocked.iter().any(|q| q.name == key) && will_block.len() < 4 {
            will_block.push(quality_display_label(key));
        }
    }

    let mut preferred: Vec<(i32, String)> = Vec::new();
    let mut hard_blocked: Vec<(i32, String)> = Vec::new();
    if let Some(simple_cfg) = profile.simple_config.as_ref().filter(|c| c.enabled) {
        if simple_cfg.prefer_hdr {
            preferred.push((200, "HDR".to_string()));
        }
        if simple_cfg.prefer_surround {
            preferred.push((150, "Surround / Atmos".to_string()));
        }
        match simple_cfg.codec.as_str() {
            "h264" => preferred.push((150, "H.264".to_string())),
            "h265" => preferred.push((150, "H.265 / HEVC".to_string())),
            "h264_only" => {
                preferred.push((150, "H.264".to_string()));
                hard_blocked.push((-10000, "H.265 / HEVC".to_string()));
            }
            _ => {}
        }
        if simple_cfg.avoid_incompatible {
            hard_blocked.push((-10000, "AV1 & DV-only".to_string()));
        }
        if simple_cfg.block_junk {
            hard_blocked.push((-10000, "Hardcoded subs & 3D".to_string()));
        }
        if simple_cfg.block_known_bad_groups {
            hard_blocked.push((-10000, "Community bad groups".to_string()));
        }
        if !simple_cfg.avoid_groups.is_empty() {
            hard_blocked.push((
                -10000,
                format!("{} custom avoided group(s)", simple_cfg.avoid_groups.len()),
            ));
        }
        if simple_cfg.language.eq_ignore_ascii_case("english_only") {
            hard_blocked.push((-10000, "Foreign-only releases".to_string()));
        } else if simple_cfg.language.eq_ignore_ascii_case("original") {
            preferred.push((150, "Original Language / Dual Audio".to_string()));
        }
        if !simple_cfg.prefer_groups.is_empty() {
            preferred.push((
                300,
                format!("{} favorite group(s)", simple_cfg.prefer_groups.len()),
            ));
        }
        if simple_cfg.prefer_seadex {
            preferred.push((3000, "SeaDex Best".to_string()));
        }
        if let Some(preset) = simple_cfg
            .anime_preset
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            match preset.to_ascii_lowercase().as_str() {
                "dual_audio" => preferred.push((2000, "Anime Dual Audio".to_string())),
                "archival_bd" => preferred.push((250, "10-bit & Archival BD".to_string())),
                "subbed_fast" => preferred.push((100, "10-bit Subbed".to_string())),
                _ => {}
            }
        }
    } else {
        for cf in formats {
            let score = profile.format_scores.get(&cf.id).copied().unwrap_or(0);
            if score <= -5000 {
                hard_blocked.push((score, cf.name.clone()));
            } else if score > 0 {
                preferred.push((score, cf.name.clone()));
            }
        }
    }
    // Sort preferred by highest score first, and blocked by most-negative score first.
    preferred.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    hard_blocked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let hard_blocked_count = hard_blocked.len();
    for (_, name) in hard_blocked {
        if will_block.len() < 8 {
            will_block.push(name);
        }
    }
    let preferred_names: Vec<String> = preferred
        .into_iter()
        .take(3)
        .map(|(_, name)| name)
        .collect();

    let narrative = if allowed.is_empty() {
        "No qualities are currently enabled — Marquee will not download anything with this profile."
            .to_string()
    } else {
        let highest = quality_display_label(&allowed[0].name);
        let lowest = quality_display_label(&allowed[allowed.len() - 1].name);
        let range = if allowed.len() == 1 {
            highest
        } else {
            format!("{lowest} up to {highest}")
        };
        let pref = if preferred_names.is_empty() {
            String::new()
        } else {
            format!(" Top picks: {}.", preferred_names.join(" · "))
        };
        let blk = if hard_blocked_count > 0 {
            format!(
                " Blocks {hard_blocked_count} unwanted rule{}.",
                if hard_blocked_count == 1 { "" } else { "s" }
            )
        } else {
            String::new()
        };
        format!("Accepts {range}.{pref}{blk}")
    };

    let upgrade_story = if !profile.upgrade_allowed || allowed.is_empty() {
        "Downloads the first acceptable release and never upgrades.".to_string()
    } else {
        let highest = quality_display_label(&allowed[0].name);
        let entry = quality_display_label(&allowed[allowed.len() - 1].name);
        let target = allowed
            .iter()
            .find(|q| {
                q.name.eq_ignore_ascii_case(&profile.cutoff_quality)
                    || q.group
                        .as_deref()
                        .map(str::trim)
                        .is_some_and(|g| g.eq_ignore_ascii_case(&profile.cutoff_quality))
            })
            .map(|q| {
                q.group
                    .as_deref()
                    .map(str::trim)
                    .filter(|g| !g.is_empty() && g.eq_ignore_ascii_case(&profile.cutoff_quality))
                    .map(str::to_string)
                    .unwrap_or_else(|| quality_display_label(&q.name))
            })
            .unwrap_or_else(|| highest.clone());
        if entry == target && allowed.len() > 1 && profile.effective_cutoff_format_score() > 0 {
            format!(
                "Score-driven upgrades: accepts releases up to {highest} and automatically upgrades whenever a better-matching release appears."
            )
        } else if entry == target {
            format!(
                "Grabs {target} and upgrades if a better-matching release (e.g. better audio, HDR, or trusted group) appears."
            )
        } else {
            format!(
                "Grabs {entry} as soon as it's available, then automatically upgrades up to {target} and stops once your target quality & preferred formats are met."
            )
        }
    };

    ProfileOutcomeSummary {
        narrative,
        will_download,
        will_block,
        upgrade_story,
    }
}

pub fn simulate_profile(
    profile: &QualityProfile,
    formats: &[CustomFormat],
    global_limits: &GlobalSizeLimits,
    extra_title: Option<&str>,
    extra_size_gb: Option<f64>,
    runtime_mins: i32,
) -> SimulationResponse {
    simulate_profile_with_bad_groups(
        profile,
        formats,
        global_limits,
        extra_title,
        extra_size_gb,
        runtime_mins,
        &[],
    )
}

pub fn simulate_profile_with_bad_groups(
    profile: &QualityProfile,
    formats: &[CustomFormat],
    global_limits: &GlobalSizeLimits,
    extra_title: Option<&str>,
    extra_size_gb: Option<f64>,
    runtime_mins: i32,
    community_bad_groups: &[String],
) -> SimulationResponse {
    let ruleset = CompiledRuleset::from_custom_formats(formats);
    simulate_profile_with_ruleset(
        profile,
        formats,
        &ruleset,
        global_limits,
        extra_title,
        extra_size_gb,
        runtime_mins,
        community_bad_groups,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn simulate_profile_with_ruleset(
    profile: &QualityProfile,
    formats: &[CustomFormat],
    ruleset: &CompiledRuleset,
    global_limits: &GlobalSizeLimits,
    extra_title: Option<&str>,
    extra_size_gb: Option<f64>,
    runtime_mins: i32,
    community_bad_groups: &[String],
) -> SimulationResponse {
    let effective = profile.with_global_size_limits(global_limits);
    let summary = build_profile_summary(&effective, formats);

    let is_tv = profile.media_type.eq_ignore_ascii_case("tv")
        || profile.media_type.eq_ignore_ascii_case("series")
        || profile.media_type.eq_ignore_ascii_case("anime");
    let effective_runtime = if is_tv && runtime_mins == 120 {
        50
    } else {
        runtime_mins.max(1)
    };

    let mut samples: Vec<(String, String, f64)> = if is_tv {
        vec![
            (
                "4K Blu-ray + DV/HDR10 + Atmos".to_string(),
                "Severance.S02E01.2160p.UHD.BluRay.DV.HDR10.TrueHD.Atmos.x265-DON".to_string(),
                9.8,
            ),
            (
                "4K WEB-DL + DV/HDR10 (Apple TV+)".to_string(),
                "Severance.S02E01.2160p.ATVP.WEB-DL.DDP5.1.Atmos.DV.HDR10.H.265-FLUX".to_string(),
                6.2,
            ),
            (
                "4K WEB-DL (Dolby Vision only, no HDR10)".to_string(),
                "Severance.S02E01.2160p.ATVP.WEB-DL.DDP5.1.DV.H.265-NTb".to_string(),
                5.9,
            ),
            (
                "1080p Blu-ray (Season Boxset)".to_string(),
                "Severance.S02E01.1080p.BluRay.DDP5.1.x264-SPARKS".to_string(),
                4.4,
            ),
            (
                "1080p WEB-DL (Apple TV+, H.264)".to_string(),
                "Severance.S02E01.1080p.ATVP.WEB-DL.DDP5.1.H.264-NTb".to_string(),
                2.8,
            ),
            (
                "1080p WEB-DL (Compact x265)".to_string(),
                "Severance.S02E01.1080p.WEB-DL.x265.10bit.AAC5.1-QxR".to_string(),
                1.4,
            ),
            (
                "1080p HDTV (Air-Night Broadcast)".to_string(),
                "Severance.S02E01.1080p.HDTV.x264-KILLERS".to_string(),
                2.1,
            ),
            (
                "720p WEB-DL (Low-Quality Group)".to_string(),
                "Severance.S02E01.720p.WEB-DL.x264-MeGusta".to_string(),
                0.7,
            ),
            (
                "720p HDTV Broadcast".to_string(),
                "Severance.S02E01.720p.HDTV.x264-SYNCOPY".to_string(),
                0.9,
            ),
        ]
    } else {
        vec![
            (
                "4K Remux + DV/HDR10 + TrueHD Atmos".to_string(),
                "Dune.Part.Two.2024.2160p.UHD.BluRay.REMUX.DV.HDR10.TrueHD.Atmos.7.1.HEVC-FraMeSToR"
                    .to_string(),
                68.5,
            ),
            (
                "4K Blu-ray + DV/HDR10 + Atmos".to_string(),
                "Dune.Part.Two.2024.2160p.UHD.BluRay.DV.HDR10.TrueHD.Atmos.x265-DON".to_string(),
                26.2,
            ),
            (
                "4K WEB-DL + DV/HDR10 (Safe Hybrid)".to_string(),
                "Dune.Part.Two.2024.2160p.MA.WEB-DL.DDP5.1.Atmos.DV.HDR10.H.265-FLUX".to_string(),
                17.8,
            ),
            (
                "4K WEB-DL (Dolby Vision only, no HDR10)".to_string(),
                "Dune.Part.Two.2024.2160p.ATVP.WEB-DL.DDP5.1.DV.H.265-NTb".to_string(),
                15.6,
            ),
            (
                "1080p Blu-ray (IMAX, Trusted Group)".to_string(),
                "Dune.Part.Two.2024.IMAX.1080p.BluRay.DDP5.1.x264-SPARKS".to_string(),
                14.5,
            ),
            (
                "1080p Blu-ray (Compact x265)".to_string(),
                "Dune.Part.Two.2024.1080p.BluRay.x265.10bit.AAC5.1-QxR".to_string(),
                4.8,
            ),
            (
                "1080p WEB-DL (Amazon, Repack)".to_string(),
                "Dune.Part.Two.2024.1080p.AMZN.WEB-DL.DDP5.1.H.264-NTb.REPACK".to_string(),
                9.2,
            ),
            (
                "1080p WEBRip (Micro-encode / YTS)".to_string(),
                "Dune.Part.Two.2024.1080p.WEBRip.x264-YTS".to_string(),
                1.6,
            ),
            (
                "720p HDTV Broadcast".to_string(),
                "Dune.Part.Two.2024.720p.HDTV.x264-KILLERS".to_string(),
                2.4,
            ),
            (
                "Telesync / Screener".to_string(),
                "Dune.Part.Two.2024.HDTS.x264-COLLECTiVE".to_string(),
                1.8,
            ),
            (
                "CAM / Workprint".to_string(),
                "Dune.Part.Two.2024.HDCAM.x264-COLLECTiVE".to_string(),
                1.3,
            ),
        ]
    };

    if let Some(custom) = extra_title.map(str::trim).filter(|s| !s.is_empty()) {
        samples.insert(
            0,
            (
                "Your Custom Release".to_string(),
                custom.to_string(),
                extra_size_gb.unwrap_or(12.0),
            ),
        );
    }

    let mut evaluated: Vec<(Option<usize>, SimulatedReleaseVerdict)> = samples
        .into_iter()
        .map(|(label, title, size_gb)| {
            let size_bytes = (size_gb.is_finite() && size_gb > 0.0)
                .then_some((size_gb * 1024.0 * 1024.0 * 1024.0) as u64);
            let eval = score_release_with_bad_groups(
                &title,
                size_bytes,
                Some(effective_runtime),
                &effective,
                ruleset,
                community_bad_groups,
            );
            let verdict = SimulatedReleaseVerdict {
                label,
                raw_title: title,
                quality_label: quality_display_label(&eval.quality),
                quality: eval.quality,
                size_gb,
                accepted: eval.accepted,
                custom_format_score: eval.custom_format_score,
                matched_formats: eval.matched_formats,
                rejection_reasons: eval.rejection_reasons,
                rank: None,
                is_best_pick: false,
            };
            (eval.quality_rank, verdict)
        })
        .collect();

    // Sort accepted first, then higher quality tier (lower index), then higher CF score
    evaluated.sort_by(|a, b| {
        b.1.accepted
            .cmp(&a.1.accepted)
            .then_with(|| {
                a.0.unwrap_or(usize::MAX)
                    .cmp(&b.0.unwrap_or(usize::MAX))
            })
            .then_with(|| b.1.custom_format_score.cmp(&a.1.custom_format_score))
    });

    let mut releases: Vec<SimulatedReleaseVerdict> = Vec::with_capacity(evaluated.len());
    let mut accepted_rank = 0usize;
    let mut best_pick = None;

    for (_, mut v) in evaluated {
        if v.accepted {
            accepted_rank += 1;
            v.rank = Some(accepted_rank);
            if accepted_rank == 1 {
                v.is_best_pick = true;
                best_pick = Some(v.clone());
            }
        }
        releases.push(v);
    }

    SimulationResponse {
        summary,
        best_pick,
        releases,
    }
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

/// Map a parsed release into its canonical quality tier name (e.g. `Remux-2160p`, `WEBDL-1080p`, `SD`).
pub fn resolve_quality_name(parsed: &ParsedRelease) -> String {
    let raw_res = parsed.resolution.as_deref().unwrap_or("");
    let res = match raw_res {
        "1080i" => "1080p",
        "720i" => "720p",
        other => other,
    };
    let src = parsed.quality_source.as_deref().unwrap_or("");
    let is_remux = parsed
        .quality_modifier
        .as_deref()
        .is_some_and(|m| m.eq_ignore_ascii_case("REMUX"))
        || src.eq_ignore_ascii_case("REMUX");

    if src.eq_ignore_ascii_case("CAM") {
        return "CAM".to_string();
    }
    if src.eq_ignore_ascii_case("Telesync") {
        return "Telesync".to_string();
    }
    if src.eq_ignore_ascii_case("DVD") {
        return "SD".to_string();
    }
    if is_remux {
        return match res {
            "2160p" => "Remux-2160p".to_string(),
            _ => "Remux-1080p".to_string(),
        };
    }

    match (res, src) {
        ("2160p", "BluRay") => "Bluray-2160p".to_string(),
        ("2160p", "WEB-DL") => "WEBDL-2160p".to_string(),
        ("2160p", "WEBRip") => "WEBRip-2160p".to_string(),
        ("2160p", _) => "WEBDL-2160p".to_string(),

        ("1080p", "BluRay") => "Bluray-1080p".to_string(),
        ("1080p", "WEB-DL") => "WEBDL-1080p".to_string(),
        ("1080p", "WEBRip") => "WEBRip-1080p".to_string(),
        ("1080p", "HDTV") => "HDTV-1080p".to_string(),
        ("1080p", _) => "WEBDL-1080p".to_string(),

        ("720p", "BluRay") => "Bluray-720p".to_string(),
        ("720p", "WEB-DL") => "WEBDL-720p".to_string(),
        ("720p", "WEBRip") => "WEBRip-720p".to_string(),
        ("720p", "HDTV") => "HDTV-720p".to_string(),
        ("720p", _) => "WEBDL-720p".to_string(),

        ("480p", _) => "SD".to_string(),
        (_, "BluRay") => "Bluray-1080p".to_string(),
        (_, "WEB-DL") => "WEBDL-1080p".to_string(),
        (_, "WEBRip") => "WEBRip-1080p".to_string(),
        (_, "HDTV") => "HDTV-720p".to_string(),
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
        "remux-1080p" | "bluray-1080p-remux" => "Remux-1080p",
        "bluray-1080p" => "Bluray-1080p",
        "webdl-1080p" | "web-dl-1080p" | "web-1080p" => "WEBDL-1080p",
        "webrip-1080p" => "WEBRip-1080p",
        "bluray-720p" => "Bluray-720p",
        "webdl-720p" | "web-dl-720p" | "web-720p" => "WEBDL-720p",
        "webrip-720p" => "WEBRip-720p",
        "hdtv-1080p" => "HDTV-1080p",
        "hdtv-720p" => "HDTV-720p",
        "sd" | "dvd" | "sdtv" | "webdl-480p" | "webrip-480p" | "bluray-480p" => "SD",
        "telesync" | "ts" | "hdts" | "tsrip" | "telecine" | "tc" | "hdtc" | "dvdscr" | "bdscr"
        | "webscr" | "screener" | "scr" => "Telesync",
        "cam" | "hdcam" | "camrip" | "workprint" | "wp" => "CAM",
        _ => return None,
    };
    Some(mapped.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simulate_profile_picks_best_matching_movie_release() {
        let mut tiers = default_all_tiers(false);
        for t in &mut tiers {
            if matches!(t.name.as_str(), "Bluray-1080p" | "WEBDL-1080p" | "Bluray-2160p") {
                t.allowed = true;
            }
        }
        let profile = QualityProfile {
            id: QualityProfileId::new(100),
            name: "1080p / 4K Movie".to_string(),
            media_type: "movie".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "Bluray-2160p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: tiers,
            format_scores: BTreeMap::new(),
            source: "simple".to_string(),
            external_id: None,
            simple_config: Some(SimpleProfileConfig::default()),
        };

        let res = simulate_profile(
            &profile,
            &[],
            &preset_size_limits("trash"),
            None,
            None,
            120,
        );
        let best = res.best_pick.expect("best pick should be selected");
        assert_eq!(best.quality, "Bluray-2160p");
        assert!(best.is_best_pick);
        assert_eq!(best.rank, Some(1));
    }

    #[test]
    fn simple_mode_effective_cutoff_ignores_stale_cf_cutoff_and_prefers_tier_cutoff() {
        use crate::quality::scorer::{is_upgrade, score_release_with_context, ScoreContext};
        use crate::quality::simple::SimpleProfileConfig;
        use crate::quality::CompiledRuleset;

        let base = QualityProfile {
            id: QualityProfileId::new(101),
            name: "TRaSH Seeded Simple".to_string(),
            media_type: "movie".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 10_000,
            min_upgrade_increment: 1,
            qualities: default_all_tiers(true),
            format_scores: BTreeMap::new(),
            source: "simple".to_string(),
            external_id: None,
            simple_config: Some(SimpleProfileConfig::default()),
        };
        assert_eq!(base.effective_cutoff_format_score(), 0);

        let ruleset = CompiledRuleset::default();
        let sdr = score_release_with_context(
            "Movie.2024.1080p.WEB-DL.x264-GRP",
            &base,
            &ruleset,
            &ScoreContext::default(),
        );
        let hdr = score_release_with_context(
            "Movie.2024.1080p.WEB-DL.HDR10.x265-GRP",
            &base,
            &ruleset,
            &ScoreContext::default(),
        );
        // Once target tier (WEBDL-1080p) is met with score >= 0, SDR is cutoff-met and won't trigger endless upgrades.
        assert!(!is_upgrade(&sdr, &hdr, &base).should_upgrade);
        assert!(!is_upgrade(&hdr, &hdr, &base).should_upgrade);

        let dual_cfg = SimpleProfileConfig::for_anime_preset("dual_audio").unwrap();
        let anime_prof = QualityProfile {
            cutoff_quality: "Bluray-1080p".to_string(),
            simple_config: Some(dual_cfg.clone()),
            ..base.clone()
        };
        assert_eq!(anime_prof.effective_cutoff_format_score(), 3000);

        let dual_no_seadex = QualityProfile {
            cutoff_quality: "Bluray-1080p".to_string(),
            simple_config: Some(SimpleProfileConfig {
                prefer_seadex: false,
                ..dual_cfg
            }),
            ..base.clone()
        };
        assert_eq!(dual_no_seadex.effective_cutoff_format_score(), 2000);

        let subbed = score_release_with_context(
            "[SubsPlease] Frieren - 01 (1080p) [ABC12345].mkv",
            &dual_no_seadex,
            &ruleset,
            &ScoreContext::default(),
        );
        let dual = score_release_with_context(
            "[Judas] Frieren - 01 (1080p BluRay Dual Audio) [DEF67890].mkv",
            &dual_no_seadex,
            &ruleset,
            &ScoreContext::default(),
        );
        assert!(is_upgrade(&subbed, &dual, &dual_no_seadex).should_upgrade);
        assert!(!is_upgrade(&dual, &dual, &dual_no_seadex).should_upgrade);

        // archival_bd / prefer_seadex must allow upgrading a regular Bluray-1080p to SeaDex Best
        let archival_cfg = SimpleProfileConfig::for_anime_preset("archival_bd").unwrap();
        let archival_prof = QualityProfile {
            cutoff_quality: "Bluray-1080p".to_string(),
            simple_config: Some(archival_cfg),
            ..base
        };
        assert_eq!(archival_prof.effective_cutoff_format_score(), 3000);

        let regular_bd = score_release_with_context(
            "[GroupA] Frieren - 01 (1080p BluRay 10bit FLAC).mkv",
            &archival_prof,
            &ruleset,
            &ScoreContext::default(),
        );
        let seadex_best = SeaDexMatch {
            is_best: true,
            dual_audio: false,
            release_group: Some("GroupB".to_string()),
            matched_by: "group".to_string(),
            notes: None,
        };
        let seadex_best_bd = score_release_with_context(
            "[GroupB] Frieren - 01 (1080p BluRay 10bit FLAC).mkv",
            &archival_prof,
            &ruleset,
            &ScoreContext {
                seadex_match: Some(&seadex_best),
                ..ScoreContext::default()
            },
        );
        assert!(is_upgrade(&regular_bd, &seadex_best_bd, &archival_prof).should_upgrade);
        assert!(!is_upgrade(&seadex_best_bd, &seadex_best_bd, &archival_prof).should_upgrade);
    }

    #[test]
    fn resolve_quality_name_handles_resolutionless_webrip_and_hdtv() {
        let webrip = crate::parser::parse_release_name("Show.S01E01.WEBRip.x264-GRP");
        assert_eq!(resolve_quality_name(&webrip), "WEBRip-1080p");

        let hdtv = crate::parser::parse_release_name("Show.S01E01.HDTV.x264-GRP");
        assert_eq!(resolve_quality_name(&hdtv), "HDTV-720p");
    }

    #[test]
    fn simple_stage_groups_prevent_webrip_cutoff_churn_while_preferring_webdl() {
        // Even if only WEBDL-1080p was initially allowed, apply_simple_stage_groups must
        // allow sibling WEBRip-1080p in the same "WEB 1080p" stage.
        let mut partial = default_all_tiers(false);
        for t in &mut partial {
            if t.name == "WEBDL-1080p" {
                t.allowed = true;
            }
        }
        apply_simple_stage_groups("movie", &mut partial);
        assert!(
            partial
                .iter()
                .find(|t| t.name == "WEBRip-1080p")
                .is_some_and(|t| t.allowed),
            "sibling WEBRip-1080p must be allowed when WEBDL-1080p is allowed in Simple mode"
        );

        let mut qualities = default_all_tiers(true);
        apply_simple_stage_groups("movie", &mut qualities);

        let profile = QualityProfile {
            id: QualityProfileId::new(99),
            name: "Watch ASAP".to_string(),
            media_type: "movie".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: qualities.clone(),
            format_scores: BTreeMap::new(),
            source: "simple".to_string(),
            external_id: None,
            simple_config: Some(SimpleProfileConfig::default()),
        };
        let ruleset = CompiledRuleset::default();

        let webrip = score_release_with_context(
            "Movie.2024.1080p.WEBRip.x264-GRP",
            &profile,
            &ruleset,
            &ScoreContext::default(),
        );
        let webdl = score_release_with_context(
            "Movie.2024.1080p.WEB-DL.x264-GRP",
            &profile,
            &ruleset,
            &ScoreContext::default(),
        );

        // Same effective quality rank (grouped under "WEB 1080p")
        assert_eq!(webrip.quality, "WEBRip-1080p");
        assert_eq!(webdl.quality, "WEBDL-1080p");
        assert_eq!(webrip.quality_rank, webdl.quality_rank);
        assert_eq!(
            webrip.quality_rank,
            effective_quality_rank(&profile.qualities, &profile.cutoff_quality)
        );
        // Fresh search tie-breaker still prefers untouched WEB-DL over WEBRip
        assert!(webdl.custom_format_score > webrip.custom_format_score);
        // Existing 1080p WEBRip meets the 1080p WEB cutoff and does NOT churn to WEB-DL
        assert!(!is_upgrade(&webrip, &webdl, &profile).should_upgrade);

        // Movie 4K Bluray -> 4K Remux must remain distinct upgrade stages
        assert_ne!(
            effective_quality_rank(&qualities, "Bluray-2160p"),
            effective_quality_rank(&qualities, "Remux-2160p")
        );
        // Movie 720p HD bundles HDTV-720p with WEBDL-720p
        assert_eq!(
            effective_quality_rank(&qualities, "HDTV-720p"),
            effective_quality_rank(&qualities, "WEBDL-720p")
        );

        // TV profiles bundle SD + HDTV-720p, 720p WEB tiers, and 4K Disc tiers
        let mut tv_qualities = default_all_tiers(true);
        apply_simple_stage_groups("series", &mut tv_qualities);
        assert_eq!(
            effective_quality_rank(&tv_qualities, "SD"),
            effective_quality_rank(&tv_qualities, "HDTV-720p")
        );
        assert_eq!(
            effective_quality_rank(&tv_qualities, "WEBRip-720p"),
            effective_quality_rank(&tv_qualities, "WEBDL-720p")
        );
        assert_eq!(
            effective_quality_rank(&tv_qualities, "Bluray-2160p"),
            effective_quality_rank(&tv_qualities, "Remux-2160p")
        );
    }
}
