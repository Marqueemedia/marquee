//! Unit tests for rollup scoring, air-date checks, SeaDex cutoff parity, and language gating.
//!
//! Covers resolution/HDR ranking, RFC3339/date airing checks, Simple/Advanced cutoff clamps,
//! profile language gating, and future-episode cutoff status.

use std::collections::BTreeMap;

use chrono::{TimeZone, Utc};
use marquee_domain::QualityProfileId;
use marquee_domain::quality::{
    QualityProfile, SimpleProfileConfig, apply_simple_stage_groups, default_all_tiers,
};

use super::DEFAULT_SEADEX_MIN_BONUS_DELTA;
use super::scoring::{
    compute_series_target_cutoff_met, episode_has_aired, evaluate_file_simple, file_meets_cutoff,
    hdr_rank, resolution_rank,
};
use crate::entities::media_files;

fn make_file(name: &str, tier: &str, score: Option<i32>) -> media_files::Model {
    media_files::Model {
        id: 1,
        version_target_id: 1,
        relative_path: name.to_string(),
        size_bytes: 2_000_000_000,
        part_number: None,
        resolution: Some("1080p".to_string()),
        video_codec: Some("HEVC".to_string()),
        hdr_format: None,
        audio_codec: Some("FLAC".to_string()),
        audio_channels: Some("2.0".to_string()),
        audio_languages: None,
        subtitle_languages: None,
        release_group: Some("Judas".to_string()),
        quality_source: Some("Bluray".to_string()),
        quality_tier: Some(tier.to_string()),
        custom_format_score: score,
        edition: None,
        original_filename: Some(name.to_string()),
        indexer_flags_json: None,
        revision: None,
        media_info_json: None,
        discovered_at: Utc::now().fixed_offset(),
    }
}

#[test]
fn resolution_and_hdr_ranks_order_cleanly() {
    assert!(resolution_rank("4320p") > resolution_rank("2160p"));
    assert!(resolution_rank("8K") == resolution_rank("4320p"));
    assert!(resolution_rank("1080p") > resolution_rank("1080i"));
    assert!(resolution_rank("1080i") > resolution_rank("720p"));
    assert!(resolution_rank("480p") > resolution_rank("480i"));

    assert!(hdr_rank("DV HDR10+") > hdr_rank("DV HDR10"));
    assert!(hdr_rank("DV HDR10") > hdr_rank("DV"));
    assert!(hdr_rank("HDR10/DV") > hdr_rank("DV"));
    assert!(hdr_rank("HDR10+DV") > hdr_rank("DV"));
    assert!(hdr_rank("DV") > hdr_rank("HDR10+"));
    assert!(hdr_rank("HDR10+") > hdr_rank("HDR10"));
    assert!(hdr_rank("HDR10") > hdr_rank("HLG"));
    assert!(hdr_rank("HLG") > hdr_rank("HDR"));
    assert_eq!(hdr_rank("SDR"), 0);
}

#[test]
fn episode_has_aired_supports_date_and_rfc3339() {
    let now = chrono::Utc.with_ymd_and_hms(2026, 6, 15, 12, 0, 0).unwrap();
    assert!(episode_has_aired(Some("2026-06-15"), None, now));
    assert!(!episode_has_aired(Some("2026-06-16"), None, now));
    assert!(episode_has_aired(Some("2026-06-15T11:59:59Z"), None, now));
    assert!(!episode_has_aired(Some("2026-06-15T12:00:01Z"), None, now));
    assert!(!episode_has_aired(None, None, now));
}

#[test]
fn anime_archival_bd_and_dual_audio_cutoff_do_not_stall_without_seadex() {
    let archival = QualityProfile {
        id: QualityProfileId::new(1),
        name: "Anime Archival".to_string(),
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
        simple_config: SimpleProfileConfig::for_anime_preset("archival_bd"),
    };
    let regular_bd = make_file(
        "[Judas] Frieren - 01 [1080p BluRay 10bit FLAC].mkv",
        "Bluray-1080p",
        Some(400),
    );
    assert!(file_meets_cutoff(
        &regular_bd,
        1,
        Some(24),
        Some("ja"),
        Some(&archival),
        None,
        &[],
        DEFAULT_SEADEX_MIN_BONUS_DELTA,
        true,
    ));

    let dual_audio = QualityProfile {
        id: QualityProfileId::new(2),
        name: "Anime Dual Audio".to_string(),
        simple_config: SimpleProfileConfig::for_anime_preset("dual_audio"),
        ..archival
    };
    let subbed_bd = make_file(
        "[SubsPlease] Frieren - 01 [1080p BluRay 10bit].mkv",
        "Bluray-1080p",
        Some(400),
    );
    assert!(!file_meets_cutoff(
        &subbed_bd,
        1,
        Some(24),
        Some("ja"),
        Some(&dual_audio),
        None,
        &[],
        DEFAULT_SEADEX_MIN_BONUS_DELTA,
        true,
    ));
    let dual_bd = make_file(
        "[Judas] Frieren - 01 [1080p BluRay Dual Audio 10bit].mkv",
        "Bluray-1080p",
        Some(2400),
    );
    assert!(file_meets_cutoff(
        &dual_bd,
        1,
        Some(24),
        Some("ja"),
        Some(&dual_audio),
        None,
        &[],
        DEFAULT_SEADEX_MIN_BONUS_DELTA,
        true,
    ));
}

#[test]
fn simple_rollup_self_heals_disallowed_cutoff_and_ignores_stale_negative_cf_score() {
    let mut tiers = default_all_tiers(false);
    for t in &mut tiers {
        if matches!(t.name.as_str(), "WEBDL-1080p" | "WEBRip-1080p") {
            t.allowed = true;
        }
    }
    apply_simple_stage_groups("movie", &mut tiers);

    let profile = QualityProfile {
        id: QualityProfileId::new(10),
        name: "1080p Movies".to_string(),
        media_type: "movie".to_string(),
        language: "any".to_string(),
        upgrade_allowed: true,
        cutoff_quality: "Bluray-1080p".to_string(),
        min_format_score: 0,
        cutoff_format_score: 0,
        min_upgrade_increment: 1,
        qualities: tiers,
        format_scores: BTreeMap::new(),
        source: "simple".to_string(),
        external_id: None,
        simple_config: Some(SimpleProfileConfig::default()),
    };
    let mut file = make_file(
        "Movie.2024.1080p.WEB-DL.HEVC.AAC5.1-GRP.mkv",
        "WEBDL-1080p",
        Some(-500),
    );
    file.audio_codec = Some("AAC".to_string());
    file.audio_channels = Some("5.1".to_string());
    file.quality_source = Some("WEBDL".to_string());

    assert!(file_meets_cutoff(
        &file,
        1,
        Some(120),
        Some("en"),
        Some(&profile),
        None,
        &[],
        DEFAULT_SEADEX_MIN_BONUS_DELTA,
        false,
    ));
}

#[test]
fn advanced_cutoff_clamps_unreachable_trash_default_and_enforces_language_gate() {
    let profile = QualityProfile {
        id: QualityProfileId::new(11),
        name: "Advanced Blocking Only".to_string(),
        media_type: "movie".to_string(),
        language: "French".to_string(),
        upgrade_allowed: true,
        cutoff_quality: "WEBDL-1080p".to_string(),
        min_format_score: 0,
        cutoff_format_score: 10_000,
        min_upgrade_increment: 1,
        qualities: default_all_tiers(true),
        format_scores: BTreeMap::new(),
        source: "trash".to_string(),
        external_id: None,
        simple_config: None,
    };

    let fr_file = make_file(
        "Film.2024.FRENCH.1080p.WEB-DL.x264-GRP.mkv",
        "WEBDL-1080p",
        Some(0),
    );
    assert!(
        file_meets_cutoff(
            &fr_file,
            1,
            Some(100),
            Some("fr"),
            Some(&profile),
            None,
            &[],
            DEFAULT_SEADEX_MIN_BONUS_DELTA,
            false,
        ),
        "Advanced profile with no positive CFs must clamp unreachable cutoff 10000 to 0 offline"
    );

    let en_file = make_file(
        "Film.2024.ENGLISH.1080p.WEB-DL.x264-GRP.mkv",
        "WEBDL-1080p",
        Some(0),
    );
    assert!(
        !file_meets_cutoff(
            &en_file,
            1,
            Some(100),
            Some("fr"),
            Some(&profile),
            None,
            &[],
            DEFAULT_SEADEX_MIN_BONUS_DELTA,
            false,
        ),
        "Advanced profile language gate must reject wrong-language files in rollup cutoff check"
    );
}

#[test]
fn series_target_cutoff_met_handles_future_episodes_preset_without_false_upgrade_wanted() {
    assert!(compute_series_target_cutoff_met(0, 1, 0, 16, true, true));
    assert!(!compute_series_target_cutoff_met(0, 1, 1, 16, false, true));
    assert!(!compute_series_target_cutoff_met(0, 1, 0, 0, true, true));
    assert!(compute_series_target_cutoff_met(8, 9, 8, 16, true, true));
    assert!(!compute_series_target_cutoff_met(8, 9, 8, 16, false, true));
}

#[test]
fn multi_episode_file_normalizes_size_for_cutoff_check() {
    use marquee_domain::CustomFormatId;
    use marquee_domain::quality::{CompiledRuleset, CustomFormat, FormatCondition};

    let size_cf = CustomFormat {
        id: CustomFormatId::new(77),
        name: "Sized 1.5-2.5 GiB".to_string(),
        description: None,
        category: "size".to_string(),
        include_when_renaming: false,
        conditions: vec![FormatCondition {
            name: "Size".to_string(),
            condition_type: "size".to_string(),
            pattern: "1.5..2.5".to_string(),
            negate: false,
            required: true,
        }],
        source: "custom".to_string(),
        external_id: None,
    };
    let ruleset = CompiledRuleset::from_custom_formats(&[size_cf]);
    let profile = QualityProfile {
        id: QualityProfileId::new(20),
        name: "Sized Series".to_string(),
        media_type: "series".to_string(),
        language: "any".to_string(),
        upgrade_allowed: true,
        cutoff_quality: "WEBDL-1080p".to_string(),
        min_format_score: 0,
        cutoff_format_score: 100,
        min_upgrade_increment: 1,
        qualities: default_all_tiers(true),
        format_scores: BTreeMap::from([(CustomFormatId::new(77), 100)]),
        source: "custom".to_string(),
        external_id: None,
        simple_config: None,
    };
    let mut double_ep = make_file("Show.S01E01E02.1080p.WEB-DL.x264-GRP.mkv", "WEBDL-1080p", None);
    double_ep.size_bytes = 4 * 1024 * 1024 * 1024; // 4 GiB total => 2 GiB/ep

    // Without normalization (covered_ep_count=1), 4 GiB falls outside 1.5..=2.5 GiB => cutoff NOT met.
    assert!(!file_meets_cutoff(
        &double_ep,
        1,
        Some(45),
        Some("en"),
        Some(&profile),
        Some(&ruleset),
        &[],
        DEFAULT_SEADEX_MIN_BONUS_DELTA,
        false,
    ));
    // With normalization (covered_ep_count=2), 2 GiB/ep matches the +100 CF => cutoff MET.
    assert!(file_meets_cutoff(
        &double_ep,
        2,
        Some(45),
        Some("en"),
        Some(&profile),
        Some(&ruleset),
        &[],
        DEFAULT_SEADEX_MIN_BONUS_DELTA,
        false,
    ));
}

#[test]
fn probed_iso639_audio_languages_normalize_for_simple_mode_rules() {
    use super::{evaluate_file_simple, parse_file_with_metadata};
    // 1. Probed English ("eng") must pass `english_only` and earn +100 under `english_prefer`.
    let mut eng_file = make_file("Movie.2024.2160p.Remux.mkv", "Remux-2160p", None);
    eng_file.audio_languages = Some("eng".to_string());

    let eng_only = SimpleProfileConfig {
        enabled: true,
        foreign_audio_policy: "require_primary".to_string(),
        ..SimpleProfileConfig::default()
    };
    let (_score_only, accepted_only) =
        evaluate_file_simple(&eng_file, Some("en"), &eng_only, &[], false);
    assert!(
        accepted_only,
        "probed 'eng' audio must not be rejected under Simple Mode english_only"
    );

    let eng_prefer = SimpleProfileConfig {
        enabled: true,
        foreign_audio_policy: "prefer_dub".to_string(),
        ..SimpleProfileConfig::default()
    };
    let (score_prefer, accepted_prefer) =
        evaluate_file_simple(&eng_file, Some("en"), &eng_prefer, &[], false);
    let mut unprobed = make_file("Movie.2024.2160p.Remux.mkv", "Remux-2160p", None);
    unprobed.audio_languages = None;
    let (score_unprobed, _) = evaluate_file_simple(&unprobed, Some("en"), &eng_prefer, &[], false);
    assert!(accepted_prefer);
    assert_eq!(
        score_prefer, score_unprobed,
        "probed 'eng' must retain the +100 english_prefer bonus matching unprobed candidates"
    );

    // 2. Probed multi-audio ("eng, jpn") must synthesize "Multi" and earn +150 under `original`.
    let mut dual_file = make_file("Anime.2024.1080p.BluRay.mkv", "Bluray-1080p", None);
    dual_file.audio_languages = Some("eng, jpn".to_string());
    let parsed_dual = parse_file_with_metadata(&dual_file);
    assert!(
        parsed_dual.languages.iter().any(|l| l.eq_ignore_ascii_case("English")),
        "expected canonical English, got {:?}",
        parsed_dual.languages
    );
    assert!(
        parsed_dual.languages.iter().any(|l| l.eq_ignore_ascii_case("Japanese")),
        "expected canonical Japanese, got {:?}",
        parsed_dual.languages
    );
    assert!(
        parsed_dual.languages.iter().any(|l| l.eq_ignore_ascii_case("Multi")),
        "expected synthesized Multi, got {:?}",
        parsed_dual.languages
    );
    let original_cfg = SimpleProfileConfig {
        enabled: true,
        foreign_audio_policy: "original_with_subs".to_string(),
        ..SimpleProfileConfig::default()
    };
    let (dual_score, dual_accepted) =
        evaluate_file_simple(&dual_file, Some("ja"), &original_cfg, &[], false);
    let mut eng_dub_only = make_file("Anime.2024.1080p.BluRay.mkv", "Bluray-1080p", None);
    eng_dub_only.audio_languages = Some("eng".to_string());
    let (eng_dub_score, _) =
        evaluate_file_simple(&eng_dub_only, Some("ja"), &original_cfg, &[], false);
    assert!(dual_accepted);
    assert_eq!(
        dual_score - eng_dub_score,
        100,
        "probed eng+jpn (+150 Dual/Multi) must outscore eng-only dub (+50) by +100 under original_with_subs"
    );
}

#[test]
fn empty_audio_languages_json_stays_unexplicit_and_anime_movie_keeps_seadex_cutoff() {
    let mut empty_json_file = make_file("Oldboy.2003.1080p.BluRay.x264-GRP.mkv", "Bluray-1080p", None);
    empty_json_file.audio_languages = Some("[]".to_string());
    let req_cfg = SimpleProfileConfig {
        enabled: true,
        foreign_audio_policy: "original_with_subs".to_string(),
        ..SimpleProfileConfig::default()
    };
    let (empty_score, empty_ok) =
        evaluate_file_simple(&empty_json_file, Some("ko"), &req_cfg, &[], false);
    let mut none_file = empty_json_file.clone();
    none_file.audio_languages = None;
    let (none_score, none_ok) =
        evaluate_file_simple(&none_file, Some("ko"), &req_cfg, &[], false);
    assert_eq!(empty_ok, none_ok);
    assert_eq!(empty_score, none_score);

    // Mapped Anime Movie under standard Movie profile (prefer_seadex = false) keeps SeaDex delta.
    let movie_prof = QualityProfile {
        id: QualityProfileId::new(9),
        name: "Movies — 1080p".to_string(),
        media_type: "movie".to_string(),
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
            enabled: true,
            archetype: "movie".to_string(),
            prefer_seadex: false,
            ..SimpleProfileConfig::default()
        }),
    };
    let seadex_cfg = movie_prof.simple_config.as_ref().unwrap();
    assert!(seadex_cfg.allows_seadex_for_content(true));
    assert!(!seadex_cfg.allows_seadex_for_content(false));
    let mut anime_movie_file = make_file(
        "Spirited.Away.2001.1080p.BluRay.HEVC.10bit-GRP.mkv",
        "Bluray-1080p",
        None,
    );
    let (computed, accepted) =
        evaluate_file_simple(&anime_movie_file, Some("ja"), seadex_cfg, &[], true);
    assert!(accepted);
    anime_movie_file.custom_format_score = Some(computed + 3000);
    assert!(file_meets_cutoff(
        &anime_movie_file,
        1,
        Some(125),
        Some("ja"),
        Some(&movie_prof),
        None,
        &[],
        DEFAULT_SEADEX_MIN_BONUS_DELTA,
        true,
    ));
}
