//! Unit and regression tests for `acquisition::search::matching::upgrade`.
//!
//! Covers season-pack and multi-episode on-disk size normalization, indexer-flag upgrade-loop
//! protection, bad-group symmetry, SeaDex/Proper downgrade guards, scene-first episode matching,
//! and anime absolute range bounds (>50 allowed, >150 skipped).

use std::collections::{BTreeMap, HashMap};

use chrono::Utc;
use marquee_db::entities::{episodes, media_files};
use marquee_domain::parser::parse_release_name;
use marquee_domain::quality::{
    CompiledRuleset, CustomFormat, FormatCondition, QualityProfile, ScoreContext, SeaDexMatch,
    SimpleProfileConfig, default_all_tiers, score_release_with_context,
};
use marquee_domain::{CustomFormatId, EpisodeId, PropersRepacksPolicy, QualityProfileId};
use marquee_integrations::quality_sync::{SeaDexEntry, SeaDexRelease};

use super::{
    UpgradeTargetContext, candidate_eval_for_upgrade, evaluate_upgrade_over_target,
    match_release_to_item_episodes, normalize_candidate_size_bytes,
    resolve_episodes_runtime_mins,
};

fn make_media_file(id: i64, original_filename: &str, size_bytes: i64) -> media_files::Model {
    let now = Utc::now().fixed_offset();
    media_files::Model {
        id,
        version_target_id: 1,
        relative_path: original_filename.to_string(),
        size_bytes,
        part_number: None,
        resolution: Some("1080p".to_string()),
        video_codec: Some("x264".to_string()),
        hdr_format: None,
        audio_codec: None,
        audio_channels: None,
        audio_languages: None,
        subtitle_languages: None,
        release_group: None,
        quality_source: Some("WEB-DL".to_string()),
        quality_tier: Some("WEBDL-1080p".to_string()),
        custom_format_score: Some(0),
        edition: None,
        original_filename: Some(original_filename.to_string()),
        indexer_flags_json: None,
        revision: None,
        media_info_json: None,
        discovered_at: now,
    }
}

fn make_episode(
    id: i64,
    season: i32,
    episode: i32,
    abs: Option<i32>,
    scene_s: Option<i32>,
    scene_e: Option<i32>,
    scene_abs: Option<i32>,
) -> episodes::Model {
    episodes::Model {
        id,
        media_item_id: 1,
        season_id: season as i64,
        season_number: season,
        episode_number: episode,
        absolute_number: abs,
        scene_season_number: scene_s,
        scene_episode_number: scene_e,
        scene_absolute_number: scene_abs,
        tvdb_id: None,
        title: None,
        overview: None,
        air_date: None,
        air_timestamp: None,
        runtime_mins: None,
    }
}

#[test]
fn season_pack_size_is_normalized_per_episode() {
    assert_eq!(
        normalize_candidate_size_bytes(Some(12_000_000_000), 12),
        Some(1_000_000_000)
    );
    assert_eq!(
        normalize_candidate_size_bytes(Some(2_000_000_000), 1),
        Some(2_000_000_000)
    );
    assert_eq!(
        normalize_candidate_size_bytes(Some(2_000_000_000), 0),
        Some(2_000_000_000)
    );
    assert_eq!(normalize_candidate_size_bytes(Some(0), 10), None);
    assert_eq!(normalize_candidate_size_bytes(None, 10), None);
}

#[test]
fn multi_episode_on_disk_file_size_is_normalized_before_tier_bounds() {
    let mut qualities = default_all_tiers(true);
    for t in &mut qualities {
        if t.name == "WEBDL-1080p" {
            t.max_mb_per_min = Some(100.0);
        }
    }
    let profile = QualityProfile {
        id: QualityProfileId::new(10),
        name: "1080p Capped".to_string(),
        media_type: "series".to_string(),
        language: "any".to_string(),
        upgrade_allowed: true,
        cutoff_quality: "WEBDL-1080p".to_string(),
        min_format_score: 0,
        cutoff_format_score: 0,
        min_upgrade_increment: 1,
        qualities,
        format_scores: BTreeMap::new(),
        source: "custom".to_string(),
        external_id: None,
        simple_config: None,
    };
    let ruleset = CompiledRuleset::default();
    // 2-episode file totaling 6 GiB (~3 GiB/ep for 45 min = ~66 MB/min, inside 100 MB/min cap;
    // unnormalized 6 GiB / 45 min = ~133 MB/min would wrongly fail and trigger a spurious upgrade).
    let two_ep_file = make_media_file(
        1,
        "Show.S01E01E02.1080p.WEB-DL.x264-GRP.mkv",
        6 * 1024 * 1024 * 1024,
    );
    let cand = score_release_with_context(
        "Show.S01E01.1080p.WEB-DL.x264-OTHER",
        &profile,
        &ruleset,
        &ScoreContext {
            size_bytes: Some(2 * 1024 * 1024 * 1024),
            runtime_mins: Some(45),
            ..Default::default()
        },
    );
    let ep_map = HashMap::from([(1i64, vec![101i64, 102i64])]);
    let (ok, is_upg, _) = evaluate_upgrade_over_target(
        &cand,
        &UpgradeTargetContext {
            matched_ep_ids: &[EpisodeId::new(101)],
            existing_files: &[two_ep_file],
            file_ep_map: &ep_map,
            target_ep_mon: &HashMap::new(),
            runtime_mins: Some(45),
            ep_runtime_by_id: &HashMap::new(),
            original_language: Some("en"),
            release_year: Some(2025),
            community_bad_groups: &[],
            seadex_entry: None,
            seadex_best_bonus: None,
            seadex_preferred_bonus: None,
            is_mapped_anime: false,
            is_daily_series: false,
            profile: &profile,
            ruleset: &ruleset,
            propers_repacks_policy: PropersRepacksPolicy::PreferAndUpgrade,
        },
    );
    assert!(
        !ok && !is_upg,
        "normalized multi-episode on-disk file already meets cutoff and must not upgrade"
    );
}

#[test]
fn indexer_flag_points_do_not_cause_infinite_upgrade_loop_against_on_disk_file() {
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
    let profile = QualityProfile {
        id: QualityProfileId::new(1),
        name: "CF Freeleech".to_string(),
        media_type: "movie".to_string(),
        language: "any".to_string(),
        upgrade_allowed: true,
        cutoff_quality: "WEBDL-1080p".to_string(),
        min_format_score: 0,
        cutoff_format_score: 100,
        min_upgrade_increment: 1,
        qualities: default_all_tiers(true),
        format_scores: BTreeMap::from([(CustomFormatId::new(11), 50)]),
        source: "custom".to_string(),
        external_id: None,
        simple_config: None,
    };
    let ruleset = CompiledRuleset::from_custom_formats(&[fl_cf]);
    let flags = vec!["G_Freeleech".to_string()];

    let title = "Dune.Part.Two.2024.1080p.WEB-DL.x264-GRP";
    let full_eval = score_release_with_context(
        title,
        &profile,
        &ruleset,
        &ScoreContext {
            indexer_flags: &flags,
            ..Default::default()
        },
    );
    assert_eq!(full_eval.custom_format_score, 50);

    let upgrade_eval = candidate_eval_for_upgrade(
        title,
        &full_eval,
        &flags,
        None,
        Some(120),
        Some("en"),
        Some(2024),
        &[],
        None,
        None,
        None,
        false,
        false,
        &profile,
        &ruleset,
    );
    assert_eq!(upgrade_eval.custom_format_score, 0);

    let on_disk = make_media_file(
        1,
        "Dune.Part.Two.2024.1080p.WEB-DL.x264-OTHER.mkv",
        4_000_000_000,
    );
    let (ok, is_upg, _) = evaluate_upgrade_over_target(
        &upgrade_eval,
        &UpgradeTargetContext {
            matched_ep_ids: &[],
            existing_files: &[on_disk],
            file_ep_map: &HashMap::new(),
            target_ep_mon: &HashMap::new(),
            runtime_mins: Some(120),
            ep_runtime_by_id: &HashMap::new(),
            original_language: Some("en"),
            release_year: Some(2024),
            community_bad_groups: &[],
            seadex_entry: None,
            seadex_best_bonus: None,
            seadex_preferred_bonus: None,
            is_mapped_anime: false,
            is_daily_series: false,
            profile: &profile,
            ruleset: &ruleset,
            propers_repacks_policy: PropersRepacksPolicy::PreferAndUpgrade,
        },
    );
    assert!(!ok && !is_upg);
}

#[test]
fn bad_group_existing_file_is_upgraded_symmetrically_in_simple_mode() {
    let profile = QualityProfile {
        id: QualityProfileId::new(2),
        name: "Simple 1080p".to_string(),
        media_type: "movie".to_string(),
        language: "any".to_string(),
        upgrade_allowed: true,
        cutoff_quality: "WEBDL-1080p".to_string(),
        min_format_score: 0,
        cutoff_format_score: 0,
        min_upgrade_increment: 1,
        qualities: default_all_tiers(true),
        format_scores: BTreeMap::new(),
        source: "simple".to_string(),
        external_id: None,
        simple_config: Some(SimpleProfileConfig::default()),
    };
    let ruleset = CompiledRuleset::default();
    let bad_groups = vec!["YTS".to_string()];

    let cand = score_release_with_context(
        "Movie.2024.1080p.WEB-DL.x264-NTb",
        &profile,
        &ruleset,
        &ScoreContext {
            community_bad_groups: &bad_groups,
            ..Default::default()
        },
    );
    assert!(cand.accepted);

    let existing_yts = make_media_file(1, "Movie.2024.1080p.WEB-DL.x264-YTS.mkv", 2_000_000_000);
    let (ok, is_upg, _) = evaluate_upgrade_over_target(
        &cand,
        &UpgradeTargetContext {
            matched_ep_ids: &[],
            existing_files: &[existing_yts],
            file_ep_map: &HashMap::new(),
            target_ep_mon: &HashMap::new(),
            runtime_mins: Some(120),
            ep_runtime_by_id: &HashMap::new(),
            original_language: Some("en"),
            release_year: Some(2024),
            community_bad_groups: &bad_groups,
            seadex_entry: None,
            seadex_best_bonus: None,
            seadex_preferred_bonus: None,
            is_mapped_anime: false,
            is_daily_series: false,
            profile: &profile,
            ruleset: &ruleset,
            propers_repacks_policy: PropersRepacksPolicy::PreferAndUpgrade,
        },
    );
    assert!(ok && is_upg);
}

#[test]
fn seadex_best_on_disk_does_not_loop_and_year_cf_and_proper_downgrade_are_symmetric() {
    let profile = QualityProfile {
        id: QualityProfileId::new(3),
        name: "Anime Best".to_string(),
        media_type: "anime".to_string(),
        language: "any".to_string(),
        upgrade_allowed: true,
        cutoff_quality: "Bluray-1080p".to_string(),
        min_format_score: 0,
        cutoff_format_score: 2000,
        min_upgrade_increment: 1,
        qualities: default_all_tiers(true),
        format_scores: BTreeMap::new(),
        source: "custom".to_string(),
        external_id: None,
        simple_config: None,
    };
    let ruleset = CompiledRuleset::default();
    let seadex_entry = SeaDexEntry {
        anilist_id: 12345,
        notes: None,
        releases: vec![SeaDexRelease {
            id: "sd-1".to_string(),
            release_group: "SubsPlease".to_string(),
            info_hash: None,
            url: None,
            is_best: true,
            dual_audio: false,
            tracker: None,
        }],
    };
    let sd_match = SeaDexMatch {
        is_best: true,
        dual_audio: false,
        release_group: Some("SubsPlease".to_string()),
        matched_by: "group".to_string(),
        notes: None,
    };
    let cand = score_release_with_context(
        "[SubsPlease] Show - 01 (1080p) [WEB].mkv",
        &profile,
        &ruleset,
        &ScoreContext {
            seadex_match: Some(&sd_match),
            seadex_best_bonus: Some(1000),
            seadex_preferred_bonus: Some(500),
            release_year: Some(2024),
            ..Default::default()
        },
    );
    let on_disk = make_media_file(1, "[SubsPlease] Show - 01 (1080p) [WEB].mkv", 1_000_000_000);
    let ep_map = HashMap::from([(1i64, vec![10i64])]);
    let (ok, is_upg, _) = evaluate_upgrade_over_target(
        &cand,
        &UpgradeTargetContext {
            matched_ep_ids: &[EpisodeId::new(10)],
            existing_files: &[on_disk],
            file_ep_map: &ep_map,
            target_ep_mon: &HashMap::new(),
            runtime_mins: Some(24),
            ep_runtime_by_id: &HashMap::new(),
            original_language: Some("ja"),
            release_year: Some(2024),
            community_bad_groups: &[],
            seadex_entry: Some(&seadex_entry),
            seadex_best_bonus: Some(1000),
            seadex_preferred_bonus: Some(500),
            is_mapped_anime: true,
            is_daily_series: false,
            profile: &profile,
            ruleset: &ruleset,
            propers_repacks_policy: PropersRepacksPolicy::PreferAndUpgrade,
        },
    );
    assert!(!ok && !is_upg);

    let proper_disk = make_media_file(
        2,
        "Show.S01E01.PROPER.1080p.WEB-DL.x264-GRP.mkv",
        2_000_000_000,
    );
    let non_proper_cand = score_release_with_context(
        "Show.S01.1080p.WEB-DL.x264-GRP",
        &profile,
        &ruleset,
        &ScoreContext {
            release_year: Some(2024),
            ..Default::default()
        },
    );
    let ep_map_proper = HashMap::from([(2i64, vec![20i64])]);
    let (ok_downgrade, _, reason) = evaluate_upgrade_over_target(
        &non_proper_cand,
        &UpgradeTargetContext {
            matched_ep_ids: &[EpisodeId::new(20), EpisodeId::new(21)],
            existing_files: &[proper_disk],
            file_ep_map: &ep_map_proper,
            target_ep_mon: &HashMap::new(),
            runtime_mins: Some(45),
            ep_runtime_by_id: &HashMap::new(),
            original_language: Some("en"),
            release_year: Some(2024),
            community_bad_groups: &[],
            seadex_entry: None,
            seadex_best_bonus: None,
            seadex_preferred_bonus: None,
            is_mapped_anime: false,
            is_daily_series: false,
            profile: &profile,
            ruleset: &ruleset,
            propers_repacks_policy: PropersRepacksPolicy::PreferAndUpgrade,
        },
    );
    assert!(
        !ok_downgrade && reason.as_deref().is_some_and(|r| r.contains("downgrade")),
        "expected downgrade rejection, got ok={ok_downgrade}, reason={reason:?}"
    );
}

#[test]
fn scene_episode_matching_uses_strict_scene_first_precedence() {
    let eps = vec![
        make_episode(101, 1, 13, Some(13), Some(2), Some(1), Some(14)),
        make_episode(201, 2, 1, Some(14), Some(3), Some(1), Some(26)),
    ];

    let parsed = parse_release_name("Offset.Show.S02E01.1080p.WEB-DL.mkv");
    let (matched, is_pack) = match_release_to_item_episodes("series", &parsed, &eps);
    assert_eq!(matched, vec![EpisodeId::new(101)]);
    assert!(!is_pack);

    let parsed_pack = parse_release_name("Offset.Show.S02.Complete.1080p.WEB-DL");
    let (matched_pack, is_pack) = match_release_to_item_episodes("series", &parsed_pack, &eps);
    assert_eq!(matched_pack, vec![EpisodeId::new(101)]);
    assert!(is_pack);

    let parsed_abs = parse_release_name("[SubsPlease] Offset Show - 14 (1080p).mkv");
    let (matched_abs, _) = match_release_to_item_episodes("anime", &parsed_abs, &eps);
    assert_eq!(matched_abs, vec![EpisodeId::new(101)]);

    let parsed_canon = parse_release_name("Offset.Show.S01E13.1080p.WEB-DL.mkv");
    let (matched_canon, _) = match_release_to_item_episodes("series", &parsed_canon, &eps);
    assert_eq!(matched_canon, vec![EpisodeId::new(101)]);
}

#[test]
fn anime_absolute_range_allows_up_to_150_and_skips_oversized_ranges() {
    let eps: Vec<episodes::Model> = (1..=200)
        .map(|n| make_episode(n as i64, 1, n, Some(n), None, None, None))
        .collect();

    let mut range_60 = parse_release_name("[Group] Long Anime - 01 (1080p)");
    range_60.season = None;
    range_60.episode = None;
    range_60.absolute_episode = Some(1);
    range_60.absolute_episode_end = Some(61);
    let (matched_60, is_pack_60) = match_release_to_item_episodes("anime", &range_60, &eps);
    assert_eq!(matched_60.len(), 61);
    assert!(is_pack_60);

    let mut range_180 = range_60.clone();
    range_180.absolute_episode_end = Some(181);
    let (matched_180, is_pack_180) = match_release_to_item_episodes("anime", &range_180, &eps);
    assert!(
        matched_180.is_empty(),
        "ambiguous range > 150 must be skipped instead of collapsing to ep 1"
    );
    assert!(!is_pack_180);
}

#[test]
fn resolve_episodes_runtime_mins_handles_double_length_and_fallbacks() {
    let runtimes = HashMap::from([(1i64, 90i32), (2i64, 42i32)]);
    assert_eq!(resolve_episodes_runtime_mins(&[1], &runtimes, Some(45)), Some(90));
    assert_eq!(resolve_episodes_runtime_mins(&[1, 2], &runtimes, Some(45)), Some(66));
    assert_eq!(resolve_episodes_runtime_mins(&[1, 3], &runtimes, Some(45)), Some(68));
    assert_eq!(resolve_episodes_runtime_mins(&[], &runtimes, Some(45)), Some(45));
    assert_eq!(resolve_episodes_runtime_mins(&[99], &runtimes, None), None);
}

#[test]
fn score_media_file_updates_quality_allowed_when_persisted_tier_overrides_clean_filename() {
    let mut qualities = default_all_tiers(false);
    for t in &mut qualities {
        if t.name == "Bluray-1080p" {
            t.allowed = true;
        }
    }
    let profile = QualityProfile {
        id: QualityProfileId::new(12),
        name: "Bluray Only".to_string(),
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
        simple_config: None,
    };
    let ruleset = CompiledRuleset::default();
    let mut on_disk = make_media_file(1, "Movie (2024).mkv", 6_000_000_000);
    on_disk.quality_source = None;
    on_disk.quality_tier = Some("Bluray-1080p".to_string());
    let cand = score_release_with_context(
        "Movie.2024.1080p.BluRay.x264-GRP",
        &profile,
        &ruleset,
        &ScoreContext {
            size_bytes: Some(6_000_000_000),
            runtime_mins: Some(120),
            ..Default::default()
        },
    );
    let (ok, is_upg, _) = evaluate_upgrade_over_target(
        &cand,
        &UpgradeTargetContext {
            matched_ep_ids: &[],
            existing_files: &[on_disk],
            file_ep_map: &HashMap::new(),
            target_ep_mon: &HashMap::new(),
            runtime_mins: Some(120),
            ep_runtime_by_id: &HashMap::new(),
            original_language: Some("en"),
            release_year: Some(2024),
            community_bad_groups: &[],
            seadex_entry: None,
            seadex_best_bonus: None,
            seadex_preferred_bonus: None,
            is_mapped_anime: false,
            is_daily_series: false,
            profile: &profile,
            ruleset: &ruleset,
            propers_repacks_policy: PropersRepacksPolicy::PreferAndUpgrade,
        },
    );
    assert!(
        !ok && !is_upg,
        "persisted Bluray-1080p clean filename must not loop as disallowed HDTV-1080p"
    );
}

#[test]
fn score_media_file_remux_override_applies_remux_size_bounds_without_downgrading() {
    let mut qualities = default_all_tiers(true);
    for q in &mut qualities {
        if q.name == "WEBDL-1080p" {
            q.max_mb_per_min = Some(137.3);
        } else if q.name == "Remux-1080p" {
            q.min_mb_per_min = Some(100.0);
            q.max_mb_per_min = Some(400.0);
        }
    }
    let profile = QualityProfile {
        id: QualityProfileId::new(10),
        name: "Movies".to_string(),
        media_type: "movie".to_string(),
        language: "any".to_string(),
        upgrade_allowed: true,
        cutoff_quality: "Remux-1080p".to_string(),
        min_format_score: 0,
        cutoff_format_score: 0,
        min_upgrade_increment: 1,
        qualities,
        format_scores: BTreeMap::new(),
        source: "custom".to_string(),
        external_id: None,
        simple_config: None,
    };
    let ruleset = CompiledRuleset::default();
    let mut on_disk = make_media_file(2, "Dune (2021).mkv", 25 * 1024 * 1024 * 1024);
    on_disk.resolution = Some("1080p".to_string());
    on_disk.quality_source = None;
    on_disk.quality_tier = Some("Remux-1080p".to_string());
    let cand = score_release_with_context(
        "Dune.2021.1080p.WEB-DL-GRP",
        &profile,
        &ruleset,
        &ScoreContext {
            size_bytes: Some(8 * 1024 * 1024 * 1024),
            runtime_mins: Some(120),
            ..Default::default()
        },
    );
    let (ok, is_upg, _) = evaluate_upgrade_over_target(
        &cand,
        &UpgradeTargetContext {
            matched_ep_ids: &[],
            existing_files: &[on_disk],
            file_ep_map: &HashMap::new(),
            target_ep_mon: &HashMap::new(),
            runtime_mins: Some(120),
            ep_runtime_by_id: &HashMap::new(),
            original_language: Some("en"),
            release_year: Some(2021),
            community_bad_groups: &[],
            seadex_entry: None,
            seadex_best_bonus: None,
            seadex_preferred_bonus: None,
            is_mapped_anime: false,
            is_daily_series: false,
            profile: &profile,
            ruleset: &ruleset,
            propers_repacks_policy: PropersRepacksPolicy::PreferAndUpgrade,
        },
    );
    assert!(
        !ok && !is_upg,
        "25 GiB Remux-1080p file must not be downgraded to WEB-DL by stale WEBDL max_mb_per_min"
    );
}

#[test]
fn looks_like_tv_release_detects_anime_absolute_episode_and_partial_xem_keeps_unmapped_eps() {
    let parsed_anime = marquee_domain::parser::parse_release_name(
        "[SubsPlease] Trigun - 05 (1080p) [A1B2C3D4].mkv",
    );
    assert!(super::looks_like_tv_release(&parsed_anime, &[]));

    let make_ep = |id: i64, abs_n: i32, scene_abs: Option<i32>| episodes::Model {
        id,
        media_item_id: 1,
        season_id: 1,
        season_number: 1,
        episode_number: abs_n,
        absolute_number: Some(abs_n),
        scene_season_number: None,
        scene_episode_number: None,
        scene_absolute_number: scene_abs,
        tvdb_id: None,
        title: None,
        overview: None,
        air_date: None,
        air_timestamp: None,
        runtime_mins: None,
    };
    let eps = vec![
        make_ep(1, 1, None),
        make_ep(2, 2, None),
        make_ep(3, 3, Some(4)),
    ];
    let batch = marquee_domain::parser::parse_release_name("[Group] Anime 01-04 [1080p]");
    let (matched, is_pack) = match_release_to_item_episodes("anime", &batch, &eps);
    let ids: Vec<i64> = matched.into_iter().map(|e| e.as_i64()).collect();
    assert!(is_pack);
    assert_eq!(ids, vec![1, 2, 3]);
}

#[test]
fn daily_series_on_weekly_profile_exempts_compact_hdtv_group_symmetrically() {
    let mut qualities = default_all_tiers(false);
    for q in &mut qualities {
        if matches!(q.name.as_str(), "HDTV-720p" | "WEBDL-720p" | "WEBDL-1080p") {
            q.allowed = true;
        }
    }
    let weekly_profile = QualityProfile {
        id: QualityProfileId::new(77),
        name: "TV — Weekly 1080p".to_string(),
        media_type: "series".to_string(),
        language: "any".to_string(),
        upgrade_allowed: true,
        cutoff_quality: "HDTV-720p".to_string(),
        min_format_score: 0,
        cutoff_format_score: 0,
        min_upgrade_increment: 1,
        qualities,
        format_scores: BTreeMap::new(),
        source: "simple".to_string(),
        external_id: None,
        simple_config: SimpleProfileConfig::for_starter_preset("tv_hd"),
    };
    let ruleset = CompiledRuleset::default();
    let bad_groups = vec!["MeGusta".to_string()];

    // Candidate scored with `is_daily_series: true` (from `series_details.series_type == "daily"`).
    let cand = score_release_with_context(
        "The.Daily.Show.2026.03.11.720p.HDTV.x265-MeGusta",
        &weekly_profile,
        &ruleset,
        &ScoreContext {
            size_bytes: Some(450 * 1024 * 1024),
            runtime_mins: Some(30),
            community_bad_groups: &bad_groups,
            is_daily_series: true,
            ..Default::default()
        },
    );
    assert!(
        cand.accepted,
        "Daily series on Weekly Simple profile must exempt compact HDTV encoder MeGusta"
    );

    let on_disk = make_media_file(
        1,
        "The.Daily.Show.2026.03.11.720p.HDTV.x265-MeGusta.mkv",
        450 * 1024 * 1024,
    );
    let ep_map = HashMap::from([(1i64, vec![501i64])]);
    let (ok, is_upg, _) = evaluate_upgrade_over_target(
        &cand,
        &UpgradeTargetContext {
            matched_ep_ids: &[EpisodeId::new(501)],
            existing_files: &[on_disk],
            file_ep_map: &ep_map,
            target_ep_mon: &HashMap::new(),
            runtime_mins: Some(30),
            ep_runtime_by_id: &HashMap::new(),
            original_language: Some("en"),
            release_year: Some(2026),
            community_bad_groups: &bad_groups,
            seadex_entry: None,
            seadex_best_bonus: None,
            seadex_preferred_bonus: None,
            is_mapped_anime: false,
            is_daily_series: true,
            profile: &weekly_profile,
            ruleset: &ruleset,
            propers_repacks_policy: PropersRepacksPolicy::PreferAndUpgrade,
        },
    );
    assert!(
        !ok && !is_upg,
        "Existing MeGusta HDTV file on a Daily series must not trigger a false upgrade loop"
    );
}
