//! Simple Lifecycle Mode configuration, target-language adjustment, stage grouping, and re-exports.
//!
//! Owns `SimpleProfileConfig`, `AnimeSimplePreset`, `BadGroupsFeed`, `apply_simple_stage_groups`,
//! `effective_profile_for_target_language`, and submodules `catalog` and `rules`. Does *not* own
//! advanced custom formats (`conditions.rs`) or live feed fetching (`marquee-integrations`).
//! Invariant: embedded `simple_catalog.json` is the single source of truth for Rust and UI.

mod catalog;
mod rules;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::{QualityProfile, QualityTierConfig};

pub use self::catalog::{
    FALLBACK_BAD_GROUPS, SimpleAnimePresetDef, SimpleCatalog, SimpleQuickFillTemplate,
    SimpleSizeStrategyDef, SimpleStageDef, SimpleStarterPreset, anime_simple_presets,
    simple_catalog,
};
pub use self::rules::{evaluate_simple_rules, evaluate_simple_rules_with_bonuses};

/// Canonical Quality Group assignment for Simple Lifecycle Mode profiles.
pub fn simple_stage_group_for_tier(media_type: &str, tier_name: &str) -> Option<&'static str> {
    let is_tv = matches!(
        media_type.trim().to_ascii_lowercase().as_str(),
        "series" | "tv" | "anime"
    );
    let needle = tier_name.trim();
    if needle.is_empty() {
        return None;
    }

    let cat = simple_catalog();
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

/// Apply canonical Simple Lifecycle Mode stage groups to a list of quality tiers and
/// ensure sibling tiers within any enabled Simple stage are all marked `allowed`.
pub fn apply_simple_stage_groups(media_type: &str, qualities: &mut [QualityTierConfig]) {
    for tier in qualities.iter_mut() {
        tier.group = simple_stage_group_for_tier(media_type, &tier.name).map(str::to_string);
    }

    let allowed_groups: Vec<String> = qualities
        .iter()
        .filter(|t| t.allowed)
        .filter_map(|t| t.group.as_deref())
        .map(str::to_ascii_lowercase)
        .collect();

    if !allowed_groups.is_empty() {
        for tier in qualities.iter_mut() {
            if let Some(ref g) = tier.group
                && allowed_groups.iter().any(|ag| ag == &g.to_ascii_lowercase())
            {
                tier.allowed = true;
            }
        }
    }
}

/// Plain-English profile preferences used when a QualityProfile runs in Simple Lifecycle Mode
/// (bypassing external TRaSH/Profilarr Custom Format score math).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct SimpleProfileConfig {
    /// When `true`, Simple Lifecycle Mode drives scoring and ignores external CF scores.
    /// When `false`, the full TRaSH Guides / Profilarr Custom Format scoring engine runs.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// `any` | `h264` | `h265` | `h264_only`
    #[serde(default = "default_codec")]
    pub codec: String,
    /// `english_prefer` | `english_only` | `original` | `any`
    #[serde(default = "default_language")]
    pub language: String,
    #[serde(default = "default_true")]
    pub prefer_hdr: bool,
    /// Block AV1 and Dolby Vision without HDR10 fallback (prevents playback/tint issues).
    #[serde(default = "default_true")]
    pub avoid_incompatible: bool,
    #[serde(default)]
    pub prefer_surround: bool,
    #[serde(default = "default_true")]
    pub block_junk: bool,
    #[serde(default = "default_true")]
    pub block_known_bad_groups: bool,
    #[serde(default)]
    pub avoid_groups: Vec<String>,
    #[serde(default)]
    pub prefer_groups: Vec<String>,
    /// Optional curated anime preset: `"subbed_fast"` | `"dual_audio"` | `"archival_bd"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anime_preset: Option<String>,
    /// Boost SeaDex-verified Best (+3000) / Alt (+1500) releases when AniList ID is linked.
    #[serde(default)]
    pub prefer_seadex: bool,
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
    if lang.eq_ignore_ascii_case("English") {
        return std::borrow::Cow::Borrowed(profile);
    }
    if matches!(
        cfg.language.to_ascii_lowercase().as_str(),
        "english_only" | "english_prefer"
    ) {
        let mut cloned = profile.clone();
        if let Some(ref mut sc) = cloned.simple_config {
            sc.language = "any".to_string();
        }
        return std::borrow::Cow::Owned(cloned);
    }
    std::borrow::Cow::Borrowed(profile)
}

fn default_true() -> bool {
    true
}

fn default_codec() -> String {
    "any".to_string()
}

fn default_language() -> String {
    "english_prefer".to_string()
}

impl Default for SimpleProfileConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            codec: default_codec(),
            language: default_language(),
            prefer_hdr: true,
            avoid_incompatible: true,
            prefer_surround: false,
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
            prefer_surround: true,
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

        // Probed DTS-X without channels still triggers surround bonus.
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

        // Bracketed/parenthesized/underscored AV1 tags are blocked by `avoid_incompatible`.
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
    fn original_language_rule_matches_regional_variants() {
        let cfg = SimpleProfileConfig {
            language: "original".to_string(),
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
    }

    #[test]
    fn anime_dual_audio_preset_honors_seadex_dual_audio_and_blocks_subbed_only_hijack() {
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
            None,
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
            None,
            Some(&dual_best),
        );

        assert!(
            sub_score < 2000,
            "subbed-only SeaDex Best must not outscore Dual Audio ({sub_score})"
        );
        assert!(
            dual_score >= 5000,
            "SeaDex dual_audio=true must award both Dual Audio and SeaDex Best ({dual_score})"
        );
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
            None,
            Some(&seadex_best),
        );
        assert!(rejections.is_empty());
        assert!(
            !matched.iter().any(|m| m.id.starts_with("simple:seadex_")),
            "archival_bd with prefer_seadex=false must not award SeaDex bonus"
        );
        assert!(score < 1000, "unexpected SeaDex boost: {score}");
    }

    #[test]
    fn block_junk_allows_title_3d_and_blocks_post_title_metadata_junk() {
        let cfg = SimpleProfileConfig::default();

        for safe in [
            "Step.Up.3D.2010.1080p.BluRay.x264-GRP",
            "Dredd.3D.2012.1080p.BluRay.x264-GRP",
            "HC.2024.1080p.WEB-DL.x264-GRP",
            "The.ISO.2024.1080p.BluRay.x264-GRP",
        ] {
            let parsed = parse_release_name(safe);
            let (_, _, rej) = evaluate_simple_rules(safe, &parsed, &cfg, &[], None, None);
            assert!(rej.is_empty(), "title '{safe}' must not be blocked: {rej:?}");
        }

        for blocked in [
            "Avatar.2009.1080p.3D.HSBS.BluRay.x264-GRP",
            "Avatar.2009.1080p.3D.BluRay.x264-GRP",
            "Movie.2024.1080p.HC.WEBRip.x264-GRP",
            "Movie.2024.1080p.HOU.BluRay.x264-GRP",
            "Movie.2024.1080p.BluRay.ISO-GRP",
            "Movie.2024.1080p.BluRay.SAMPLE-GRP",
        ] {
            let parsed = parse_release_name(blocked);
            let (_, _, rej) = evaluate_simple_rules(blocked, &parsed, &cfg, &[], None, None);
            assert!(!rej.is_empty(), "junk release '{blocked}' must be blocked");
        }
    }

    #[test]
    fn anime_raw_allows_trailing_erai_and_tsundere_and_title_raw_while_blocking_true_raws() {
        let anime_cfg = SimpleProfileConfig::for_anime_preset("subbed_fast").unwrap();

        for safe in [
            "[Erai-raws] Frieren - 01 [1080p].mkv",
            "Frieren - 01 [1080p][Erai-raws].mkv",
            "Frieren.S01E01.1080p.WEB-DL.AAC2.0.H.264-Erai-raws.mkv",
            "Frieren - 01 [1080p][Tsundere-Raws].mkv",
            "Frieren.S01E01.1080p.WEB-DL-Tsundere-Raws.mkv",
            "[SubsPlease] Raw Hero - 01 (1080p) [12345678].mkv",
        ] {
            let parsed = parse_release_name(safe);
            let (_, _, rej) = evaluate_simple_rules(safe, &parsed, &anime_cfg, &[], None, None);
            assert!(
                rej.is_empty(),
                "anime release '{safe}' must not be blocked: {rej:?}"
            );
        }

        for blocked in [
            "[Erai-raws] Frieren - 01 [1080p][RAW].mkv",
            "[Erai-raws] Frieren - 01 (1080p) (RAW).mkv",
            "[Leopard-Raws] Frieren - 01 (MX 1280x720 x264 AAC).mp4",
            "Frieren.S01E01.1080p.WEB-DL.NOSUB-GRP.mkv",
            "[Group] Frieren - 01 [1080p][NO SUB].mkv",
            "Frieren.S01E01.1080p.WEB-DL.RAW-GRP.mkv",
        ] {
            let parsed = parse_release_name(blocked);
            let (_, _, rej) = evaluate_simple_rules(blocked, &parsed, &anime_cfg, &[], None, None);
            assert!(
                !rej.is_empty(),
                "raw anime release '{blocked}' must be blocked"
            );
        }
    }

    #[test]
    fn embedded_simple_catalog_parses_and_fixes_movie_720p_drift() {
        let cat = simple_catalog();
        assert_eq!(cat.version, 1);
        let m720 = cat.movie_stages.iter().find(|s| s.id == "720p").unwrap();
        assert!(
            !m720.tiers.iter().any(|t| t.eq_ignore_ascii_case("HDTV-720p")),
            "Movie 720p HD stage must not contain HDTV-720p"
        );
        assert_eq!(cat.anime_presets.len(), 3);
        assert_eq!(cat.size_strategies.len(), 4);
        for strat in &cat.size_strategies {
            assert_eq!(
                strat.tiers.len(),
                16,
                "size strategy '{}' must include all 16 tiers",
                strat.key
            );
        }
    }

    #[test]
    fn effective_profile_for_target_language_overrides_advanced_profile_language() {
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
        assert_eq!(
            effective_profile_for_target_language(&jp, Some("English")).language,
            "English"
        );
        assert_eq!(
            effective_profile_for_target_language(&jp, None).language,
            "Japanese"
        );
        let any_p = mk("any");
        assert_eq!(
            effective_profile_for_target_language(&any_p, Some("French")).language,
            "any"
        );
        let orig_p = mk("original");
        assert_eq!(
            effective_profile_for_target_language(&orig_p, Some("French")).language,
            "original"
        );
    }
}
