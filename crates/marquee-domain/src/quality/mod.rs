//! Pure release quality resolution, custom-format compilation, scoring, simulation, and upgrade engine.
//!
//! Owns and re-exports `categories`, `compiled`, `conditions`, `release_profiles`, `resolution`,
//! `scorer`, `simple`, `simulator`, `summary`, `types`, and `upgrade`. Does *not* own database
//! persistence (`marquee-core::quality`) or guide fetching (`marquee-integrations::quality_sync`).
//! Invariant: 100% pure, deterministic evaluation with zero DB, network, or async dependencies.

pub mod categories;
pub mod compiled;
pub mod conditions;
pub mod release_profiles;
pub mod resolution;
pub mod scorer;
pub mod simple;
pub mod simulator;
pub mod summary;
pub mod types;
pub mod upgrade;

pub use categories::{categorize_custom_format, quality_display_label};
pub use compiled::CompiledRuleset;
pub use release_profiles::{
    ReleaseProfileRule, evaluate_release_profiles, evaluate_release_profiles_for_media_type,
};
pub use resolution::{normalize_external_quality, resolve_quality_name};
pub use upgrade::is_upgrade_with_policy;
pub use scorer::{
    MatchedFormat, ProfileMatchFile, ReleaseEvaluation, ScoreContext, UpgradeDecision, is_upgrade,
    matches_custom_format, matches_custom_format_with_context, merge_probed_audio_languages,
    normalize_language_code_or_name, release_matches_profile_language,
    score_parsed_release_with_context, score_release, score_release_with_bad_groups,
    score_release_with_context, select_best_matching_simple_profile,
};
pub use simple::{
    AnimeSimplePreset, BadGroupsFeed, COMPACT_SAFE_ENCODER_GROUPS, FALLBACK_BAD_GROUPS,
    SimpleProfileConfig, anime_simple_presets, apply_simple_stage_groups,
    apply_simple_stage_groups_for_profile, derive_default_label_from_profile_name,
    effective_profile_for_target_language, evaluate_simple_rules,
    evaluate_simple_rules_with_context, is_compact_safe_group_exempt, is_remux_tier,
    simple_stage_group_for_profile, simple_stage_group_for_tier,
};
pub use simulator::{
    SimulatedJourneyStep, SimulatedReleaseVerdict, SimulationResponse, simulate_profile,
    simulate_profile_with_bad_groups, simulate_profile_with_ruleset,
    simulate_profile_with_scenario,
};
pub use summary::{ProfileOutcomeSummary, build_profile_summary};
pub use types::{
    CANONICAL_QUALITIES, CustomFormat, FormatCondition, GlobalSizeLimits, QualityProfile,
    QualityTierConfig, SeaDexMatch, TierSizeLimit, default_all_tiers,
    effective_cutoff_quality_name, effective_cutoff_rank, effective_quality_rank,
    effective_tier_rank, highest_allowed_quality_name, is_cutoff_allowed, preset_size_limits,
    preset_size_limits_for_media_type, preset_size_limits_for_scope,
};

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use crate::QualityProfileId;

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
            language: "any".to_string(),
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
        let base = QualityProfile {
            id: QualityProfileId::new(101),
            name: "TRaSH Seeded Simple".to_string(),
            media_type: "movie".to_string(),
            language: "any".to_string(),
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
        assert!(!is_upgrade(&sdr, &hdr, &base).should_upgrade);
        assert!(!is_upgrade(&hdr, &hdr, &base).should_upgrade);

        let dual_cfg = SimpleProfileConfig::for_anime_preset("dual_audio").unwrap();
        let anime_prof = QualityProfile {
            cutoff_quality: "Bluray-1080p".to_string(),
            simple_config: Some(dual_cfg.clone()),
            ..base.clone()
        };
        assert_eq!(anime_prof.effective_cutoff_format_score(), 5000);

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
    fn resolve_quality_name_handles_resolutionless_576p_720p_remux_and_case_insensitivity() {
        let webrip = crate::parser::parse_release_name("Show.S01E01.WEBRip.x264-GRP");
        assert_eq!(resolve_quality_name(&webrip), "WEBRip-1080p");

        let hdtv = crate::parser::parse_release_name("Show.S01E01.HDTV.x264-GRP");
        assert_eq!(resolve_quality_name(&hdtv), "HDTV-720p");

        // 576p DVD remux -> SD, not Remux-1080p
        let dvd_remux = crate::parser::ParsedRelease {
            resolution: Some("576p".to_string()),
            quality_source: Some("BluRay".to_string()),
            quality_modifier: Some("REMUX".to_string()),
            ..Default::default()
        };
        assert_eq!(resolve_quality_name(&dvd_remux), "SD");

        // 720p REMUX -> Bluray-720p, not Remux-1080p
        let r720 = crate::parser::ParsedRelease {
            resolution: Some("720p".to_string()),
            quality_source: Some("bluray".to_string()),
            quality_modifier: Some("REMUX".to_string()),
            ..Default::default()
        };
        assert_eq!(resolve_quality_name(&r720), "Bluray-720p");

        // Case-insensitive source & resolution
        let mixed = crate::parser::ParsedRelease {
            resolution: Some("2160P".to_string()),
            quality_source: Some("web-dl".to_string()),
            ..Default::default()
        };
        assert_eq!(resolve_quality_name(&mixed), "WEBDL-2160p");
    }

    #[test]
    fn simple_stage_groups_prevent_webrip_cutoff_churn_and_preserve_hdtv_order() {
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
            language: "any".to_string(),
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

        assert_eq!(webrip.quality, "WEBRip-1080p");
        assert_eq!(webdl.quality, "WEBDL-1080p");
        assert_eq!(webrip.quality_rank, webdl.quality_rank);
        assert_eq!(
            webrip.quality_rank,
            effective_quality_rank(&profile.qualities, &profile.cutoff_quality)
        );
        assert!(webdl.custom_format_score > webrip.custom_format_score);
        assert!(!is_upgrade(&webrip, &webdl, &profile).should_upgrade);

        // Movie 4K Bluray -> 4K Remux must remain distinct upgrade stages
        assert_ne!(
            effective_quality_rank(&qualities, "Bluray-2160p"),
            effective_quality_rank(&qualities, "Remux-2160p")
        );
        // Movie 720p HD stays contiguous (Bluray/WEBDL/WEBRip-720p), and HDTV-1080p strictly outranks HDTV-720p
        assert_eq!(
            effective_quality_rank(&qualities, "Bluray-720p"),
            effective_quality_rank(&qualities, "WEBDL-720p")
        );
        assert_eq!(
            effective_quality_rank(&qualities, "WEBRip-720p"),
            effective_quality_rank(&qualities, "WEBDL-720p")
        );
        assert!(
            effective_quality_rank(&qualities, "HDTV-1080p")
                < effective_quality_rank(&qualities, "HDTV-720p")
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

    #[test]
    fn effective_cutoff_helpers_heal_disallowed_tier_and_respect_group_siblings() {
        let mut tiers = default_all_tiers(false);
        for t in &mut tiers {
            if matches!(t.name.as_str(), "WEBDL-1080p" | "WEBRip-1080p") {
                t.allowed = true;
            }
        }
        apply_simple_stage_groups("movie", &mut tiers);

        // Stale disallowed Bluray-1080p cutoff self-heals to highest allowed tier (WEBDL-1080p)
        assert!(!is_cutoff_allowed(&tiers, "Bluray-1080p"));
        assert_eq!(highest_allowed_quality_name(&tiers), Some("WEBDL-1080p"));
        assert_eq!(
            effective_cutoff_quality_name(&tiers, "Bluray-1080p"),
            Some("WEBDL-1080p")
        );
        assert_eq!(
            effective_cutoff_rank(&tiers, "Bluray-1080p"),
            effective_quality_rank(&tiers, "WEBDL-1080p")
        );

        // Group cutoff works when at least one member is allowed
        assert!(is_cutoff_allowed(&tiers, "WEB 1080p"));
        assert!(!is_cutoff_allowed(&tiers, "Bluray 1080p"));

        // If Bluray-1080p is allowed AND WEBRip-1080p is allowed (WEBDL-1080p unchecked),
        // cutoff_quality="WEBDL-1080p" prefers its allowed sibling "WEBRip-1080p" over jumping to Bluray-1080p
        for t in &mut tiers {
            if t.name == "Bluray-1080p" {
                t.allowed = true;
            }
            if t.name == "WEBDL-1080p" {
                t.allowed = false;
            }
        }
        assert!(!is_cutoff_allowed(&tiers, "WEBDL-1080p"));
        assert_eq!(
            effective_cutoff_quality_name(&tiers, "WEBDL-1080p"),
            Some("WEBRip-1080p")
        );

        // All tiers disabled -> None
        let none_allowed = default_all_tiers(false);
        assert!(!is_cutoff_allowed(&none_allowed, "WEBDL-1080p"));
        assert_eq!(effective_cutoff_quality_name(&none_allowed, "WEBDL-1080p"), None);
        assert_eq!(effective_cutoff_rank(&none_allowed, "WEBDL-1080p"), None);
    }
}
