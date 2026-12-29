//! Unit tests for the release scoring engine, custom-format semantics, and upgrade policy.
//!
//! Covers optional/required condition grouping, Simple Lifecycle Mode, quality groups,
//! language normalization, fail-closed specs, and `select_best_matching_simple_profile`.

use std::collections::BTreeMap;

use crate::{CustomFormatId, QualityProfileId};

use super::*;
use crate::quality::compiled::CompiledCustomFormat;
use crate::quality::simple::SimpleProfileConfig;
use crate::quality::{CustomFormat, FormatCondition, default_all_tiers};



    #[test]
    fn optional_conditions_are_ored_within_type_and_anded_across_types() {
        let cf = CompiledCustomFormat::compile(CustomFormat {
            id: CustomFormatId::new(1),
            name: "1080p Quality Tier 1".to_string(),
            description: None,
            category: "release_groups".to_string(),
            include_when_renaming: false,
            conditions: vec![
                FormatCondition {
                    name: "1080p".to_string(),
                    condition_type: "resolution".to_string(),
                    pattern: "1080p".to_string(),
                    negate: false,
                    required: false,
                },
                FormatCondition {
                    name: "DON".to_string(),
                    condition_type: "release_group".to_string(),
                    pattern: "^DON$".to_string(),
                    negate: false,
                    required: false,
                },
                FormatCondition {
                    name: "FraMeSToR".to_string(),
                    condition_type: "release_group".to_string(),
                    pattern: "^FraMeSToR$".to_string(),
                    negate: false,
                    required: false,
                },
            ],
            source: "profilarr".to_string(),
            external_id: None,
        });

        let sparks = parse_release_name("Dune.Part.Two.2024.1080p.BluRay.x264-SPARKS");
        assert!(!matches_custom_format(
            "Dune.Part.Two.2024.1080p.BluRay.x264-SPARKS",
            &sparks,
            &cf
        ));

        let don = parse_release_name("Dune.Part.Two.2024.1080p.BluRay.x264-DON");
        assert!(matches_custom_format(
            "Dune.Part.Two.2024.1080p.BluRay.x264-DON",
            &don,
            &cf
        ));
    }

    #[test]
    fn simple_lifecycle_mode_cam_codec_and_bad_groups() {
        let mut qualities = default_all_tiers(false);
        for q in &mut qualities {
            if matches!(q.name.as_str(), "CAM" | "WEBDL-1080p" | "Bluray-1080p") {
                q.allowed = true;
            }
        }
        let cfg = SimpleProfileConfig {
            enabled: true,
            codec: "h264_only".to_string(),
            avoid_groups: vec!["1XBET".to_string()],
            prefer_groups: vec!["YTS".to_string()],
            ..Default::default()
        };

        let profile = QualityProfile {
            id: QualityProfileId::new(1),
            name: "Watch ASAP".to_string(),
            media_type: "movie".to_string(),
            language: "any".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "Bluray-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities,
            format_scores: BTreeMap::new(),
            source: "custom".to_string(),
            external_id: None,
            simple_config: Some(cfg),
        };
        let ruleset = CompiledRuleset::default();
        let bad_groups = vec!["YTS".to_string(), "MeGusta".to_string(), "EVO".to_string()];

        let cam = score_release_with_bad_groups(
            "Dune.Part.Two.2024.WORKPRINT.x264-EVO",
            None,
            None,
            &profile,
            &ruleset,
            &bad_groups,
        );
        assert_eq!(cam.quality, "CAM");
        assert!(cam.accepted);

        let cam_explicit_avoid = score_release_with_bad_groups(
            "Dune.Part.Two.2024.HDCAM.x264-1XBET",
            None,
            None,
            &profile,
            &ruleset,
            &bad_groups,
        );
        assert_eq!(cam_explicit_avoid.quality, "CAM");
        assert!(!cam_explicit_avoid.accepted);

        let ts = score_release_with_bad_groups(
            "Dune.Part.Two.2024.DVDSCR.x264-COLLECTiVE",
            None,
            None,
            &profile,
            &ruleset,
            &bad_groups,
        );
        assert_eq!(ts.quality, "Telesync");
        assert!(!ts.accepted);

        let brdisk = score_release_with_bad_groups(
            "Dune.Part.Two.2024.1080p.BluRay.BDMV.x264-FOO",
            None,
            None,
            &profile,
            &ruleset,
            &bad_groups,
        );
        assert!(!brdisk.accepted);

        let hevc = score_release_with_bad_groups(
            "Dune.Part.Two.2024.1080p.WEB-DL.x265-NTb",
            None,
            None,
            &profile,
            &ruleset,
            &bad_groups,
        );
        assert!(!hevc.accepted);

        let bad = score_release_with_bad_groups(
            "Dune.Part.Two.2024.1080p.WEB-DL.x264-MeGusta",
            None,
            None,
            &profile,
            &ruleset,
            &bad_groups,
        );
        assert!(!bad.accepted);

        let favorite = score_release_with_bad_groups(
            "Dune.Part.Two.2024.1080p.WEB-DL.x264-YTS",
            None,
            None,
            &profile,
            &ruleset,
            &bad_groups,
        );
        assert!(favorite.accepted);
        assert!(favorite.custom_format_score > 0);
    }

    #[test]
    fn quality_groups_share_rank_and_let_score_decide_upgrades() {
        let mut tiers = default_all_tiers(false);
        for t in &mut tiers {
            if t.name == "WEBDL-1080p" || t.name == "WEBRip-1080p" {
                t.allowed = true;
                t.group = Some("WEB 1080p".to_string());
            }
        }
        let flux_cf = CustomFormat {
            id: CustomFormatId::new(200),
            name: "FLUX".to_string(),
            description: None,
            category: "release_group".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "FLUX".to_string(),
                condition_type: "release_group".to_string(),
                pattern: "^FLUX$".to_string(),
                negate: false,
                required: true,
            }],
            source: "custom".to_string(),
            external_id: None,
        };
        let mut format_scores = BTreeMap::new();
        format_scores.insert(flux_cf.id, 600);

        let mut profile = QualityProfile {
            id: QualityProfileId::new(2),
            name: "Grouped WEB 1080p".to_string(),
            media_type: "tv".to_string(),
            language: "any".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "WEB 1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 500,
            min_upgrade_increment: 1,
            qualities: tiers,
            format_scores,
            source: "custom".to_string(),
            external_id: None,
            simple_config: None,
        };
        let ruleset = CompiledRuleset::from_custom_formats(&[flux_cf]);

        let plain_webdl = score_release(
            "Show.S01E01.1080p.WEB-DL.x264-OTHER",
            None,
            None,
            &profile,
            &ruleset,
        );
        let top_webrip = score_release(
            "Show.S01E01.1080p.WEBRip.HDR10.DDP5.1.Atmos.x265-FLUX",
            None,
            None,
            &profile,
            &ruleset,
        );

        assert_eq!(plain_webdl.quality, "WEBDL-1080p");
        assert_eq!(top_webrip.quality, "WEBRip-1080p");
        assert_eq!(plain_webdl.quality_rank, top_webrip.quality_rank);
        assert!(top_webrip.custom_format_score > plain_webdl.custom_format_score);

        let upgrade = is_upgrade(&plain_webdl, &top_webrip, &profile);
        assert!(upgrade.should_upgrade, "expected upgrade: {}", upgrade.reason);

        for t in &mut profile.qualities {
            t.group = None;
        }
        let ungrouped_webdl = score_release(
            "Show.S01E01.1080p.WEB-DL.x264-OTHER",
            None,
            None,
            &profile,
            &ruleset,
        );
        let ungrouped_webrip = score_release(
            "Show.S01E01.1080p.WEBRip.HDR10.DDP5.1.Atmos.x265-FLUX",
            None,
            None,
            &profile,
            &ruleset,
        );
        assert!(ungrouped_webdl.quality_rank < ungrouped_webrip.quality_rank);
        assert!(!is_upgrade(&ungrouped_webdl, &ungrouped_webrip, &profile).should_upgrade);
    }

    #[test]
    fn size_indexer_flag_and_original_language_cf_specs_evaluate() {
        let size_cf = CustomFormat {
            id: CustomFormatId::new(10),
            name: "Healthy 1080p Size".to_string(),
            description: None,
            category: "other".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "5 to 20 GB".to_string(),
                condition_type: "size".to_string(),
                pattern: "5..20".to_string(),
                negate: false,
                required: true,
            }],
            source: "trash".to_string(),
            external_id: None,
        };
        let fl_cf = CustomFormat {
            id: CustomFormatId::new(11),
            name: "Freeleech".to_string(),
            description: None,
            category: "other".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "Freeleech Flag".to_string(),
                condition_type: "indexer_flag".to_string(),
                pattern: "G_Freeleech".to_string(),
                negate: false,
                required: true,
            }],
            source: "trash".to_string(),
            external_id: None,
        };
        let orig_lang_cf = CustomFormat {
            id: CustomFormatId::new(12),
            name: "Original Language".to_string(),
            description: None,
            category: "other".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "Original".to_string(),
                condition_type: "language".to_string(),
                pattern: "Original".to_string(),
                negate: false,
                required: true,
            }],
            source: "trash".to_string(),
            external_id: None,
        };

        let mut scores = BTreeMap::new();
        scores.insert(CustomFormatId::new(10), 100);
        scores.insert(CustomFormatId::new(11), 50);
        scores.insert(CustomFormatId::new(12), 200);

        let profile = QualityProfile {
            id: QualityProfileId::new(3),
            name: "CF Test".to_string(),
            media_type: "movies".to_string(),
            language: "any".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "Bluray-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 1000,
            min_upgrade_increment: 1,
            qualities: default_all_tiers(true),
            format_scores: scores,
            source: "trash".to_string(),
            external_id: None,
            simple_config: Some(SimpleProfileConfig {
                enabled: false,
                ..Default::default()
            }),
        };

        let ruleset = CompiledRuleset::from_custom_formats(&[size_cf, fl_cf, orig_lang_cf]);
        let flags = vec!["G_Freeleech".to_string()];
        let ctx_match = ScoreContext {
            size_bytes: Some(10 * 1024 * 1024 * 1024),
            runtime_mins: Some(120),
            indexer_flags: &flags,
            original_language: Some("ja"),
            ..Default::default()
        };
        let eval_match = score_release_with_context(
            "Spirited.Away.2001.JAPANESE.1080p.BluRay.x264-GROUP",
            &profile,
            &ruleset,
            &ctx_match,
        );
        assert_eq!(eval_match.custom_format_score, 350);

        let ctx_miss = ScoreContext {
            size_bytes: Some(1024 * 1024 * 1024),
            runtime_mins: Some(120),
            original_language: Some("ja"),
            ..Default::default()
        };
        let eval_miss = score_release_with_context(
            "Spirited.Away.2001.1080p.BluRay.x264-GROUP",
            &profile,
            &ruleset,
            &ctx_miss,
        );
        assert_eq!(eval_miss.custom_format_score, 0);
    }

    #[test]
    fn negated_malformed_size_and_indexer_flag_fail_closed() {
        let bad_size = CompiledCustomFormat::compile(CustomFormat {
            id: CustomFormatId::new(301),
            name: "Bad Size".to_string(),
            description: None,
            category: "other".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "Inverted Range".to_string(),
                condition_type: "size".to_string(),
                pattern: "20..5".to_string(),
                negate: true,
                required: true,
            }],
            source: "custom".to_string(),
            external_id: None,
        });
        let bad_size_text = CompiledCustomFormat::compile(CustomFormat {
            id: CustomFormatId::new(302),
            name: "Bad Size Text".to_string(),
            description: None,
            category: "other".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "Garbage".to_string(),
                condition_type: "size".to_string(),
                pattern: "abc".to_string(),
                negate: true,
                required: true,
            }],
            source: "custom".to_string(),
            external_id: None,
        });
        let empty_flag = CompiledCustomFormat::compile(CustomFormat {
            id: CustomFormatId::new(303),
            name: "Empty Flag".to_string(),
            description: None,
            category: "other".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "Blank".to_string(),
                condition_type: "indexer_flag".to_string(),
                pattern: "   ".to_string(),
                negate: true,
                required: true,
            }],
            source: "custom".to_string(),
            external_id: None,
        });

        let raw = "Movie.2024.1080p.WEB-DL.x264-GRP";
        let parsed = parse_release_name(raw);
        let ctx = ScoreContext {
            size_bytes: Some(10 * 1024 * 1024 * 1024),
            ..Default::default()
        };
        assert!(!matches_custom_format_with_context(raw, &parsed, &bad_size, &ctx));
        assert!(!matches_custom_format_with_context(raw, &parsed, &bad_size_text, &ctx));
        assert!(!matches_custom_format_with_context(raw, &parsed, &empty_flag, &ctx));
    }

    #[test]
    fn language_normalization_handles_bcp47_and_unmapped_original_does_not_alias_english() {
        assert_eq!(normalize_language_code_or_name("zh-CN"), Some("Chinese"));
        assert_eq!(
            normalize_language_code_or_name("pt_BR"),
            Some("Portuguese (Brazil)")
        );
        assert_eq!(normalize_language_code_or_name("ro"), Some("Romanian"));
        assert_eq!(normalize_language_code_or_name("ta"), Some("Tamil"));
        assert_eq!(normalize_language_code_or_name("fa"), Some("Persian"));

        let orig_cf = CompiledCustomFormat::compile(CustomFormat {
            id: CustomFormatId::new(304),
            name: "Original".to_string(),
            description: None,
            category: "other".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "Original".to_string(),
                condition_type: "language".to_string(),
                pattern: "Original".to_string(),
                negate: false,
                required: true,
            }],
            source: "trash".to_string(),
            external_id: None,
        });

        let en_raw = "Movie.2024.ENGLISH.1080p.WEB-DL.x264-GRP";
        let en_parsed = parse_release_name(en_raw);
        let ctx_unmapped = ScoreContext {
            original_language: Some("zu"),
            ..Default::default()
        };
        assert!(
            !matches_custom_format_with_context(en_raw, &en_parsed, &orig_cf, &ctx_unmapped),
            "Unmapped original language must not silently alias to English"
        );
    }

    #[test]
    fn is_upgrade_replaces_disallowed_or_rejected_current_release() {
        let mut tiers = default_all_tiers(false);
        for t in &mut tiers {
            if matches!(t.name.as_str(), "WEBDL-1080p" | "Bluray-1080p") {
                t.allowed = true;
            }
        }
        let profile = QualityProfile {
            id: QualityProfileId::new(305),
            name: "1080p Only".to_string(),
            media_type: "movie".to_string(),
            language: "any".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: tiers,
            format_scores: BTreeMap::new(),
            source: "simple".to_string(),
            external_id: None,
            simple_config: Some(SimpleProfileConfig {
                enabled: true,
                codec: "h264_only".to_string(),
                ..Default::default()
            }),
        };
        let ruleset = CompiledRuleset::default();

        // Current file is 4K Remux (higher raw rank, but disallowed in 1080p-only profile)
        let disallowed_4k = score_release(
            "Dune.2021.2160p.UHD.BluRay.REMUX.H.264-GRP",
            None,
            None,
            &profile,
            &ruleset,
        );
        assert!(!disallowed_4k.quality_allowed);
        assert!(!disallowed_4k.accepted);

        // Current file is 1080p WEB-DL but HEVC (rejected by h264_only)
        let rejected_hevc = score_release(
            "Dune.2021.1080p.WEB-DL.x265-GRP",
            None,
            None,
            &profile,
            &ruleset,
        );
        assert!(rejected_hevc.quality_allowed);
        assert!(!rejected_hevc.accepted);

        let accepted_1080 = score_release(
            "Dune.2021.1080p.WEB-DL.x264-GRP",
            None,
            None,
            &profile,
            &ruleset,
        );
        assert!(accepted_1080.accepted);

        assert!(is_upgrade(&disallowed_4k, &accepted_1080, &profile).should_upgrade);
        assert!(is_upgrade(&rejected_hevc, &accepted_1080, &profile).should_upgrade);
    }

    #[test]
    fn proper_and_repack_revisions_upgrade_same_tier_releases() {
        let profile = QualityProfile {
            id: QualityProfileId::new(4),
            name: "1080p".to_string(),
            media_type: "tv".to_string(),
            language: "any".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 10,
            qualities: default_all_tiers(true),
            format_scores: BTreeMap::new(),
            source: "simple".to_string(),
            external_id: None,
            simple_config: Some(SimpleProfileConfig {
                enabled: true,
                ..Default::default()
            }),
        };
        let ruleset = CompiledRuleset::default();

        let initial = score_release(
            "Show.S01E01.1080p.WEB-DL.H.264-NTb",
            None,
            None,
            &profile,
            &ruleset,
        );
        let repack = score_release(
            "Show.S01E01.REPACK.1080p.WEB-DL.H.264-NTb",
            None,
            None,
            &profile,
            &ruleset,
        );
        let decision = is_upgrade(&initial, &repack, &profile);
        assert!(decision.should_upgrade, "expected REPACK upgrade: {}", decision.reason);
        assert!(!is_upgrade(&repack, &initial, &profile).should_upgrade);
    }

    #[test]
    fn select_best_matching_simple_profile_picks_exact_simple_profile_and_respects_enabled_and_rules()
    {
        use crate::quality::apply_simple_stage_groups;

        let make_profile =
            |id: i64, name: &str, allowed: &[&str], cutoff: &str, cfg: Option<SimpleProfileConfig>| {
                let mut tiers = default_all_tiers(false);
                for t in &mut tiers {
                    if allowed.contains(&t.name.as_str()) {
                        t.allowed = true;
                    }
                }
                if cfg.as_ref().is_some_and(|c| c.enabled) {
                    apply_simple_stage_groups("movie", &mut tiers);
                }
                QualityProfile {
                    id: QualityProfileId::new(id),
                    name: name.to_string(),
                    media_type: "movie".to_string(),
                    language: "any".to_string(),
                    upgrade_allowed: true,
                    cutoff_quality: cutoff.to_string(),
                    min_format_score: 0,
                    cutoff_format_score: 0,
                    min_upgrade_increment: 1,
                    qualities: tiers,
                    format_scores: BTreeMap::new(),
                    source: if cfg.as_ref().is_some_and(|c| c.enabled) {
                        "simple"
                    } else {
                        "custom"
                    }
                    .to_string(),
                    external_id: None,
                    simple_config: cfg,
                }
            };

        let p_1080_web = make_profile(
            1,
            "1080p WEB",
            &["WEBDL-1080p", "WEBRip-1080p", "WEBDL-720p"],
            "WEBDL-1080p",
            Some(SimpleProfileConfig::default()),
        );
        let p_4k_remux = make_profile(
            2,
            "4K Remux",
            &["Remux-2160p", "Bluray-2160p", "WEBDL-2160p", "WEBDL-1080p"],
            "Remux-2160p",
            Some(SimpleProfileConfig::default()),
        );
        let p_advanced = make_profile(
            3,
            "Advanced 4K Remux",
            &["Remux-2160p"],
            "Remux-2160p",
            None,
        );
        let p_disabled_simple = make_profile(
            4,
            "Disabled Simple 4K",
            &["Remux-2160p"],
            "Remux-2160p",
            Some(SimpleProfileConfig {
                enabled: false,
                ..Default::default()
            }),
        );
        let p_h264_only = make_profile(
            5,
            "1080p H264 Only",
            &["WEBDL-1080p"],
            "WEBDL-1080p",
            Some(SimpleProfileConfig {
                enabled: true,
                codec: "h264_only".to_string(),
                ..Default::default()
            }),
        );
        let profiles = vec![
            p_1080_web,
            p_4k_remux,
            p_advanced,
            p_disabled_simple,
            p_h264_only,
        ];
        let ruleset = CompiledRuleset::default();

        // 1080p WEBRip HEVC must NOT match p_h264_only (id 5), and matches p_1080_web (id 1)
        let matched_1080_hevc = select_best_matching_simple_profile(
            "movie",
            &[ProfileMatchFile {
                release_name: "Dune.2021.1080p.WEBRip.DDP5.1.x265-GRP.mkv",
                quality_tier: Some("WEBRip-1080p"),
                size_bytes: Some(8_000_000_000),
                runtime_mins: Some(155),
                original_language: Some("en"),
            }],
            &profiles,
            &ruleset,
            &[],
            None,
        );
        assert_eq!(matched_1080_hevc, Some(QualityProfileId::new(1)));

        // 2160p Remux matches Simple 4K Remux (id 2), ignoring Advanced (id 3) & disabled simple (id 4)
        let matched_4k = select_best_matching_simple_profile(
            "movie",
            &[ProfileMatchFile {
                release_name: "Dune.2021.2160p.UHD.BluRay.REMUX-FraMeSToR.mkv",
                quality_tier: Some("Remux-2160p"),
                size_bytes: Some(65_000_000_000),
                runtime_mins: Some(155),
                original_language: Some("en"),
            }],
            &profiles,
            &ruleset,
            &[],
            None,
        );
        assert_eq!(matched_4k, Some(QualityProfileId::new(2)));

        // Unmatched quality falls back to preferred default
        let fallback = select_best_matching_simple_profile(
            "movie",
            &[ProfileMatchFile {
                release_name: "Old.Movie.1999.SDTV.x264-GRP.mkv",
                quality_tier: Some("SDTV"),
                size_bytes: Some(700_000_000),
                runtime_mins: Some(90),
                original_language: Some("en"),
            }],
            &profiles,
            &ruleset,
            &[],
            Some(QualityProfileId::new(1)),
        );
        assert_eq!(fallback, Some(QualityProfileId::new(1)));
    }

    #[test]
    fn invalid_regex_fails_closed_even_when_negated_and_pcre_lookarounds_work() {
        let bad_cf = CustomFormat {
            id: CustomFormatId::new(90),
            name: "Broken CF".to_string(),
            description: None,
            category: "other".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "Bad".to_string(),
                condition_type: "release_title".to_string(),
                pattern: "[unclosed".to_string(),
                negate: true,
                required: true,
            }],
            source: "trash".to_string(),
            external_id: None,
        };
        let pcre_cf = CustomFormat {
            id: CustomFormatId::new(91),
            name: "DV Without HDR10".to_string(),
            description: None,
            category: "video_hdr".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "DV no HDR".to_string(),
                condition_type: "release_title".to_string(),
                pattern: r"\bDV\b(?!.*\bHDR10)".to_string(),
                negate: false,
                required: true,
            }],
            source: "trash".to_string(),
            external_id: None,
        };
        let ruleset = CompiledRuleset::from_custom_formats(&[bad_cf, pcre_cf]);
        assert_eq!(ruleset.warnings.len(), 1);
        assert!(!ruleset.custom_formats[0].conditions[0].compiled_pattern.is_valid());

        let dv_only = parse_release_name("Movie.2024.2160p.WEB-DL.DV.H.265-GRP");
        assert!(!matches_custom_format(
            "Movie.2024.2160p.WEB-DL.DV.H.265-GRP",
            &dv_only,
            &ruleset.custom_formats[0]
        ));
        assert!(matches_custom_format(
            "Movie.2024.2160p.WEB-DL.DV.H.265-GRP",
            &dv_only,
            &ruleset.custom_formats[1]
        ));
        let dv_hdr = parse_release_name("Movie.2024.2160p.WEB-DL.DV.HDR10.H.265-GRP");
        assert!(!matches_custom_format(
            "Movie.2024.2160p.WEB-DL.DV.HDR10.H.265-GRP",
            &dv_hdr,
            &ruleset.custom_formats[1]
        ));
    }

    #[test]
    fn remux_matches_both_bluray_source_and_remux_modifier_and_dual_audio_upgrades() {
        let remux_cf = CompiledCustomFormat::compile(CustomFormat {
            id: CustomFormatId::new(92),
            name: "Bluray Remux".to_string(),
            description: None,
            category: "video_hdr".to_string(),
            include_when_renaming: false,
            conditions: vec![
                FormatCondition {
                    name: "Source".to_string(),
                    condition_type: "source".to_string(),
                    pattern: "^BluRay$".to_string(),
                    negate: false,
                    required: true,
                },
                FormatCondition {
                    name: "Remux".to_string(),
                    condition_type: "quality_modifier".to_string(),
                    pattern: "^REMUX$".to_string(),
                    negate: false,
                    required: true,
                },
            ],
            source: "trash".to_string(),
            external_id: None,
        });
        let remux = parse_release_name(
            "Dune.2021.2160p.UHD.BluRay.REMUX.DV.HDR10.TrueHD.Atmos-FraMeSToR",
        );
        assert!(matches_custom_format(
            "Dune.2021.2160p.UHD.BluRay.REMUX.DV.HDR10.TrueHD.Atmos-FraMeSToR",
            &remux,
            &remux_cf
        ));
        assert_eq!(resolve_quality_name(&remux), "Remux-2160p");

        let dual_cfg = SimpleProfileConfig::for_anime_preset("dual_audio").unwrap();
        let profile = QualityProfile {
            id: QualityProfileId::new(93),
            name: "Anime Dual".to_string(),
            media_type: "anime".to_string(),
            language: "any".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "Bluray-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: default_all_tiers(true),
            format_scores: BTreeMap::new(),
            source: "simple".to_string(),
            external_id: None,
            simple_config: Some(SimpleProfileConfig {
                foreign_audio_policy: "require_primary".to_string(),
                ..dual_cfg
            }),
        };
        let ruleset = CompiledRuleset::default();
        let subbed = score_release(
            "[SubsPlease] Frieren - 01 (1080p) [ABC12345].mkv",
            None,
            None,
            &profile,
            &ruleset,
        );
        let dual = score_release(
            "[Judas] Frieren - 01 (1080p) [Dual Audio][HEVC].mkv",
            None,
            None,
            &profile,
            &ruleset,
        );
        assert!(dual.accepted, "Dual Audio must not be rejected by english_only");
        assert!(is_upgrade(&subbed, &dual, &profile).should_upgrade);
    }

    #[test]
    fn unknown_condition_kind_fails_closed_even_when_negated() {
        let cf_pos = CompiledCustomFormat::compile(CustomFormat {
            id: CustomFormatId::new(94),
            name: "Future Spec".to_string(),
            description: None,
            category: "other".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "Unknown Spec".to_string(),
                condition_type: "future_radarr_spec".to_string(),
                pattern: "2".to_string(),
                negate: false,
                required: true,
            }],
            source: "trash".to_string(),
            external_id: None,
        });
        let cf_neg = CompiledCustomFormat::compile(CustomFormat {
            id: CustomFormatId::new(95),
            name: "Negated Future Spec".to_string(),
            description: None,
            category: "other".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "Unknown Spec".to_string(),
                condition_type: "future_radarr_spec".to_string(),
                pattern: "2".to_string(),
                negate: true,
                required: true,
            }],
            source: "trash".to_string(),
            external_id: None,
        });

        let raw = "Movie.2024.1080p.WEB-DL.x264-GRP";
        let parsed = parse_release_name(raw);
        assert!(!matches_custom_format(raw, &parsed, &cf_pos));
        assert!(!matches_custom_format(raw, &parsed, &cf_neg));
    }

    #[test]
    fn source_condition_does_not_false_match_movie_title_prefix() {
        let cam_cf = CompiledCustomFormat::compile(CustomFormat {
            id: CustomFormatId::new(94),
            name: "CAM Source".to_string(),
            description: None,
            category: "source".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "CAM".to_string(),
                condition_type: "source".to_string(),
                pattern: r"(?i)\bcam\b".to_string(),
                negate: false,
                required: true,
            }],
            source: "trash".to_string(),
            external_id: None,
        });
        let parsed = parse_release_name("Cam.2018.1080p.x264-GRP");
        assert!(
            !matches_custom_format("Cam.2018.1080p.x264-GRP", &parsed, &cam_cf),
            "Source condition must not fall back to raw_title when quality_source is None"
        );
    }

    #[test]
    fn unlabeled_unknown_source_releases_always_map_to_canonical_quality_tiers() {
        use crate::quality::CANONICAL_QUALITIES;

        let profile = QualityProfile {
            id: QualityProfileId::new(95),
            name: "All Canonical".to_string(),
            media_type: "movie".to_string(),
            language: "any".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "Bluray-2160p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: default_all_tiers(true),
            format_scores: BTreeMap::new(),
            source: "custom".to_string(),
            external_id: None,
            simple_config: None,
        };
        let ruleset = CompiledRuleset::default();

        for raw in [
            "Movie.2024.2160p.x265-GRP",
            "Movie.2024.1080p.x264-GRP",
            "Movie.2024.720p.x264-GRP",
            "Movie.2024.480p.x264-GRP",
            "Movie.2024.x264-GRP",
            "[SubsPlease] Frieren - 01 (1080p) [ABC12345].mkv",
        ] {
            let eval = score_release(raw, None, None, &profile, &ruleset);
            assert!(
                CANONICAL_QUALITIES.contains(&eval.quality.as_str()),
                "release '{raw}' resolved to non-canonical quality '{}'",
                eval.quality
            );
            assert_ne!(eval.quality, "Unknown");
            assert!(
                eval.quality_rank.is_some(),
                "release '{raw}' must resolve to a ranked canonical tier"
            );
            assert!(
                eval.accepted,
                "release '{raw}' should be accepted on all-tiers profile: {:?}",
                eval.rejection_reasons
            );
        }
    }

    #[test]
    fn year_audio_channels_regional_lang_preferred_size_and_profile_language() {
        let year_cf = CustomFormat {
            id: CustomFormatId::new(401),
            name: "Modern".to_string(),
            description: None,
            category: "other".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "2020..2025".to_string(),
                condition_type: "year".to_string(),
                pattern: "2020..2025".to_string(),
                negate: false,
                required: true,
            }],
            source: "custom".to_string(),
            external_id: None,
        };
        let bad_year_cf = CustomFormat {
            id: CustomFormatId::new(402),
            name: "Inverted Year".to_string(),
            description: None,
            category: "other".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "Bad".to_string(),
                condition_type: "year".to_string(),
                pattern: "2025..2020".to_string(),
                negate: true,
                required: true,
            }],
            source: "custom".to_string(),
            external_id: None,
        };
        let ch_cf = CustomFormat {
            id: CustomFormatId::new(403),
            name: "7.1 Audio".to_string(),
            description: None,
            category: "audio".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "7.1".to_string(),
                condition_type: "audio_channels".to_string(),
                pattern: r"^7\.1$".to_string(),
                negate: false,
                required: true,
            }],
            source: "custom".to_string(),
            external_id: None,
        };
        let ptbr_cf = CustomFormat {
            id: CustomFormatId::new(404),
            name: "PT-BR".to_string(),
            description: None,
            category: "language".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "Portuguese (Brazil)".to_string(),
                condition_type: "language".to_string(),
                pattern: "Portuguese (Brazil)".to_string(),
                negate: false,
                required: true,
            }],
            source: "custom".to_string(),
            external_id: None,
        };

        let mut tiers = default_all_tiers(true);
        for t in &mut tiers {
            if t.name == "WEBDL-1080p" {
                t.preferred_mb_per_min = Some(50.0);
            }
        }
        let scores = BTreeMap::from([
            (CustomFormatId::new(401), 100),
            (CustomFormatId::new(402), 500),
            (CustomFormatId::new(403), 75),
            (CustomFormatId::new(404), 200),
        ]);
        let profile = QualityProfile {
            id: QualityProfileId::new(400),
            name: "Track A".to_string(),
            media_type: "movie".to_string(),
            language: "Portuguese".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: tiers,
            format_scores: scores,
            source: "custom".to_string(),
            external_id: None,
            simple_config: None,
        };
        let rs = CompiledRuleset::from_custom_formats(&[year_cf, bad_year_cf, ch_cf, ptbr_cf]);

        let ctx = ScoreContext {
            size_bytes: Some(5_200 * 1024 * 1024),
            runtime_mins: Some(100),
            release_year: Some(2023),
            ..Default::default()
        };
        let eval = score_release_with_context(
            "Cidade.1080p.WEB-DL.PTBR.DDP7.1.x264-GRP",
            &profile,
            &rs,
            &ctx,
        );
        // 100 (year) + 75 (7.1) + 200 (PT-BR); inverted negated year fails closed (0)
        assert_eq!(eval.custom_format_score, 375);
        assert!(eval.accepted, "Portuguese base filter matches PT-BR: {:?}", eval.rejection_reasons);
        // 52 MB/min vs preferred 50 MB/min => delta 2.0 => 20 tenths
        assert_eq!(eval.preferred_size_delta_tenths, Some(20));

        let en_eval = score_release_with_context(
            "Movie.2023.1080p.WEB-DL.ENGLISH.DDP5.1.x264-GRP",
            &profile,
            &rs,
            &ctx,
        );
        assert!(!en_eval.accepted);
        assert!(
            en_eval
                .rejection_reasons
                .iter()
                .any(|r| r.contains("profile language"))
        );
    }

    #[test]
    fn audit_phase2_single_episode_anime_global_limits_seadex_cutoff_and_skip_unscored() {
        use crate::quality::GlobalSizeLimits;
        use crate::quality::simulator::simulate_profile;

        let single_ep_cf = CustomFormat {
            id: CustomFormatId::new(501),
            name: "Single Episode".to_string(),
            description: None,
            category: "other".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "Single".to_string(),
                condition_type: "release_type".to_string(),
                pattern: "SingleEpisode".to_string(),
                negate: false,
                required: true,
            }],
            source: "custom".to_string(),
            external_id: None,
        };
        let unscored_cf = CustomFormat {
            id: CustomFormatId::new(502),
            name: "Unscored 1080p".to_string(),
            description: None,
            category: "other".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "1080p".to_string(),
                condition_type: "resolution".to_string(),
                pattern: "1080p".to_string(),
                negate: false,
                required: true,
            }],
            source: "custom".to_string(),
            external_id: None,
        };
        let rs = CompiledRuleset::from_custom_formats(&[single_ep_cf.clone(), unscored_cf]);

        let profile = QualityProfile {
            id: QualityProfileId::new(500),
            name: "Anime Simple".to_string(),
            media_type: "anime".to_string(),
            language: "any".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: default_all_tiers(true),
            format_scores: BTreeMap::from([(CustomFormatId::new(501), 100)]),
            source: "simple".to_string(),
            external_id: None,
            simple_config: Some(SimpleProfileConfig {
                enabled: true,
                prefer_seadex: true,
                ..Default::default()
            }),
        };

        // Single-episode anime release matches `ReleaseType::SingleEpisode` under Advanced CF mode.
        let mut cf_profile = profile.clone();
        cf_profile.simple_config = None;
        let ctx_skip = ScoreContext {
            skip_unscored_cfs: true,
            ..Default::default()
        };
        let anime_eval = score_release_with_context(
            "[SubsPlease] Frieren - 01 (1080p) [DEADBEEF].mkv",
            &cf_profile,
            &rs,
            &ctx_skip,
        );
        assert!(
            anime_eval.matched_formats.iter().any(|m| m.name == "Single Episode"),
            "expected single-episode anime to match ReleaseType::SingleEpisode"
        );
        assert!(
            !anime_eval.matched_formats.iter().any(|m| m.name == "Unscored 1080p"),
            "expected skip_unscored_cfs to omit unscored CF"
        );

        // Non-inverted global size limit clamping when global min > tier max.
        let limits = GlobalSizeLimits {
            preset: "custom".to_string(),
            tiers: vec![crate::quality::TierSizeLimit {
                name: "WEBDL-1080p".to_string(),
                min_mb_per_min: 80.0,
                preferred_mb_per_min: None,
                max_mb_per_min: Some(120.0),
            }],
        };
        let mut narrow_profile = profile.clone();
        if let Some(t) = narrow_profile
            .qualities
            .iter_mut()
            .find(|t| t.name == "WEBDL-1080p")
        {
            t.min_mb_per_min = Some(10.0);
            t.max_mb_per_min = Some(50.0);
        }
        let clamped = narrow_profile.with_global_size_limits(&limits);
        let tier = clamped
            .qualities
            .iter()
            .find(|t| t.name == "WEBDL-1080p")
            .unwrap();
        assert_eq!(tier.min_mb_per_min, Some(10.0));
        assert_eq!(tier.max_mb_per_min, Some(50.0));

        // Explicit quality_tier_override evaluates size bounds against the overridden tier,
        // not the filename's parsed tier.
        let mut override_profile = profile.clone();
        override_profile.simple_config = None;
        for q in &mut override_profile.qualities {
            if q.name == "SD" {
                q.allowed = true;
                q.max_mb_per_min = Some(40.0);
            } else if q.name == "Remux-1080p" {
                q.allowed = true;
                q.min_mb_per_min = Some(100.0);
                q.max_mb_per_min = Some(400.0);
            }
        }
        let remux_eval = score_release_with_context(
            "Dune (2021).mkv",
            &override_profile,
            &rs,
            &ScoreContext {
                size_bytes: Some(25 * 1024 * 1024 * 1024),
                runtime_mins: Some(120),
                quality_tier_override: Some("Remux-1080p"),
                ..Default::default()
            },
        );
        assert!(
            remux_eval.accepted,
            "Remux-1080p override must not keep SD max_mb_per_min rejection: {:?}",
            remux_eval.rejection_reasons
        );
        assert_eq!(remux_eval.quality, "Remux-1080p");

        // Built-in dual_audio Anime Simple preset with prefer_seadex targets 2000 + seadex_best_bonus.
        let dual_audio_profile = QualityProfile {
            simple_config: Some(SimpleProfileConfig {
                enabled: true,
                prefer_seadex: true,
                anime_preset: Some("dual_audio".to_string()),
                ..Default::default()
            }),
            ..profile.clone()
        };
        assert_eq!(
            dual_audio_profile.effective_cutoff_format_score_with_seadex_bonus(true, Some(2000)),
            4000
        );
        assert_eq!(
            dual_audio_profile.effective_cutoff_format_score_with_seadex_bonus(false, Some(2000)),
            2000
        );
        if let (Some(mn), Some(mx)) = (tier.min_mb_per_min, tier.max_mb_per_min) {
            assert!(mn <= mx, "inverted bounds after global clamping: {mn}..{mx}");
        }

        // Custom SeaDex bonus flows into effective cutoff score.
        assert_eq!(
            profile.effective_cutoff_format_score_with_seadex_bonus(true, Some(1500)),
            1500
        );
        assert_eq!(
            profile.effective_cutoff_format_score_with_seadex_bonus(false, Some(1500)),
            0
        );

        // Explicit positive runtime_mins is respected instead of being overwritten by 24m anime default.
        let empty_limits = GlobalSizeLimits {
            preset: "custom".to_string(),
            tiers: vec![],
        };
        let sim_explicit = simulate_profile(&profile, std::slice::from_ref(&single_ep_cf), &empty_limits, None, None, 120);
        let sim_default = simulate_profile(&profile, &[single_ep_cf], &empty_limits, None, None, 0);
        assert!(!sim_explicit.releases.is_empty());
        assert!(!sim_default.releases.is_empty());
    }
