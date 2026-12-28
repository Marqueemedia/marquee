//! Atomic version-target rollup, simple-profile stage group, and SeaDEX/specials tests.

use chrono::Utc;
use marquee_db::entities::{libraries, media_items, root_folders, version_targets};
use sea_orm::{ActiveModelTrait, EntityTrait, Set};

use crate::common::open_sqlite_temp;

#[tokio::test]
async fn atomic_rollup_evaluates_movies_multi_episode_files_groups_and_upgrades() {
    use marquee_db::entities::{
        episodes, libraries, media_file_episodes, media_files, media_items, quality_profiles,
        root_folders, seasons, version_target_episodes, version_targets,
    };
    use marquee_db::rollups::recompute_target_rollups;
    use marquee_domain::quality::{QualityProfile, QualityTierConfig};
    use marquee_domain::{QualityProfileId, VersionTargetId};

    let (_dir, pools) = open_sqlite_temp().await;
    let now = Utc::now().fixed_offset();

    let mut group_profile = QualityProfile {
        id: QualityProfileId::new(1),
        name: "WEB Group 1080p".to_string(),
        media_type: "any".to_string(),
        language: "any".to_string(),
        upgrade_allowed: true,
        cutoff_quality: "WEB 1080p".to_string(),
        min_format_score: 0,
        cutoff_format_score: 100,
        min_upgrade_increment: 1,
        qualities: vec![
            QualityTierConfig {
                name: "Bluray-1080p".to_string(),
                allowed: true,
                min_mb_per_min: None,
                max_mb_per_min: None,
                preferred_mb_per_min: None,
                group: None,
            },
            QualityTierConfig {
                name: "WEBDL-1080p".to_string(),
                allowed: true,
                min_mb_per_min: None,
                max_mb_per_min: None,
                preferred_mb_per_min: None,
                group: Some("WEB 1080p".to_string()),
            },
            QualityTierConfig {
                name: "WEBRip-1080p".to_string(),
                allowed: true,
                min_mb_per_min: None,
                max_mb_per_min: None,
                preferred_mb_per_min: None,
                group: Some("WEB 1080p".to_string()),
            },
            QualityTierConfig {
                name: "WEBDL-720p".to_string(),
                allowed: true,
                min_mb_per_min: None,
                max_mb_per_min: None,
                preferred_mb_per_min: None,
                group: None,
            },
        ],
        format_scores: std::collections::BTreeMap::from([(
            marquee_domain::CustomFormatId::new(1),
            100,
        )]),
        source: "custom".to_string(),
        external_id: None,
        simple_config: None,
    };

    let (movie_target_id, series_target_id, ep1_id, ep2_id, series_file_id) = pools
        .write_tx(|tx| {
            Box::pin(async move {
                let qp = quality_profiles::ActiveModel {
                    name: Set("WEB Group 1080p".to_string()),
                    media_type: Set("any".to_string()),
                    mode: Set("advanced".to_string()),
                    upgrade_allowed: Set(true),
                    cutoff_quality: Set("WEB 1080p".to_string()),
                    min_format_score: Set(0),
                    cutoff_format_score: Set(100),
                    min_upgrade_increment: Set(1),
                    simple_config_json: Set(None),
                    source: Set("custom".to_string()),
                    external_id: Set(None),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                let mov_lib = libraries::ActiveModel {
                    name: Set("Movies".to_string()),
                    media_type: Set("movie".to_string()),
                    default_quality_profile_id: Set(Some(qp.id)),
                    scan_quality_profile_mode: Set("none".to_string()),
                    scan_quality_profile_id: Set(None),
                    default_monitor_preset: Set("all".to_string()),
                    default_minimum_availability: Set("released".to_string()),
                    default_use_season_folders: Set(false),
                    monitor_on_scan: Set(false),
                    enabled: Set(true),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let mov_rf = root_folders::ActiveModel {
                    library_id: Set(mov_lib.id),
                    path: Set("/media/movies".to_string()),
                    is_default: Set(true),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                let ser_lib = libraries::ActiveModel {
                    name: Set("Series".to_string()),
                    media_type: Set("series".to_string()),
                    default_quality_profile_id: Set(Some(qp.id)),
                    scan_quality_profile_mode: Set("none".to_string()),
                    scan_quality_profile_id: Set(None),
                    default_monitor_preset: Set("all".to_string()),
                    default_minimum_availability: Set("released".to_string()),
                    default_use_season_folders: Set(true),
                    monitor_on_scan: Set(false),
                    enabled: Set(true),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let ser_rf = root_folders::ActiveModel {
                    library_id: Set(ser_lib.id),
                    path: Set("/media/tv".to_string()),
                    is_default: Set(true),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                let movie_item = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("Dune".to_string()),
                    sort_title: Set("dune".to_string()),
                    year: Set(Some(2021)),
                    overview: Set(None),
                    status: Set("released".to_string()),
                    poster_url: Set(None),
                    backdrop_url: Set(None),
                    runtime_mins: Set(Some(155)),
                    content_rating: Set(None),
                    original_language: Set(Some("en".to_string())),
                    collection_id: Set(None),
                    last_metadata_sync_at: Set(None),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let movie_vt = version_targets::ActiveModel {
                    media_item_id: Set(movie_item.id),
                    library_id: Set(mov_lib.id),
                    root_folder_id: Set(mov_rf.id),
                    label: Set("Default".to_string()),
                    folder_path: Set("/media/movies/Dune (2021)".to_string()),
                    quality_profile_id: Set(Some(qp.id)),
                    monitored: Set(true),
                    monitor_preset: Set("all".to_string()),
                    edition: Set(None),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(false),
                    source_kind: Set("manual".to_string()),
                    file_count: Set(0),
                    total_size_bytes: Set(0),
                    monitored_episode_count: Set(0),
                    available_episode_count: Set(0),
                    missing_monitored_count: Set(0),
                    best_resolution: Set(None),
                    best_hdr: Set(None),
                    cutoff_met: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                media_files::ActiveModel {
                    version_target_id: Set(movie_vt.id),
                    relative_path: Set("Dune.2021.720p.WEB-DL.mkv".to_string()),
                    size_bytes: Set(2_000_000_000),
                    part_number: Set(None),
                    resolution: Set(Some("720p".to_string())),
                    video_codec: Set(Some("h264".to_string())),
                    hdr_format: Set(None),
                    audio_codec: Set(Some("eac3".to_string())),
                    audio_channels: Set(Some("5.1".to_string())),
                    audio_languages: Set(Some("eng".to_string())),
                    subtitle_languages: Set(None),
                    release_group: Set(Some("GRP".to_string())),
                    quality_source: Set(Some("WEB-DL".to_string())),
                    quality_tier: Set(Some("WEBDL-720p".to_string())),
                    custom_format_score: Set(Some(50)),
                    edition: Set(None),
                    original_filename: Set(Some("Dune.2021.720p.WEB-DL.mkv".to_string())),
                    media_info_json: Set(None),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                let series_item = media_items::ActiveModel {
                    media_type: Set("series".to_string()),
                    title: Set("Andor".to_string()),
                    sort_title: Set("andor".to_string()),
                    year: Set(Some(2022)),
                    overview: Set(None),
                    status: Set("continuing".to_string()),
                    poster_url: Set(None),
                    backdrop_url: Set(None),
                    runtime_mins: Set(Some(45)),
                    content_rating: Set(None),
                    original_language: Set(Some("en".to_string())),
                    collection_id: Set(None),
                    last_metadata_sync_at: Set(None),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let season = seasons::ActiveModel {
                    media_item_id: Set(series_item.id),
                    season_number: Set(1),
                    name: Set(Some("Season 1".to_string())),
                    overview: Set(None),
                    poster_url: Set(None),
                    air_date: Set(None),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let ep1 = episodes::ActiveModel {
                    media_item_id: Set(series_item.id),
                    season_id: Set(season.id),
                    season_number: Set(1),
                    episode_number: Set(1),
                    absolute_number: Set(None),
                    scene_season_number: Set(None),
                    scene_episode_number: Set(None),
                    scene_absolute_number: Set(None),
                    title: Set(Some("Kassa".to_string())),
                    overview: Set(None),
                    air_date: Set(Some("2022-09-21".to_string())),
                    air_timestamp: Set(None),
                    runtime_mins: Set(Some(42)),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let ep2 = episodes::ActiveModel {
                    media_item_id: Set(series_item.id),
                    season_id: Set(season.id),
                    season_number: Set(1),
                    episode_number: Set(2),
                    absolute_number: Set(None),
                    scene_season_number: Set(None),
                    scene_episode_number: Set(None),
                    scene_absolute_number: Set(None),
                    title: Set(Some("That Would Be Me".to_string())),
                    overview: Set(None),
                    air_date: Set(Some("2022-09-21".to_string())),
                    air_timestamp: Set(None),
                    runtime_mins: Set(Some(38)),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                let series_vt = version_targets::ActiveModel {
                    media_item_id: Set(series_item.id),
                    library_id: Set(ser_lib.id),
                    root_folder_id: Set(ser_rf.id),
                    label: Set("Default".to_string()),
                    folder_path: Set("/media/tv/Andor".to_string()),
                    quality_profile_id: Set(Some(qp.id)),
                    monitored: Set(true),
                    monitor_preset: Set("all".to_string()),
                    edition: Set(None),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(true),
                    source_kind: Set("manual".to_string()),
                    file_count: Set(0),
                    total_size_bytes: Set(0),
                    monitored_episode_count: Set(0),
                    available_episode_count: Set(0),
                    missing_monitored_count: Set(0),
                    best_resolution: Set(None),
                    best_hdr: Set(None),
                    cutoff_met: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                for eid in [ep1.id, ep2.id] {
                    version_target_episodes::ActiveModel {
                        version_target_id: Set(series_vt.id),
                        episode_id: Set(eid),
                        monitored: Set(true),
                        has_file: Set(false),
                        cutoff_met: Set(false),
                    }
                    .insert(tx)
                    .await?;
                }

                // Multi-episode WEBRip-1080p file sharing group rank "WEB 1080p" with score 50 < 100 cutoff
                let sf = media_files::ActiveModel {
                    version_target_id: Set(series_vt.id),
                    relative_path: Set("Season 01/Andor.S01E01-E02.1080p.WEBRip.DV.mkv".to_string()),
                    size_bytes: Set(3_500_000_000),
                    part_number: Set(None),
                    resolution: Set(Some("1080p".to_string())),
                    video_codec: Set(Some("hevc".to_string())),
                    hdr_format: Set(Some("DV".to_string())),
                    audio_codec: Set(Some("eac3".to_string())),
                    audio_channels: Set(Some("5.1".to_string())),
                    audio_languages: Set(Some("eng".to_string())),
                    subtitle_languages: Set(None),
                    release_group: Set(Some("GRP".to_string())),
                    quality_source: Set(Some("WEBRip".to_string())),
                    quality_tier: Set(Some("WEBRip-1080p".to_string())),
                    custom_format_score: Set(Some(50)),
                    edition: Set(None),
                    original_filename: Set(Some("Andor.S01E01-E02.1080p.WEBRip.DV.mkv".to_string())),
                    media_info_json: Set(None),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                for eid in [ep1.id, ep2.id] {
                    media_file_episodes::ActiveModel {
                        media_file_id: Set(sf.id),
                        episode_id: Set(eid),
                    }
                    .insert(tx)
                    .await?;
                }

                Ok::<_, sea_orm::DbErr>((movie_vt.id, series_vt.id, ep1.id, ep2.id, sf.id))
            })
        })
        .await
        .unwrap();

    // 1. Movie below cutoff (720p < WEB 1080p), upgrade_allowed = true => cutoff_met = false
    let snap_mov = pools
        .write_tx(|tx| {
            let prof = group_profile.clone();
            Box::pin(async move {
                recompute_target_rollups(tx, VersionTargetId::new(movie_target_id), Some(&prof), None)
                    .await
            })
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(snap_mov.file_count, 1);
    assert_eq!(snap_mov.missing_monitored_count, 0);
    assert_eq!(snap_mov.best_resolution.as_deref(), Some("720p"));
    assert!(!snap_mov.cutoff_met);

    // upgrade_allowed = false => any allowed quality satisfies cutoff_met
    group_profile.upgrade_allowed = false;
    let snap_mov_no_up = pools
        .write_tx(|tx| {
            let prof = group_profile.clone();
            Box::pin(async move {
                recompute_target_rollups(tx, VersionTargetId::new(movie_target_id), Some(&prof), None)
                    .await
            })
        })
        .await
        .unwrap()
        .unwrap();
    assert!(snap_mov_no_up.cutoff_met);
    group_profile.upgrade_allowed = true;

    // 2. Multi-episode S01E01-E02 covers both episodes, shares group rank "WEB 1080p", score 50 < 100
    let snap_ser1 = pools
        .write_tx(|tx| {
            let prof = group_profile.clone();
            Box::pin(async move {
                recompute_target_rollups(tx, VersionTargetId::new(series_target_id), Some(&prof), None)
                    .await
            })
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(snap_ser1.file_count, 1);
    assert_eq!(snap_ser1.monitored_episode_count, 2);
    assert_eq!(snap_ser1.available_episode_count, 2);
    assert_eq!(snap_ser1.missing_monitored_count, 0);
    assert_eq!(snap_ser1.best_resolution.as_deref(), Some("1080p"));
    assert_eq!(snap_ser1.best_hdr.as_deref(), Some("DV"));
    assert!(!snap_ser1.cutoff_met);

    // 3. Upgrade score to 120 >= 100 -> both version_target_episodes and target flip cutoff_met = true
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                let f = media_files::Entity::find_by_id(series_file_id)
                    .one(tx)
                    .await?
                    .unwrap();
                let mut active: media_files::ActiveModel = f.into();
                active.custom_format_score = Set(Some(120));
                active.update(tx).await
            })
        })
        .await
        .unwrap();

    let snap_ser2 = pools
        .write_tx(|tx| {
            let prof = group_profile.clone();
            Box::pin(async move {
                recompute_target_rollups(tx, VersionTargetId::new(series_target_id), Some(&prof), None)
                    .await
            })
        })
        .await
        .unwrap()
        .unwrap();
    assert!(snap_ser2.cutoff_met);

    for eid in [ep1_id, ep2_id] {
        let vte = version_target_episodes::Entity::find_by_id((series_target_id, eid))
            .one(pools.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert!(vte.has_file);
        assert!(vte.cutoff_met);
    }

    // 3b. Unaired (future air_date) and TBA (null air_date) monitored episodes must NOT
    //     count as missing or force cutoff_met = false.
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                let ep1_row = episodes::Entity::find_by_id(ep1_id)
                    .one(tx)
                    .await?
                    .unwrap();
                for (ep_num, air_date) in [(3, Some("2099-01-01".to_string())), (4, None)] {
                    let ep = episodes::ActiveModel {
                        media_item_id: Set(ep1_row.media_item_id),
                        season_id: Set(ep1_row.season_id),
                        season_number: Set(1),
                        episode_number: Set(ep_num),
                        title: Set(Some(format!("Upcoming Ep {ep_num}"))),
                        air_date: Set(air_date),
                        air_timestamp: Set(None),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    version_target_episodes::ActiveModel {
                        version_target_id: Set(series_target_id),
                        episode_id: Set(ep.id),
                        monitored: Set(true),
                        has_file: Set(false),
                        cutoff_met: Set(false),
                    }
                    .insert(tx)
                    .await?;
                }
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .unwrap();

    let snap_ser3 = pools
        .write_tx(|tx| {
            let prof = group_profile.clone();
            Box::pin(async move {
                recompute_target_rollups(tx, VersionTargetId::new(series_target_id), Some(&prof), None)
                    .await
            })
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(snap_ser3.monitored_episode_count, 4);
    assert_eq!(snap_ser3.available_episode_count, 2);
    assert_eq!(snap_ser3.missing_monitored_count, 0);
    assert!(snap_ser3.cutoff_met);

    // 4. Higher tier (Bluray-1080p < WEB 1080p cutoff) MUST still satisfy cutoff_format_score,
    //    and "DV HDR10+" outranks "HDR10+".
    use sea_orm::{ColumnTrait, QueryFilter};
    let (hdr_target_id, hdr_file_id) = pools
        .write_tx(|tx| {
            Box::pin(async move {
                let qp = quality_profiles::Entity::find()
                    .filter(quality_profiles::Column::Name.eq("WEB Group 1080p"))
                    .one(tx)
                    .await?
                    .unwrap();
                let lib = libraries::Entity::find()
                    .filter(libraries::Column::Name.eq("Movies"))
                    .one(tx)
                    .await?
                    .unwrap();
                let rf = root_folders::Entity::find()
                    .filter(root_folders::Column::LibraryId.eq(lib.id))
                    .one(tx)
                    .await?
                    .unwrap();
                let item = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("HDR & Higher Tier Test".to_string()),
                    sort_title: Set("hdr higher tier test".to_string()),
                    year: Set(Some(2025)),
                    status: Set("released".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let target = version_targets::ActiveModel {
                    media_item_id: Set(item.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("Default".to_string()),
                    folder_path: Set("/media/movies/HDR & Higher Tier Test (2025)".to_string()),
                    quality_profile_id: Set(Some(qp.id)),
                    monitored: Set(true),
                    monitor_preset: Set("all".to_string()),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(false),
                    source_kind: Set("manual".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let file_a = media_files::ActiveModel {
                    version_target_id: Set(target.id),
                    relative_path: Set("Movie.Bluray-1080p.HDR10+.mkv".to_string()),
                    size_bytes: Set(4_000_000),
                    quality_tier: Set(Some("Bluray-1080p".to_string())),
                    resolution: Set(Some("1080p".to_string())),
                    hdr_format: Set(Some("HDR10+".to_string())),
                    custom_format_score: Set(Some(0)),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let _file_b = media_files::ActiveModel {
                    version_target_id: Set(target.id),
                    relative_path: Set("Movie.WEBDL-1080p.DV.HDR10+.mkv".to_string()),
                    size_bytes: Set(3_000_000),
                    quality_tier: Set(Some("WEBDL-1080p".to_string())),
                    resolution: Set(Some("1080p".to_string())),
                    hdr_format: Set(Some("DV HDR10+".to_string())),
                    custom_format_score: Set(Some(0)),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>((target.id, file_a.id))
            })
        })
        .await
        .unwrap();

    let snap_hdr = pools
        .write_tx(|tx| {
            let prof = group_profile.clone();
            Box::pin(async move {
                recompute_target_rollups(tx, VersionTargetId::new(hdr_target_id), Some(&prof), None)
                    .await
            })
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(snap_hdr.best_hdr.as_deref(), Some("DV HDR10+"));
    assert!(
        !snap_hdr.cutoff_met,
        "Bluray-1080p with CF score 0 < cutoff_format_score 100 must NOT satisfy cutoff"
    );

    // 5. Rescoring stale media_files.custom_format_score + loading profile in tx
    let snap_rescored = pools
        .write_tx(|tx| {
            let mut prof = group_profile.clone();
            prof.qualities.iter_mut().for_each(|q| q.allowed = true);
            Box::pin(async move {
                let cf = marquee_domain::quality::CustomFormat {
                    id: marquee_domain::CustomFormatId::new(1),
                    name: "Bluray Bonus".to_string(),
                    description: None,
                    category: "Misc".to_string(),
                    include_when_renaming: false,
                    conditions: vec![marquee_domain::quality::FormatCondition {
                        name: "Bluray".to_string(),
                        condition_type: "release_title".to_string(),
                        pattern: "Bluray".to_string(),
                        negate: false,
                        required: true,
                    }],
                    source: "custom".to_string(),
                    external_id: None,
                };
                let rs = marquee_domain::quality::CompiledRuleset::from_custom_formats(&[cf]);
                marquee_db::rollups::recompute_target_rollups_with_options(
                    tx,
                    VersionTargetId::new(hdr_target_id),
                    Some(&prof),
                    Some(&rs),
                    true,
                )
                .await
            })
        })
        .await
        .unwrap()
        .unwrap();
    assert!(snap_rescored.cutoff_met);
    let updated_file = media_files::Entity::find_by_id(hdr_file_id)
        .one(pools.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated_file.custom_format_score, Some(100));
}

#[tokio::test]
async fn rollups_simple_mode_rejects_junk_preserves_seadex_and_isolates_specials() {
    use marquee_db::entities::{
        episodes, media_file_episodes, media_files, quality_profiles, seasons,
        version_target_episodes,
    };
    use marquee_db::rollups::{
        load_domain_quality_profile_in_tx, recompute_target_rollups,
        recompute_target_rollups_with_options,
    };
    use marquee_domain::quality::{QualityProfile, QualityTierConfig, SimpleProfileConfig};
    use marquee_domain::{QualityProfileId, VersionTargetId};

    let (_dir, pools) = open_sqlite_temp().await;
    let now = Utc::now().fixed_offset();

    // 1. Simple mode with ruleset = None must reject junk/3D/bad-group files for cutoff_met
    //    and preserve SeaDex +3000 score on offline rescore when prefer_seadex = true.
    let watch_asap = pools
        .write_tx(|tx| {
            Box::pin(async move {
                let sc = SimpleProfileConfig::default();
                let qp = quality_profiles::ActiveModel {
                    name: Set("Watch ASAP (Movies)".to_string()),
                    media_type: Set("movie".to_string()),
                    mode: Set("simple".to_string()),
                    upgrade_allowed: Set(true),
                    cutoff_quality: Set("WEBDL-1080p".to_string()),
                    min_format_score: Set(0),
                    cutoff_format_score: Set(0),
                    min_upgrade_increment: Set(1),
                    simple_config_json: Set(Some(serde_json::to_string(&sc).unwrap())),
                    source: Set("builtin".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let tiers = [
                    "WEBDL-1080p",
                    "WEBRip-1080p",
                    "Bluray-720p",
                    "WEBDL-720p",
                    "WEBRip-720p",
                    "HDTV-720p",
                    "SD",
                    "Telesync",
                    "CAM",
                ];
                for (idx, q) in tiers.iter().enumerate() {
                    marquee_db::entities::quality_profile_items::ActiveModel {
                        quality_profile_id: Set(qp.id),
                        quality_name: Set((*q).to_string()),
                        allowed: Set(true),
                        position: Set(idx as i32),
                        group_name: Set(
                            marquee_domain::quality::simple_stage_group_for_tier("movie", q)
                                .map(str::to_string),
                        ),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                }
                Ok::<_, sea_orm::DbErr>(qp)
            })
        })
        .await
        .unwrap();

    let (junk_vt_id, seadex_vt_id, seadex_file_id, series_vt_id) = pools
        .write_tx(|tx| {
            let prof_id = watch_asap.id;
            Box::pin(async move {
                let lib = libraries::ActiveModel {
                    name: Set("Rollup Hardening".to_string()),
                    media_type: Set("movie".to_string()),
                    default_quality_profile_id: Set(Some(prof_id)),
                    scan_quality_profile_mode: Set("library_default".to_string()),
                    default_monitor_preset: Set("all".to_string()),
                    default_minimum_availability: Set("released".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let rf = root_folders::ActiveModel {
                    library_id: Set(lib.id),
                    path: Set("/media/rollup-hardening".to_string()),
                    is_default: Set(true),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                // Movie 1: 3D junk release by known bad group YTS -> must NOT meet Simple cutoff
                let m1 = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("Junk Movie".to_string()),
                    sort_title: Set("junk movie".to_string()),
                    status: Set("released".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let vt1 = version_targets::ActiveModel {
                    media_item_id: Set(m1.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("Default".to_string()),
                    folder_path: Set("Junk Movie (2025)".to_string()),
                    quality_profile_id: Set(Some(prof_id)),
                    monitored: Set(true),
                    monitor_preset: Set("all".to_string()),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(false),
                    source_kind: Set("manual".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                media_files::ActiveModel {
                    version_target_id: Set(vt1.id),
                    relative_path: Set("Junk.Movie.2025.1080p.WEBDL.3D-YTS.mkv".to_string()),
                    size_bytes: Set(2_000_000_000),
                    resolution: Set(Some("1080p".to_string())),
                    quality_tier: Set(Some("WEBDL-1080p".to_string())),
                    custom_format_score: Set(Some(50)),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                // Movie 2: Anime archival SeaDex-scored file
                let m2 = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("Anime Movie".to_string()),
                    sort_title: Set("anime movie".to_string()),
                    status: Set("released".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let vt2 = version_targets::ActiveModel {
                    media_item_id: Set(m2.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("Default".to_string()),
                    folder_path: Set("Anime Movie (2025)".to_string()),
                    quality_profile_id: Set(Some(prof_id)),
                    monitored: Set(true),
                    monitor_preset: Set("all".to_string()),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(false),
                    source_kind: Set("manual".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let f2 = media_files::ActiveModel {
                    version_target_id: Set(vt2.id),
                    relative_path: Set("Anime.Movie.2025.1080p.BluRay.10bit.FLAC-SCY.mkv".to_string()),
                    size_bytes: Set(5_000_000_000),
                    resolution: Set(Some("1080p".to_string())),
                    quality_tier: Set(Some("Bluray-1080p".to_string())),
                    custom_format_score: Set(Some(3250)),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                // Series with 1 monitored aired S01E01 (has cutoff file), 1 unmonitored S01E02 (has file),
                // and 1 unmonitored Season 0 special (has low-quality file)
                let tv_lib = libraries::ActiveModel {
                    name: Set("TV Rollup".to_string()),
                    media_type: Set("series".to_string()),
                    scan_quality_profile_mode: Set("none".to_string()),
                    default_monitor_preset: Set("all".to_string()),
                    default_minimum_availability: Set("released".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let tv_rf = root_folders::ActiveModel {
                    library_id: Set(tv_lib.id),
                    path: Set("/media/tv-rollup".to_string()),
                    is_default: Set(true),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let show = media_items::ActiveModel {
                    media_type: Set("series".to_string()),
                    title: Set("Specials Show".to_string()),
                    sort_title: Set("specials show".to_string()),
                    status: Set("continuing".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let s0 = seasons::ActiveModel {
                    media_item_id: Set(show.id),
                    season_number: Set(0),
                    name: Set(Some("Specials".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let s1 = seasons::ActiveModel {
                    media_item_id: Set(show.id),
                    season_number: Set(1),
                    name: Set(Some("Season 1".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let ep_sp = episodes::ActiveModel {
                    media_item_id: Set(show.id),
                    season_id: Set(s0.id),
                    season_number: Set(0),
                    episode_number: Set(1),
                    air_date: Set(Some("2024-01-01".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let ep1 = episodes::ActiveModel {
                    media_item_id: Set(show.id),
                    season_id: Set(s1.id),
                    season_number: Set(1),
                    episode_number: Set(1),
                    air_date: Set(Some("2024-01-02".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let ep2 = episodes::ActiveModel {
                    media_item_id: Set(show.id),
                    season_id: Set(s1.id),
                    season_number: Set(1),
                    episode_number: Set(2),
                    air_date: Set(Some("2024-01-09".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let vt_tv = version_targets::ActiveModel {
                    media_item_id: Set(show.id),
                    library_id: Set(tv_lib.id),
                    root_folder_id: Set(tv_rf.id),
                    label: Set("Default".to_string()),
                    folder_path: Set("Specials Show".to_string()),
                    monitored: Set(true),
                    monitor_preset: Set("all".to_string()),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(true),
                    source_kind: Set("manual".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                for (eid, mon) in [(ep_sp.id, false), (ep1.id, true), (ep2.id, false)] {
                    version_target_episodes::ActiveModel {
                        version_target_id: Set(vt_tv.id),
                        episode_id: Set(eid),
                        monitored: Set(mon),
                        has_file: Set(false),
                        cutoff_met: Set(false),
                    }
                    .insert(tx)
                    .await?;
                }
                // Attach good 1080p file to ep1 & ep2, and 480p SD file to unmonitored special ep_sp.
                let f_ep1 = media_files::ActiveModel {
                    version_target_id: Set(vt_tv.id),
                    relative_path: Set("Season 01/Show.S01E01.1080p.WEBDL.mkv".to_string()),
                    size_bytes: Set(1_000_000),
                    resolution: Set(Some("1080p".to_string())),
                    quality_tier: Set(Some("WEBDL-1080p".to_string())),
                    custom_format_score: Set(Some(100)),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let f_ep2 = media_files::ActiveModel {
                    version_target_id: Set(vt_tv.id),
                    relative_path: Set("Season 01/Show.S01E02.1080p.WEBDL.mkv".to_string()),
                    size_bytes: Set(1_000_000),
                    resolution: Set(Some("1080p".to_string())),
                    quality_tier: Set(Some("WEBDL-1080p".to_string())),
                    custom_format_score: Set(Some(100)),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let f_sp = media_files::ActiveModel {
                    version_target_id: Set(vt_tv.id),
                    relative_path: Set("Specials/Show.S00E01.SD.mkv".to_string()),
                    size_bytes: Set(500_000),
                    resolution: Set(Some("480p".to_string())),
                    quality_tier: Set(Some("SD".to_string())),
                    custom_format_score: Set(Some(0)),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                for (fid, eid) in [(f_ep1.id, ep1.id), (f_ep2.id, ep2.id), (f_sp.id, ep_sp.id)] {
                    media_file_episodes::ActiveModel {
                        media_file_id: Set(fid),
                        episode_id: Set(eid),
                    }
                    .insert(tx)
                    .await?;
                }

                Ok::<_, sea_orm::DbErr>((vt1.id, vt2.id, f2.id, vt_tv.id))
            })
        })
        .await
        .unwrap();

    // Check 1: Simple mode rejects 3D/YTS file even with ruleset = None.
    let junk_snap = pools
        .write_tx(|tx| {
            let prof_id = QualityProfileId::new(watch_asap.id);
            Box::pin(async move {
                let prof = load_domain_quality_profile_in_tx(tx, prof_id)
                    .await?
                    .unwrap();
                recompute_target_rollups(tx, VersionTargetId::new(junk_vt_id), Some(&prof), None)
                    .await
            })
        })
        .await
        .unwrap()
        .unwrap();
    assert!(
        !junk_snap.cutoff_met,
        "Simple mode must reject 3D/YTS junk file for cutoff_met"
    );

    // Check 2: Offline rescore with prefer_seadex preserves SeaDex +3000 score.
    let seadex_prof = QualityProfile {
        id: QualityProfileId::new(999),
        name: "Anime Archival".to_string(),
        media_type: "anime".to_string(),
        language: "any".to_string(),
        upgrade_allowed: true,
        cutoff_quality: "Bluray-1080p".to_string(),
        min_format_score: 0,
        cutoff_format_score: 0,
        min_upgrade_increment: 1,
        qualities: vec![QualityTierConfig {
            name: "Bluray-1080p".to_string(),
            allowed: true,
            min_mb_per_min: None,
            max_mb_per_min: None,
            preferred_mb_per_min: None,
            group: None,
        }],
        format_scores: Default::default(),
        source: "simple".to_string(),
        external_id: None,
        simple_config: SimpleProfileConfig::for_anime_preset("archival_bd"),
    };
    let seadex_snap = pools
        .write_tx(|tx| {
            let prof = seadex_prof.clone();
            Box::pin(async move {
                recompute_target_rollups_with_options(
                    tx,
                    VersionTargetId::new(seadex_vt_id),
                    Some(&prof),
                    None,
                    true,
                )
                .await
            })
        })
        .await
        .unwrap()
        .unwrap();
    assert!(seadex_snap.cutoff_met);
    let seadex_file_after = media_files::Entity::find_by_id(seadex_file_id)
        .one(pools.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        seadex_file_after.custom_format_score,
        Some(3250),
        "offline rescore must preserve SeaDex bonus when prefer_seadex is enabled"
    );

    // Check 3: Series rollup keeps available_episode_count <= monitored_episode_count
    // and ignores unmonitored Season 0 special.
    let tv_prof = QualityProfile {
        id: QualityProfileId::new(998),
        name: "TV 1080p".to_string(),
        media_type: "series".to_string(),
        language: "any".to_string(),
        upgrade_allowed: true,
        cutoff_quality: "WEBDL-1080p".to_string(),
        min_format_score: 0,
        cutoff_format_score: 0,
        min_upgrade_increment: 1,
        qualities: vec![
            QualityTierConfig {
                name: "WEBDL-1080p".to_string(),
                allowed: true,
                min_mb_per_min: None,
                max_mb_per_min: None,
                preferred_mb_per_min: None,
                group: None,
            },
            QualityTierConfig {
                name: "SD".to_string(),
                allowed: true,
                min_mb_per_min: None,
                max_mb_per_min: None,
                preferred_mb_per_min: None,
                group: None,
            },
        ],
        format_scores: Default::default(),
        source: "custom".to_string(),
        external_id: None,
        simple_config: None,
    };
    let tv_snap = pools
        .write_tx(|tx| {
            let prof = tv_prof.clone();
            Box::pin(async move {
                recompute_target_rollups(tx, VersionTargetId::new(series_vt_id), Some(&prof), None)
                    .await
            })
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(tv_snap.monitored_episode_count, 1);
    assert_eq!(
        tv_snap.available_episode_count, 1,
        "available_episode_count must not exceed monitored_episode_count due to unmonitored eps/specials"
    );
    assert_eq!(tv_snap.missing_monitored_count, 0);
    assert!(tv_snap.cutoff_met);
}

#[tokio::test]
async fn rollups_advanced_offline_rescore_applies_blocking_cf_and_score_reductions() {
    use marquee_db::entities::{libraries, media_files, media_items, root_folders, version_targets};
    use marquee_db::DbPools;
    use marquee_db::rollups::recompute_target_rollups_with_options;
    use marquee_domain::quality::{CompiledRuleset, CustomFormat, FormatCondition, QualityProfile};
    use marquee_domain::{CustomFormatId, QualityProfileId, VersionTargetId};
    use std::collections::BTreeMap;

    let pools = DbPools::connect_and_migrate("sqlite::memory:").await.unwrap();
    let now = Utc::now().fixed_offset();

    let (vt_id, file_id) = pools
        .write_tx(|tx| {
            Box::pin(async move {
                let lib = libraries::ActiveModel {
                    name: Set("Movies".to_string()),
                    media_type: Set("movie".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let rf = root_folders::ActiveModel {
                    library_id: Set(lib.id),
                    path: Set("/movies".to_string()),
                    is_default: Set(true),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let m = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("Blocking CF Movie".to_string()),
                    sort_title: Set("blocking cf movie".to_string()),
                    status: Set("released".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let vt = version_targets::ActiveModel {
                    media_item_id: Set(m.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("Default".to_string()),
                    folder_path: Set("Blocking CF Movie (2024)".to_string()),
                    monitored: Set(true),
                    monitor_preset: Set("all".to_string()),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(false),
                    source_kind: Set("manual".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let f = media_files::ActiveModel {
                    version_target_id: Set(vt.id),
                    relative_path: Set("Blocking.CF.Movie.2024.1080p.WEB-DL.x265-LQGRP.mkv".to_string()),
                    original_filename: Set(Some("Blocking.CF.Movie.2024.1080p.WEB-DL.x265-LQGRP.mkv".to_string())),
                    size_bytes: Set(2_000_000_000),
                    resolution: Set(Some("1080p".to_string())),
                    quality_tier: Set(Some("WEBDL-1080p".to_string())),
                    custom_format_score: Set(Some(1950)),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>((vt.id, f.id))
            })
        })
        .await
        .unwrap();

    // 1. Adding a -10000 blocking CF must overwrite stale score (1950 -> -10000) & clear cutoff_met.
    let lq_cf = CustomFormat {
        id: CustomFormatId::new(501),
        name: "LQ".to_string(),
        description: None,
        category: "unwanted".to_string(),
        include_when_renaming: false,
        conditions: vec![FormatCondition {
            name: "LQ group".to_string(),
            condition_type: "release_group".to_string(),
            pattern: "^LQGRP$".to_string(),
            negate: false,
            required: true,
        }],
        source: "custom".to_string(),
        external_id: None,
    };
    let ruleset = CompiledRuleset::from_custom_formats(&[lq_cf]);
    let mut prof = QualityProfile {
        id: QualityProfileId::new(501),
        name: "Adv 1080p".to_string(),
        media_type: "movie".to_string(),
        language: "any".to_string(),
        upgrade_allowed: true,
        cutoff_quality: "WEBDL-1080p".to_string(),
        min_format_score: 0,
        cutoff_format_score: 1000,
        min_upgrade_increment: 1,
        qualities: marquee_domain::quality::default_all_tiers(true),
        format_scores: BTreeMap::from([(CustomFormatId::new(501), -10000)]),
        source: "custom".to_string(),
        external_id: None,
        simple_config: None,
    };

    let snap_blocked = pools
        .write_tx(|tx| {
            let p = prof.clone();
            let rs = ruleset.clone();
            Box::pin(async move {
                recompute_target_rollups_with_options(
                    tx,
                    VersionTargetId::new(vt_id),
                    Some(&p),
                    Some(&rs),
                    true,
                )
                .await
            })
        })
        .await
        .unwrap()
        .unwrap();
    assert!(!snap_blocked.cutoff_met, "blocking CF -10000 must clear cutoff_met");
    let f_blocked = media_files::Entity::find_by_id(file_id)
        .one(pools.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(f_blocked.custom_format_score, Some(-10000));

    // 2. Removing a previously scored CF (1950 -> 0 with cutoff 1000) must also overwrite stale 1950.
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                let mut am: media_files::ActiveModel = media_files::Entity::find_by_id(file_id)
                    .one(tx)
                    .await?
                    .unwrap()
                    .into();
                am.custom_format_score = Set(Some(1950));
                am.update(tx).await?;
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .unwrap();
    // Keep a positive CF (502 -> +1500) that this file does not match so cutoff_format_score=1000
    // remains reachable while the previously scored CF is removed (1950 -> 0).
    let other_cf = CustomFormat {
        id: CustomFormatId::new(502),
        name: "Remux Tier 01".to_string(),
        description: None,
        category: "release_group".to_string(),
        include_when_renaming: false,
        conditions: vec![FormatCondition {
            name: "Tier01 group".to_string(),
            condition_type: "release_group".to_string(),
            pattern: "^TIER01$".to_string(),
            negate: false,
            required: true,
        }],
        source: "custom".to_string(),
        external_id: None,
    };
    prof.format_scores = BTreeMap::from([(CustomFormatId::new(502), 1500)]);
    let other_rs = CompiledRuleset::from_custom_formats(&[other_cf]);
    let snap_reduced = pools
        .write_tx(|tx| {
            let p = prof.clone();
            let rs = other_rs.clone();
            Box::pin(async move {
                recompute_target_rollups_with_options(
                    tx,
                    VersionTargetId::new(vt_id),
                    Some(&p),
                    Some(&rs),
                    true,
                )
                .await
            })
        })
        .await
        .unwrap()
        .unwrap();
    assert!(!snap_reduced.cutoff_met, "removing CF must lower score below cutoff 1000");
    let f_reduced = media_files::Entity::find_by_id(file_id)
        .one(pools.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(f_reduced.custom_format_score, Some(0));
}

