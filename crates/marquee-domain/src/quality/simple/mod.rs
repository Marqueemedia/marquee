//! Simple Lifecycle Mode configuration, target-language adjustment, stage grouping, and re-exports.
//!
//! Owns `SimpleProfileConfig` (with lossless legacy `v2.0.0-rc.*` serde upgrade), `AnimeSimplePreset`,
//! `BadGroupsFeed`, `simple_stage_group_for_profile`, `apply_simple_stage_groups_for_profile`,
//! `effective_profile_for_target_language`, and submodules `catalog` and `rules`. Does *not* own
//! advanced custom formats (`conditions.rs`) or live feed fetching (`marquee-integrations`).
//! Invariant: embedded `simple_catalog.json` v2 is the single source of truth for Rust and UI.

mod catalog;
pub(crate) mod rules;

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};
use utoipa::ToSchema;

use super::conditions::normalize_language_code_or_name;
use super::{QualityProfile, QualityTierConfig};

pub use self::catalog::{
    COMPACT_SAFE_ENCODER_GROUPS, FALLBACK_BAD_GROUPS, ScopedSizeTiers, SimpleAnimePresetDef,
    SimpleCatalog, SimpleQuickFillTemplate, SimpleSizeStrategyDef, SimpleStageDef,
    SimpleStarterPreset, anime_simple_presets, derive_default_label_from_profile_name,
    simple_catalog,
};
pub use self::rules::{
    evaluate_simple_rules, evaluate_simple_rules_with_bonuses, evaluate_simple_rules_with_context,
    is_compact_safe_group_exempt,
};

/// Canonical Quality Group assignment for Simple Lifecycle Mode profiles using `media_type`
/// (and optional `simple_cfg.archetype` so `tv_daily` uses the contiguous `"Fast HD"` group).
pub fn simple_stage_group_for_profile(
    media_type: &str,
    simple_cfg: Option<&SimpleProfileConfig>,
    tier_name: &str,
) -> Option<&'static str> {
    let needle = tier_name.trim();
    if needle.is_empty() {
        return None;
    }

    let cat = simple_catalog();
    let is_daily = simple_cfg
        .is_some_and(|c| c.enabled && c.archetype.trim().eq_ignore_ascii_case("tv_daily"));
    if is_daily {
        return cat
            .daily_tv_stages
            .iter()
            .find(|stage| stage.tiers.iter().any(|t| t.eq_ignore_ascii_case(needle)))
            .and_then(|stage| stage.group.as_deref());
    }

    let is_tv = matches!(
        media_type.trim().to_ascii_lowercase().as_str(),
        "series" | "tv" | "anime"
    );
    let stages = if is_tv {
        &cat.tv_stages
    } else {
        &cat.movie_stages
    };
    stages
        .iter()
        .find(|stage| stage.tiers.iter().any(|t| t.eq_ignore_ascii_case(needle)))
        .and_then(|stage| stage.group.as_deref())
}

/// Canonical Quality Group assignment for Simple Lifecycle Mode profiles using `media_type` only.
pub fn simple_stage_group_for_tier(media_type: &str, tier_name: &str) -> Option<&'static str> {
    simple_stage_group_for_profile(media_type, None, tier_name)
}

/// Returns `true` when `tier_name` is a lossless Remux tier that should remain opt-in unless
/// `include_remux == true`.
pub fn is_remux_tier(tier_name: &str) -> bool {
    let lower = tier_name.trim().to_ascii_lowercase();
    lower == "remux-1080p" || lower == "remux-2160p"
}

/// Apply canonical Simple Lifecycle Mode stage groups to a list of quality tiers using the
/// profile's `simple_config` archetype and `include_remux` flag. Sibling tiers inside an enabled
/// group are allowed **except** lossless Remux tiers when `include_remux == false`.
pub fn apply_simple_stage_groups_for_profile(
    media_type: &str,
    simple_cfg: Option<&SimpleProfileConfig>,
    qualities: &mut [QualityTierConfig],
) {
    let include_remux = simple_cfg.is_some_and(|c| c.include_remux);
    for tier in qualities.iter_mut() {
        tier.group =
            simple_stage_group_for_profile(media_type, simple_cfg, &tier.name).map(str::to_string);
    }

    let allowed_groups: Vec<String> = qualities
        .iter()
        .filter(|t| t.allowed)
        .filter_map(|t| t.group.as_deref())
        .map(str::to_ascii_lowercase)
        .collect();

    if !allowed_groups.is_empty() {
        for tier in qualities.iter_mut() {
            if !include_remux && is_remux_tier(&tier.name) {
                continue;
            }
            if let Some(ref g) = tier.group
                && allowed_groups.iter().any(|ag| ag == &g.to_ascii_lowercase())
            {
                tier.allowed = true;
            }
        }
    }
}

/// Apply canonical Simple Lifecycle Mode stage groups to a list of quality tiers without a
/// `SimpleProfileConfig` (keeps Remux opt-in unchecked when enabling sibling groups).
pub fn apply_simple_stage_groups(media_type: &str, qualities: &mut [QualityTierConfig]) {
    apply_simple_stage_groups_for_profile(media_type, None, qualities);
}

/// Plain-English profile preferences used when a QualityProfile runs in Simple Lifecycle Mode
/// (bypassing external TRaSH/Profilarr Custom Format score math).
#[derive(Debug, Clone, Serialize, PartialEq, Eq, ToSchema)]
pub struct SimpleProfileConfig {
    /// When `true`, Simple Lifecycle Mode drives scoring and ignores external CF scores.
    /// When `false`, the full TRaSH Guides / Profilarr Custom Format scoring engine runs.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// `"movie"` | `"anime_movie"` | `"tv_weekly"` | `"tv_daily"` | `"anime_series"` | `"kids_family"`
    #[serde(default = "default_archetype")]
    pub archetype: String,
    /// `"trash"` | `"balanced"` | `"compact"` | `"relaxed"` | `"inherit"`
    #[serde(default = "default_size_strategy_compat")]
    pub size_strategy: String,
    /// Explicit opt-in for lossless `Remux-1080p` / `Remux-2160p` tiers on non-Collector profiles.
    #[serde(default)]
    pub include_remux: bool,
    /// `"major_improvements"` | `"tiebreak_only"`
    #[serde(default = "default_preference_upgrade_mode_compat")]
    pub preference_upgrade_mode: String,
    /// `"smart"` | `"any"` | `"h264"` | `"h265"` | `"h264_only"`
    #[serde(default = "default_codec")]
    pub codec: String,
    /// `"prefer_dv_hdr10_fallback"` | `"prefer_any_hdr"` | `"neutral"` | `"sdr_only"`
    #[serde(default = "default_hdr_mode")]
    pub hdr_mode: String,
    /// Independent AV1 playback compatibility guard (`true` blocks AV1).
    #[serde(default = "default_true")]
    pub block_av1: bool,
    /// `"any"` | `"streaming_surround"` | `"home_theater_lossless"` | `"stereo_safe"`
    #[serde(default = "default_audio_mode")]
    pub audio_mode: String,
    /// Canonical Marquee language name (`"English"`, `"French"`, `"Spanish (Latino)"`, etc.).
    #[serde(default = "default_primary_language")]
    pub primary_language: String,
    /// `"original_with_subs"` | `"prefer_dub"` | `"require_primary"` | `"any"`
    #[serde(default = "default_foreign_audio_policy")]
    pub foreign_audio_policy: String,
    /// Movie cut preference: `"any"` | `"prefer_special"` | `"prefer_theatrical"`
    #[serde(default = "default_any_str")]
    pub edition_preference: String,
    #[serde(default = "default_true")]
    pub block_junk: bool,
    #[serde(default = "default_true")]
    pub block_known_bad_groups: bool,
    #[serde(default)]
    pub avoid_groups: Vec<String>,
    #[serde(default)]
    pub prefer_groups: Vec<String>,
    /// Optional curated anime preset: `"subbed_fast"` | `"dual_audio"` | `"dub_only"` | `"archival_bd"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anime_preset: Option<String>,
    /// Boost SeaDex-verified Best (+3000) / Alt (+1500) releases when AniList ID is linked.
    #[serde(default)]
    pub prefer_seadex: bool,
}

#[derive(Deserialize)]
struct SimpleProfileConfigWire {
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default)]
    archetype: Option<String>,
    #[serde(default)]
    size_strategy: Option<String>,
    #[serde(default)]
    include_remux: Option<bool>,
    #[serde(default)]
    preference_upgrade_mode: Option<String>,
    #[serde(default)]
    codec: Option<String>,
    #[serde(default)]
    hdr_mode: Option<String>,
    #[serde(default)]
    block_av1: Option<bool>,
    #[serde(default)]
    audio_mode: Option<String>,
    #[serde(default)]
    primary_language: Option<String>,
    #[serde(default)]
    foreign_audio_policy: Option<String>,
    #[serde(default)]
    edition_preference: Option<String>,
    #[serde(default = "default_true")]
    block_junk: bool,
    #[serde(default = "default_true")]
    block_known_bad_groups: bool,
    #[serde(default)]
    avoid_groups: Vec<String>,
    #[serde(default)]
    prefer_groups: Vec<String>,
    #[serde(default)]
    anime_preset: Option<String>,
    #[serde(default)]
    prefer_seadex: bool,
    // Legacy v2.0.0-rc.1..rc.30 fields mapped losslessly on deserialize.
    #[serde(default)]
    prefer_hdr: Option<bool>,
    #[serde(default)]
    avoid_incompatible: Option<bool>,
    #[serde(default)]
    prefer_surround: Option<bool>,
    #[serde(default)]
    language: Option<String>,
}

impl<'de> Deserialize<'de> for SimpleProfileConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = SimpleProfileConfigWire::deserialize(deserializer)?;
        let legacy_prefer_hdr = wire.prefer_hdr.unwrap_or(true);
        let legacy_avoid_incompat = wire.avoid_incompatible.unwrap_or(true);

        let hdr_mode = wire.hdr_mode.unwrap_or_else(|| match (legacy_prefer_hdr, legacy_avoid_incompat) {
            (true, true) => "prefer_dv_hdr10_fallback".to_string(),
            (true, false) => "prefer_any_hdr".to_string(),
            (false, _) => "neutral".to_string(),
        });

        let block_av1 = wire.block_av1.unwrap_or(legacy_avoid_incompat);

        let audio_mode = wire.audio_mode.unwrap_or_else(|| {
            if wire.prefer_surround.unwrap_or(false) {
                "streaming_surround".to_string()
            } else {
                "any".to_string()
            }
        });

        let foreign_audio_policy = wire.foreign_audio_policy.unwrap_or_else(|| {
            match wire
                .language
                .as_deref()
                .map(str::trim)
                .map(str::to_ascii_lowercase)
                .as_deref()
            {
                Some("english_only") => "require_primary".to_string(),
                Some("original") => "original_with_subs".to_string(),
                Some("any") => "any".to_string(),
                _ => "prefer_dub".to_string(),
            }
        });

        let archetype = wire.archetype.unwrap_or_else(|| {
            if wire
                .anime_preset
                .as_deref()
                .is_some_and(|p| !p.trim().is_empty())
            {
                "anime_series".to_string()
            } else {
                "movie".to_string()
            }
        });

        Ok(Self {
            enabled: wire.enabled,
            archetype,
            size_strategy: wire.size_strategy.unwrap_or_else(default_size_strategy_compat),
            include_remux: wire.include_remux.unwrap_or(false),
            preference_upgrade_mode: wire
                .preference_upgrade_mode
                .unwrap_or_else(default_preference_upgrade_mode_compat),
            codec: wire.codec.unwrap_or_else(default_codec),
            hdr_mode,
            block_av1,
            audio_mode,
            primary_language: wire
                .primary_language
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(default_primary_language),
            foreign_audio_policy,
            edition_preference: wire
                .edition_preference
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(default_any_str),
            block_junk: wire.block_junk,
            block_known_bad_groups: wire.block_known_bad_groups,
            avoid_groups: wire.avoid_groups,
            prefer_groups: wire.prefer_groups,
            anime_preset: wire.anime_preset,
            prefer_seadex: wire.prefer_seadex,
        })
    }
}

impl SimpleProfileConfig {
    /// Returns whether SeaDex bonuses apply to the given content type.
    ///
    /// Standard Movie Simple profiles (`anime_preset = None`) automatically apply SeaDex on
    /// mapped Anime Movies; Anime preset profiles strictly honor `self.prefer_seadex`.
    pub fn allows_seadex_for_content(&self, is_anime_content: bool) -> bool {
        let has_preset = self
            .anime_preset
            .as_deref()
            .is_some_and(|p| !p.trim().is_empty());
        self.prefer_seadex || (is_anime_content && !has_preset)
    }
}

/// Return a target-adjusted `QualityProfile` when the version target pins a specific
/// `preferred_language` (e.g. `"French"`).
pub fn effective_profile_for_target_language<'a>(
    profile: &'a QualityProfile,
    preferred_language: Option<&str>,
) -> std::borrow::Cow<'a, QualityProfile> {
    let Some(lang) = preferred_language.map(str::trim).filter(|s| !s.is_empty()) else {
        return std::borrow::Cow::Borrowed(profile);
    };
    let active_simple = profile.simple_config.as_ref().filter(|c| c.enabled);
    let Some(cfg) = active_simple else {
        // Advanced (custom format) profile: honor target `preferred_language` when it conflicts
        // with a restrictive profile-level language filter (leaving `any`/`original` untouched).
        if !profile.language.eq_ignore_ascii_case("any")
            && !profile.language.eq_ignore_ascii_case("original")
            && !profile.language.eq_ignore_ascii_case(lang)
        {
            let mut cloned = profile.clone();
            cloned.language = lang.to_string();
            return std::borrow::Cow::Owned(cloned);
        }
        return std::borrow::Cow::Borrowed(profile);
    };

    let canonical = normalize_language_code_or_name(lang).unwrap_or(lang);
    let current_norm = normalize_language_code_or_name(&cfg.primary_language)
        .unwrap_or(cfg.primary_language.as_str());
    let needs_policy_shift = !cfg
        .foreign_audio_policy
        .eq_ignore_ascii_case("require_primary")
        && !cfg.foreign_audio_policy.eq_ignore_ascii_case("prefer_dub");
    if canonical.eq_ignore_ascii_case(current_norm) && !needs_policy_shift {
        return std::borrow::Cow::Borrowed(profile);
    }

    let mut cloned = profile.clone();
    if let Some(ref mut sc) = cloned.simple_config {
        sc.primary_language = canonical.to_string();
        if !sc
            .foreign_audio_policy
            .eq_ignore_ascii_case("require_primary")
        {
            sc.foreign_audio_policy = "prefer_dub".to_string();
        }
    }
    std::borrow::Cow::Owned(cloned)
}

fn default_true() -> bool {
    true
}

fn default_archetype() -> String {
    "movie".to_string()
}

fn default_size_strategy_compat() -> String {
    "inherit".to_string()
}

fn default_preference_upgrade_mode_compat() -> String {
    "tiebreak_only".to_string()
}

fn default_codec() -> String {
    "any".to_string()
}

fn default_hdr_mode() -> String {
    "prefer_dv_hdr10_fallback".to_string()
}

fn default_audio_mode() -> String {
    "any".to_string()
}

fn default_primary_language() -> String {
    "English".to_string()
}

fn default_foreign_audio_policy() -> String {
    "prefer_dub".to_string()
}

fn default_any_str() -> String {
    "any".to_string()
}

impl Default for SimpleProfileConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            archetype: default_archetype(),
            size_strategy: default_size_strategy_compat(),
            include_remux: false,
            preference_upgrade_mode: default_preference_upgrade_mode_compat(),
            codec: default_codec(),
            hdr_mode: default_hdr_mode(),
            block_av1: true,
            audio_mode: default_audio_mode(),
            primary_language: default_primary_language(),
            foreign_audio_policy: default_foreign_audio_policy(),
            edition_preference: default_any_str(),
            block_junk: true,
            block_known_bad_groups: true,
            avoid_groups: Vec::new(),
            prefer_groups: Vec::new(),
            anime_preset: None,
            prefer_seadex: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AnimeSimplePreset {
    pub id: &'static str,
    pub name: &'static str,
    pub default_label: Option<&'static str>,
    pub description: &'static str,
    pub recommended_cutoff: &'static str,
    pub config: SimpleProfileConfig,
}

impl SimpleProfileConfig {
    /// Curated zero-config Simple Lifecycle Mode preset for anime libraries.
    pub fn for_anime_preset(preset: &str) -> Option<Self> {
        let needle = preset.trim();
        simple_catalog()
            .anime_presets
            .iter()
            .find(|p| p.id.eq_ignore_ascii_case(needle))
            .map(|p| p.config.clone())
    }

    /// Resolve the canonical `size_strategies[].tiers_by_scope` key for this profile config.
    pub fn size_scope_key(&self, media_type: &str) -> &'static str {
        match self.archetype.trim().to_ascii_lowercase().as_str() {
            "tv_daily" => "tv_daily",
            "anime_series" | "anime_movie" => "anime",
            "tv_weekly" => "tv_weekly",
            _ => match media_type.trim().to_ascii_lowercase().as_str() {
                "anime" => "anime",
                "series" | "tv" => "tv_weekly",
                _ => "movie",
            },
        }
    }

    /// Curated smart-default v2 configuration for a starter preset ID (`movie_1080p`,
    /// `movie_4k_living`, `movie_collector`, `movie_asap`, `anime_movie`, `kids_movie`,
    /// `tv_1080p_stream`, `tv_airnight`, `tv_daily`, `tv_4k_prestige`, `tv_1080p_archive`, `kids_tv`).
    pub fn for_starter_preset(preset_id: &str) -> Option<Self> {
        let key = preset_id.trim().to_ascii_lowercase();
        let cfg = match key.as_str() {
            "movie_1080p" => Self {
                archetype: "movie".to_string(),
                size_strategy: "balanced".to_string(),
                include_remux: false,
                preference_upgrade_mode: "major_improvements".to_string(),
                codec: "smart".to_string(),
                hdr_mode: "neutral".to_string(),
                block_av1: true,
                audio_mode: "streaming_surround".to_string(),
                foreign_audio_policy: "original_with_subs".to_string(),
                ..Self::default()
            },
            "movie_4k_living" | "movie_4k_only" => Self {
                archetype: "movie".to_string(),
                size_strategy: "trash".to_string(),
                include_remux: false,
                preference_upgrade_mode: "major_improvements".to_string(),
                codec: "smart".to_string(),
                hdr_mode: "prefer_dv_hdr10_fallback".to_string(),
                block_av1: true,
                audio_mode: "streaming_surround".to_string(),
                foreign_audio_policy: "original_with_subs".to_string(),
                ..Self::default()
            },
            "movie_collector" => Self {
                archetype: "movie".to_string(),
                size_strategy: "relaxed".to_string(),
                include_remux: true,
                preference_upgrade_mode: "major_improvements".to_string(),
                codec: "smart".to_string(),
                hdr_mode: "prefer_dv_hdr10_fallback".to_string(),
                block_av1: true,
                audio_mode: "home_theater_lossless".to_string(),
                foreign_audio_policy: "original_with_subs".to_string(),
                ..Self::default()
            },
            "movie_asap" => Self {
                archetype: "movie".to_string(),
                size_strategy: "balanced".to_string(),
                include_remux: false,
                preference_upgrade_mode: "major_improvements".to_string(),
                codec: "smart".to_string(),
                hdr_mode: "neutral".to_string(),
                block_av1: true,
                audio_mode: "any".to_string(),
                foreign_audio_policy: "original_with_subs".to_string(),
                ..Self::default()
            },
            "anime_movie" => Self {
                archetype: "anime_movie".to_string(),
                size_strategy: "trash".to_string(),
                include_remux: false,
                preference_upgrade_mode: "major_improvements".to_string(),
                codec: "h265".to_string(),
                hdr_mode: "prefer_dv_hdr10_fallback".to_string(),
                block_av1: true,
                audio_mode: "streaming_surround".to_string(),
                foreign_audio_policy: "prefer_dub".to_string(),
                anime_preset: Some("dual_audio".to_string()),
                prefer_seadex: true,
                ..Self::default()
            },
            "kids_movie" | "kids_tv" => Self {
                archetype: "kids_family".to_string(),
                size_strategy: "compact".to_string(),
                include_remux: false,
                preference_upgrade_mode: "tiebreak_only".to_string(),
                codec: "h264".to_string(),
                hdr_mode: "sdr_only".to_string(),
                block_av1: true,
                audio_mode: "stereo_safe".to_string(),
                foreign_audio_policy: "require_primary".to_string(),
                edition_preference: if key == "kids_movie" {
                    "prefer_theatrical".to_string()
                } else {
                    "any".to_string()
                },
                ..Self::default()
            },
            "tv_1080p_stream" | "tv_airnight" => Self {
                archetype: "tv_weekly".to_string(),
                size_strategy: "balanced".to_string(),
                include_remux: false,
                preference_upgrade_mode: "major_improvements".to_string(),
                codec: "smart".to_string(),
                hdr_mode: "neutral".to_string(),
                block_av1: true,
                audio_mode: "streaming_surround".to_string(),
                foreign_audio_policy: "original_with_subs".to_string(),
                ..Self::default()
            },
            "tv_daily" => Self {
                archetype: "tv_daily".to_string(),
                size_strategy: "compact".to_string(),
                include_remux: false,
                preference_upgrade_mode: "tiebreak_only".to_string(),
                codec: "any".to_string(),
                hdr_mode: "neutral".to_string(),
                block_av1: false,
                audio_mode: "any".to_string(),
                foreign_audio_policy: "original_with_subs".to_string(),
                ..Self::default()
            },
            "tv_4k_prestige" => Self {
                archetype: "tv_weekly".to_string(),
                size_strategy: "trash".to_string(),
                include_remux: false,
                preference_upgrade_mode: "major_improvements".to_string(),
                codec: "smart".to_string(),
                hdr_mode: "prefer_dv_hdr10_fallback".to_string(),
                block_av1: true,
                audio_mode: "streaming_surround".to_string(),
                foreign_audio_policy: "original_with_subs".to_string(),
                ..Self::default()
            },
            "tv_1080p_archive" => Self {
                archetype: "tv_weekly".to_string(),
                size_strategy: "trash".to_string(),
                include_remux: false,
                preference_upgrade_mode: "major_improvements".to_string(),
                codec: "smart".to_string(),
                hdr_mode: "neutral".to_string(),
                block_av1: true,
                audio_mode: "streaming_surround".to_string(),
                foreign_audio_policy: "original_with_subs".to_string(),
                ..Self::default()
            },
            _ => return Self::for_anime_preset(&key),
        };
        Some(cfg)
    }

    /// Default mode for a profile when no explicit `SimpleProfileConfig` has been saved yet.
    pub fn for_profile(source: &str, has_format_scores: bool) -> Self {
        let use_simple = source.eq_ignore_ascii_case("simple")
            || (source.eq_ignore_ascii_case("custom") && !has_format_scores);
        Self {
            enabled: use_simple,
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct BadGroupsFeed {
    /// `trash` | `dictionarry` | `both` | `custom`
    #[serde(default = "default_feed_source")]
    pub source: String,
    #[serde(default)]
    pub custom_url: Option<String>,
    #[serde(default)]
    pub groups: Vec<String>,
    #[serde(default)]
    pub last_synced_at: Option<String>,
    #[serde(default)]
    pub last_error: Option<String>,
    /// Per-URL ETag map enabling `304 Not Modified` revalidation for multi-URL feeds (`trash`/`both`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub url_etags: BTreeMap<String, String>,
}

fn default_feed_source() -> String {
    "trash".to_string()
}

impl Default for BadGroupsFeed {
    fn default() -> Self {
        Self {
            source: default_feed_source(),
            custom_url: None,
            groups: FALLBACK_BAD_GROUPS.iter().map(|s| (*s).to_string()).collect(),
            last_synced_at: None,
            last_error: None,
            url_etags: BTreeMap::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_release_name;
    use crate::quality::{SeaDexMatch, default_all_tiers};

    #[test]
    fn legacy_rc_json_deserializes_losslessly() {
        let legacy = r#"{
            "enabled": true,
            "codec": "h264",
            "language": "english_only",
            "prefer_hdr": true,
            "avoid_incompatible": false,
            "prefer_surround": true,
            "block_junk": true,
            "block_known_bad_groups": true,
            "avoid_groups": ["BAD"],
            "prefer_groups": ["GOOD"],
            "prefer_seadex": false
        }"#;
        let cfg: SimpleProfileConfig = serde_json::from_str(legacy).unwrap();
        assert_eq!(cfg.size_strategy, "inherit");
        assert_eq!(cfg.preference_upgrade_mode, "tiebreak_only");
        assert_eq!(cfg.codec, "h264");
        assert_eq!(cfg.hdr_mode, "prefer_any_hdr");
        assert!(!cfg.block_av1);
        assert_eq!(cfg.audio_mode, "streaming_surround");
        assert_eq!(cfg.primary_language, "English");
        assert_eq!(cfg.foreign_audio_policy, "require_primary");
        assert_eq!(cfg.avoid_groups, vec!["BAD"]);
        assert_eq!(cfg.prefer_groups, vec!["GOOD"]);
    }

    #[test]
    fn movie_stage_groups_accept_plural_movies_and_keep_hdtv_1080p_above_720p() {
        assert_eq!(
            simple_stage_group_for_tier("movies", "WEBDL-720p"),
            Some("720p HD")
        );
        assert_eq!(simple_stage_group_for_tier("movie", "HDTV-720p"), None);
        assert_eq!(
            simple_stage_group_for_tier("series", "HDTV-720p"),
            Some("SD / HDTV")
        );

        let mut tiers = default_all_tiers(true);
        apply_simple_stage_groups("movie", &mut tiers);
        let r_1080 = crate::quality::effective_quality_rank(&tiers, "HDTV-1080p").unwrap();
        let r_720 = crate::quality::effective_quality_rank(&tiers, "HDTV-720p").unwrap();
        assert!(
            r_1080 < r_720,
            "HDTV-1080p ({r_1080}) must outrank HDTV-720p ({r_720}) in Movie Simple Profiles"
        );
    }

    #[test]
    fn surround_junk_av1_and_anime_raw_rules_evaluate_accurately() {
        let cfg = SimpleProfileConfig {
            audio_mode: "streaming_surround".to_string(),
            ..SimpleProfileConfig::default()
        };

        for sample in [
            "Movie.2024.2160p.BluRay.DTS:X.7.1.x265-GRP",
            "Movie.2024.2160p.BluRay.DTS-X.x265-GRP",
            "Movie.2024.2160p.WEB-DL.DDP5.1.4.x265-GRP",
        ] {
            let parsed = parse_release_name(sample);
            let (_, matched, _) = evaluate_simple_rules(sample, &parsed, &cfg, &[], None, None);
            assert!(
                matched.iter().any(|m| m.id == "simple:surround"),
                "expected surround match for {sample}"
            );
        }

        let mut probed_dtsx = parse_release_name("Movie.2024.1080p.BluRay.x265-GRP");
        probed_dtsx.audio_codec = Some("DTS-X".to_string());
        let (_, m_probed, _) = evaluate_simple_rules(
            "Movie.2024.1080p.BluRay.x265-GRP",
            &probed_dtsx,
            &cfg,
            &[],
            None,
            None,
        );
        assert!(m_probed.iter().any(|m| m.id == "simple:surround"));

        for av1_sample in [
            "Show.01.[AV1].1080p.mkv",
            "Movie.2024.(AV1).1080p.mkv",
            "Movie_2024_AV1_1080p.mkv",
        ] {
            let parsed = parse_release_name(av1_sample);
            let (_, _, rej) = evaluate_simple_rules(av1_sample, &parsed, &cfg, &[], None, None);
            assert!(!rej.is_empty(), "expected AV1 rejection for {av1_sample}");
        }

        let ddp20 = parse_release_name("Movie.2024.1080p.WEB-DL.DDP2.0.x264-GRP");
        let (_, m_ddp20, _) = evaluate_simple_rules(
            "Movie.2024.1080p.WEB-DL.DDP2.0.x264-GRP",
            &ddp20,
            &cfg,
            &[],
            None,
            None,
        );
        assert!(
            !m_ddp20.iter().any(|m| m.id == "simple:surround"),
            "DDP 2.0 stereo must not receive surround bonus"
        );

        let junk = parse_release_name("Movie.2024.1080p.WEB-DL.3D-SBS.HARDSUB-GRP");
        let (_, _, rej) = evaluate_simple_rules(
            "Movie.2024.1080p.WEB-DL.3D-SBS.HARDSUB-GRP",
            &junk,
            &cfg,
            &[],
            None,
            None,
        );
        assert!(!rej.is_empty());

        let anime_cfg = SimpleProfileConfig::for_anime_preset("subbed_fast").unwrap();
        let erai_dot = parse_release_name("[Erai.raws] Frieren - 01 [1080p].mkv");
        let (_, _, rej_dot) = evaluate_simple_rules(
            "[Erai.raws] Frieren - 01 [1080p].mkv",
            &erai_dot,
            &anime_cfg,
            &[],
            None,
            None,
        );
        assert!(rej_dot.is_empty(), "[Erai.raws] must not be blocked as raw");

        let erai_raw = parse_release_name("[Erai-raws] Frieren - 01 [1080p][RAW].mkv");
        let (_, _, rej_raw) = evaluate_simple_rules(
            "[Erai-raws] Frieren - 01 [1080p][RAW].mkv",
            &erai_raw,
            &anime_cfg,
            &[],
            None,
            None,
        );
        assert!(!rej_raw.is_empty(), "[Erai-raws] ... [RAW] must be blocked");
    }

    #[test]
    fn original_language_rule_matches_regional_variants_and_blocks_third_lang_dubs() {
        let cfg = SimpleProfileConfig {
            foreign_audio_policy: "original_with_subs".to_string(),
            ..SimpleProfileConfig::default()
        };
        let parsed = parse_release_name("Cidade.2024.1080p.WEB-DL.PTBR.DDP5.1-GRP");
        let (score, matched, rej) = evaluate_simple_rules(
            "Cidade.2024.1080p.WEB-DL.PTBR.DDP5.1-GRP",
            &parsed,
            &cfg,
            &[],
            Some("pt"),
            None,
        );
        assert!(rej.is_empty());
        assert!(score >= 150);
        assert!(matched.iter().any(|m| m.id == "simple:original_lang"));

        // Squid Game (Korean): accepts Korean WEB-DL, blocks Russian dub!
        let ko = parse_release_name("Squid.Game.S02E01.KOREAN.1080p.NF.WEB-DL.DDP5.1.H.264-FLUX");
        let (_, _, rej_ko) = evaluate_simple_rules(
            "Squid.Game.S02E01.KOREAN.1080p.NF.WEB-DL.DDP5.1.H.264-FLUX",
            &ko,
            &cfg,
            &[],
            Some("ko"),
            None,
        );
        assert!(rej_ko.is_empty(), "Korean original Squid Game must be accepted");

        let ru = parse_release_name("Squid.Game.S02E01.RUSSIAN.DUBBED.1080p.NF.WEB-DL.DDP5.1.H.264-GRP");
        let (_, _, rej_ru) = evaluate_simple_rules(
            "Squid.Game.S02E01.RUSSIAN.DUBBED.1080p.NF.WEB-DL.DDP5.1.H.264-GRP",
            &ru,
            &cfg,
            &[],
            Some("ko"),
            None,
        );
        assert!(!rej_ru.is_empty(), "3rd-language Russian dub of Squid Game must be blocked");

        // Dune (English): blocks French-only dub!
        let fr = parse_release_name("Dune.Part.Two.2024.FRENCH.DUBBED.1080p.WEB-DL.DDP5.1.H.264-GRP");
        let (_, _, rej_fr) = evaluate_simple_rules(
            "Dune.Part.Two.2024.FRENCH.DUBBED.1080p.WEB-DL.DDP5.1.H.264-GRP",
            &fr,
            &cfg,
            &[],
            Some("en"),
            None,
        );
        assert!(!rej_fr.is_empty(), "French-only dub of English film must be blocked");
    }

    #[test]
    fn anime_dual_audio_and_dub_only_presets_behave_accurately() {
        let dual_cfg = SimpleProfileConfig::for_anime_preset("dual_audio").unwrap();

        let subbed_best = SeaDexMatch {
            is_best: true,
            dual_audio: false,
            release_group: Some("SCY".to_string()),
            matched_by: "group".to_string(),
            notes: None,
        };
        let p_sub = parse_release_name("[SCY] Frieren - 01 [1080p BluRay].mkv");
        let (sub_score, _, _) = evaluate_simple_rules(
            "[SCY] Frieren - 01 [1080p BluRay].mkv",
            &p_sub,
            &dual_cfg,
            &[],
            Some("ja"),
            Some(&subbed_best),
        );

        let dual_best = SeaDexMatch {
            is_best: true,
            dual_audio: true,
            release_group: Some("Judas".to_string()),
            matched_by: "group".to_string(),
            notes: None,
        };
        let p_dual = parse_release_name("[Judas] Frieren - 01 [1080p BluRay].mkv");
        let (dual_score, _, _) = evaluate_simple_rules(
            "[Judas] Frieren - 01 [1080p BluRay].mkv",
            &p_dual,
            &dual_cfg,
            &[],
            Some("ja"),
            Some(&dual_best),
        );

        assert!(sub_score < 2000, "subbed-only SeaDex Best must not outscore Dual Audio ({sub_score})");
        assert!(dual_score >= 5000, "SeaDex dual_audio=true must award both Dual Audio and SeaDex Best ({dual_score})");

        let dub_cfg = SimpleProfileConfig::for_anime_preset("dub_only").unwrap();
        let jp_only = parse_release_name("[SubsPlease] Frieren - 01 (1080p) [ABC12345].mkv");
        let (_, _, rej_jp) = evaluate_simple_rules(
            "[SubsPlease] Frieren - 01 (1080p) [ABC12345].mkv",
            &jp_only,
            &dub_cfg,
            &[],
            Some("ja"),
            None,
        );
        assert!(!rej_jp.is_empty(), "dub_only must reject JP-only simulcasts");

        let subbed_fast = SimpleProfileConfig::for_anime_preset("subbed_fast").unwrap();
        let dub_only_rel = parse_release_name("[Group] Frieren - 01 [1080p ENGLISH DUB].mkv");
        let (_, _, rej_dub) = evaluate_simple_rules(
            "[Group] Frieren - 01 [1080p ENGLISH DUB].mkv",
            &dub_only_rel,
            &subbed_fast,
            &[],
            Some("ja"),
            None,
        );
        assert!(!rej_dub.is_empty(), "subbed_fast must reject single-language dub-only releases");
    }

    #[test]
    fn archival_bd_honors_unchecked_prefer_seadex() {
        let mut archival_cfg = SimpleProfileConfig::for_anime_preset("archival_bd").unwrap();
        archival_cfg.prefer_seadex = false;

        let seadex_best = SeaDexMatch {
            is_best: true,
            dual_audio: false,
            release_group: Some("SCY".to_string()),
            matched_by: "group".to_string(),
            notes: None,
        };
        let parsed = parse_release_name("[SCY] Frieren - 01 [1080p BluRay 10bit FLAC].mkv");
        let (score, matched, rejections) = evaluate_simple_rules(
            "[SCY] Frieren - 01 [1080p BluRay 10bit FLAC].mkv",
            &parsed,
            &archival_cfg,
            &[],
            Some("ja"),
            Some(&seadex_best),
        );
        assert!(rejections.is_empty());
        assert!(!matched.iter().any(|m| m.id.starts_with("simple:seadex_")));
        assert!(score < 1000);
    }

    #[test]
    fn embedded_simple_catalog_v2_parses_with_contiguous_daily_fast_hd() {
        let cat = simple_catalog();
        assert_eq!(cat.version, 2);
        let m720 = cat.movie_stages.iter().find(|s| s.id == "720p").unwrap();
        assert!(!m720.tiers.iter().any(|t| t.eq_ignore_ascii_case("HDTV-720p")));
        assert_eq!(cat.anime_presets.len(), 4);
        assert_eq!(cat.size_strategies.len(), 4);
        for strat in &cat.size_strategies {
            assert_eq!(strat.tiers.len(), 17);
            assert_eq!(strat.tiers_by_scope.movie.len(), 17);
            assert_eq!(strat.tiers_by_scope.tv_weekly.len(), 17);
            assert_eq!(strat.tiers_by_scope.tv_daily.len(), 17);
            assert_eq!(strat.tiers_by_scope.anime.len(), 17);
        }
        let fast_hd = cat
            .daily_tv_stages
            .iter()
            .find(|s| s.id == "fast_hd")
            .expect("daily_tv_stages must define fast_hd");
        assert!(fast_hd.tiers.iter().any(|t| t == "Bluray-720p"));
        assert!(cat.supported_languages.len() >= 50);
    }

    #[test]
    fn effective_profile_for_target_language_overrides_simple_and_advanced() {
        let mk = |lang: &str| QualityProfile {
            id: crate::QualityProfileId::new(1),
            name: "Adv".to_string(),
            media_type: "movie".to_string(),
            language: lang.to_string(),
            upgrade_allowed: true,
            cutoff_quality: "Bluray-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: Vec::new(),
            format_scores: std::collections::BTreeMap::new(),
            source: "custom".to_string(),
            external_id: None,
            simple_config: None,
        };
        let jp = mk("Japanese");
        assert_eq!(
            effective_profile_for_target_language(&jp, Some("French")).language,
            "French"
        );
        let any_p = mk("any");
        assert_eq!(
            effective_profile_for_target_language(&any_p, Some("French")).language,
            "any"
        );

        let mut simple_p = mk("any");
        simple_p.source = "simple".to_string();
        simple_p.simple_config = Some(SimpleProfileConfig {
            primary_language: "English".to_string(),
            foreign_audio_policy: "original_with_subs".to_string(),
            ..SimpleProfileConfig::default()
        });
        let adjusted = effective_profile_for_target_language(&simple_p, Some("fr"));
        let sc = adjusted.simple_config.as_ref().unwrap();
        assert_eq!(sc.primary_language, "French");
        assert_eq!(sc.foreign_audio_policy, "prefer_dub");
    }

    #[test]
    fn non_english_household_accepts_untagged_native_and_require_primary_blocks_eng_sub_spoofing() {
        // 1. French household (`original_with_subs`) accepts untagged native French release,
        //    awards +150 original_lang, and blocks unrelated 3rd-language Spanish dub.
        let fr_orig_cfg = SimpleProfileConfig {
            primary_language: "French".to_string(),
            foreign_audio_policy: "original_with_subs".to_string(),
            ..SimpleProfileConfig::default()
        };
        let untagged_fr = "Anatomie.d.une.chute.2023.1080p.BluRay.x264-GRP";
        let p_untagged_fr = parse_release_name(untagged_fr);
        let (_, matched_fr, rej_fr) = evaluate_simple_rules(
            untagged_fr,
            &p_untagged_fr,
            &fr_orig_cfg,
            &[],
            Some("fr"),
            None,
        );
        assert!(
            rej_fr.is_empty(),
            "French household must accept untagged native French release: {rej_fr:?}"
        );
        assert!(
            matched_fr.iter().any(|m| m.id == "simple:primary_lang"),
            "Untagged native French release in a French household must get French Audio credit: {matched_fr:?}"
        );

        let es_dub = "Anatomie.d.une.chute.2023.SPANISH.DUBBED.1080p.WEB-DL.H.264-GRP";
        let p_es_dub = parse_release_name(es_dub);
        let (_, _, rej_es) = evaluate_simple_rules(
            es_dub,
            &p_es_dub,
            &fr_orig_cfg,
            &[],
            Some("fr"),
            None,
        );
        assert!(
            !rej_es.is_empty(),
            "French household must block unrelated Spanish dub of French title"
        );

        // 2. French `require_primary` accepts untagged native French release, rejects untagged English.
        let fr_req_cfg = SimpleProfileConfig {
            primary_language: "French".to_string(),
            foreign_audio_policy: "require_primary".to_string(),
            ..SimpleProfileConfig::default()
        };
        let (_, _, rej_fr_req) = evaluate_simple_rules(
            untagged_fr,
            &p_untagged_fr,
            &fr_req_cfg,
            &[],
            Some("fr"),
            None,
        );
        assert!(
            rej_fr_req.is_empty(),
            "French require_primary must accept untagged native French release: {rej_fr_req:?}"
        );
        let untagged_en = "Toy.Story.1995.1080p.BluRay.x264-GRP";
        let p_untagged_en = parse_release_name(untagged_en);
        let (_, _, rej_en_on_fr) = evaluate_simple_rules(
            untagged_en,
            &p_untagged_en,
            &fr_req_cfg,
            &[],
            Some("en"),
            None,
        );
        assert!(
            !rej_en_on_fr.is_empty(),
            "French require_primary must reject untagged English-only release"
        );

        // 3. English `require_primary` blocks `[ENG SUB]` / `ENGLISH.SUBS` spoofing on foreign media
        //    while accepting real `ENGLISH.DUBBED` and `MULTi` releases.
        let en_req_cfg = SimpleProfileConfig {
            primary_language: "English".to_string(),
            foreign_audio_policy: "require_primary".to_string(),
            ..SimpleProfileConfig::default()
        };
        for spoof in [
            "[Group] Parasite.2019.1080p.BluRay.x264 [ENG SUB]",
            "Parasite.2019.KOREAN.ENGLISH.SUBS.1080p.WEB-DL.H.264-GRP",
        ] {
            let p = parse_release_name(spoof);
            let (_, _, rej) =
                evaluate_simple_rules(spoof, &p, &en_req_cfg, &[], Some("ko"), None);
            assert!(
                !rej.is_empty(),
                "require_primary must reject subtitle-only tag `{spoof}`"
            );
        }
        for valid in [
            "Parasite.2019.ENGLISH.DUBBED.1080p.WEB-DL.H.264-GRP",
            "Parasite.2019.MULTi.1080p.BluRay.x264-GRP",
        ] {
            let p = parse_release_name(valid);
            let (_, _, rej) =
                evaluate_simple_rules(valid, &p, &en_req_cfg, &[], Some("ko"), None);
            assert!(
                rej.is_empty(),
                "require_primary must accept dubbed/multi release `{valid}`: {rej:?}"
            );
        }
    }
}
