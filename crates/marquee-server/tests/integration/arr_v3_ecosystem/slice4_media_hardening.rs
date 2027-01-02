//! Regression tests for Slice 4 Wave 4C (media add/editor safety, root confinement, strict bulk
//! IDs, per-episode cutoff projection, Season 0 stats exclusion, and media audit logs).

use super::*;
use marquee_core::{
    CreateVersionTargetInput, SaveQualityProfileInput, UpsertMovieInput, UpsertSeriesInput,
};
use marquee_db::migration::sea_orm::EntityTrait;
use marquee_domain::quality::{CANONICAL_QUALITIES, QualityTierConfig};
use marquee_domain::{
    EpisodeOrdering, ExternalIdProvider, ProfileMode, SeriesType, SourceKind, VirtualMediaType,
};

async fn create_lib_with_two_roots(
    dir: &TempDir,
    runtime: &AppRuntime,
    name: &str,
    r1_name: &str,
    r2_name: &str,
    media_type: MediaType,
) -> marquee_core::LibraryView {
    let r1 = dir.path().join(r1_name);
    let r2 = dir.path().join(r2_name);
    std::fs::create_dir_all(&r1).unwrap();
    std::fs::create_dir_all(&r2).unwrap();
    runtime
        .libraries
        .create(CreateLibraryInput {
            name: name.to_string(),
            media_type,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: false,
            enabled: true,
            is_default: false,
            root_folders: vec![
                r1.to_string_lossy().to_string(),
                r2.to_string_lossy().to_string(),
            ],
            default_tag_ids: vec![],
        })
        .await
        .unwrap()
}

fn default_tiers() -> Vec<QualityTierConfig> {
    CANONICAL_QUALITIES
        .iter()
        .map(|q| QualityTierConfig {
            name: (*q).to_string(),
            allowed: true,
            min_mb_per_min: None,
            max_mb_per_min: None,
            preferred_mb_per_min: None,
            group: None,
        })
        .collect()
}

#[tokio::test]
async fn wave4c_media_add_safety_editor_moves_bulk_ids_and_audits() {
    let (dir, runtime, app, _admin, admin_key) =
        boot_admin_env("slice4_wave4c.sqlite", ProxyConfig::default()).await;

    let movie_lib =
        create_lib_with_two_roots(&dir, &runtime, "Movies", "m_r1", "m_r2", MediaType::Movie).await;
    let tv_lib_1 =
        create_lib_with_two_roots(&dir, &runtime, "TV 1", "tv1_r1", "tv1_r2", MediaType::Series)
            .await;
    let tv_lib_2 =
        create_lib_with_two_roots(&dir, &runtime, "TV 2", "tv2_r1", "tv2_r2", MediaType::Series)
            .await;

    let movie_r1 = movie_lib.root_folders[0].path.clone();
    let movie_r2 = movie_lib.root_folders[1].path.clone();
    let tv_r1 = tv_lib_1.root_folders[0].path.clone();
    let tv_r2 = tv_lib_1.root_folders[1].path.clone();

    let tag = runtime.tags.create("4k").await.unwrap();
    let series_qp = runtime
        .quality
        .create_profile(SaveQualityProfileInput {
            default_label: None,
            name: "SeriesOnly4C".into(),
            media_type: VirtualMediaType::Series,
            language: "any".into(),
            mode: ProfileMode::Advanced,
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".into(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: default_tiers(),
            format_scores: Default::default(),
            simple_config: None,
        })
        .await
        .unwrap();

    // 1. POST /movie rejects path == root, escaping path, unknown tag, incompatible profile BEFORE catalog upsert.
    let items_before = marquee_db::entities::media_items::Entity::find()
        .all(runtime.db.read().conn())
        .await
        .unwrap()
        .len();
    for bad_payload in [
        json!({ "title": "RootEq", "tmdbId": 550001, "path": movie_r1 }),
        json!({ "title": "DotSeg", "tmdbId": 550006, "path": format!("{movie_r1}/.") }),
        json!({ "title": "OutFolder", "tmdbId": 550007, "rootFolderPath": movie_r1, "folder": "/etc/passwd" }),
        json!({ "title": "Escape", "tmdbId": 550002, "path": "/nonexistent/outside/Escape (2024)" }),
        json!({ "title": "BadTag", "tmdbId": 550003, "rootFolderPath": movie_r1, "tags": [999_999] }),
        json!({ "title": "BadProf", "tmdbId": 550004, "rootFolderPath": movie_r1, "qualityProfileId": series_qp.id.as_i64() }),
        json!({ "title": "NegTag", "tmdbId": 550005, "rootFolderPath": movie_r1, "tags": [-1] }),
    ] {
        let (st, _) = arr_req(
            &app,
            Method::POST,
            "/radarr/api/v3/movie",
            Some(&admin_key),
            Some(bad_payload.clone()),
        )
        .await;
        assert!(
            st == StatusCode::BAD_REQUEST || st == StatusCode::NOT_FOUND,
            "expected 400/404 for {bad_payload}, got {st}"
        );
    }
    let items_after_bad = marquee_db::entities::media_items::Entity::find()
        .all(runtime.db.read().conn())
        .await
        .unwrap()
        .len();
    assert_eq!(items_before, items_after_bad, "failed POST /movie must not leave orphan media_items");

    // 2. Duplicate POST /movie in /radarr returns 400 without overwriting existing catalog title.
    let existing_movie = runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Original Title".into(),
            year: Some(2024),
            overview: Some("Keep me".into()),
            status: Some("Released".into()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(120),
            content_rating: None,
            original_language: Some("en".into()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "551001".into())],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();
    let m_target = runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: existing_movie.id,
            library_id: movie_lib.id,
            root_folder_id: movie_lib.root_folders[0].id,
            label: "Default".into(),
            folder_path: "Original Title (2024)".into(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![tag.id],
            inherit_library_defaults: true,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();
    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/movie",
        Some(&admin_key),
        Some(json!({
            "title": "Overwritten Title",
            "tmdbId": 551001,
            "rootFolderPath": movie_r1,
            "overview": "CLOBBERED"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let reloaded = runtime.catalog.get_item(existing_movie.id).await.unwrap();
    assert_eq!(reloaded.title, "Original Title");
    assert_eq!(reloaded.overview.as_deref(), Some("Keep me"));

    // 3. PUT /movie/editor with moveFiles: true actually moves files on disk and updates root_folder_id.
    let src_movie = dir.path().join("Original.Title.2024.1080p.BluRay.mkv");
    std::fs::write(&src_movie, vec![7u8; 512]).unwrap();
    let imported_m = runtime
        .importer
        .import_file(ImportFileRequest {
            source_path: src_movie,
            version_target_id: m_target.summary.id,
            episode_ids: vec![],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: Some("Original.Title.2024.1080p.BluRay".into()),
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();
    let old_movie_path = imported_m.destination_path.clone();
    assert!(old_movie_path.exists());

    // Invalid applyTags returns 400 and preserves existing tags.
    let (st, _) = arr_req(
        &app,
        Method::PUT,
        "/radarr/api/v3/movie/editor",
        Some(&admin_key),
        Some(json!({
            "movieIds": [m_target.summary.id.as_i64()],
            "tags": [],
            "applyTags": "bogus"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let check_m = runtime.targets.get_target(m_target.summary.id).await.unwrap();
    assert_eq!(check_m.summary.tag_ids, vec![tag.id]);

    // Bulk delete with mixed invalid ID rejects and preserves target.
    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        "/radarr/api/v3/movie/editor",
        Some(&admin_key),
        Some(json!({
            "movieIds": [m_target.summary.id.as_i64(), -1, "bad"],
            "deleteFiles": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(old_movie_path.exists());

    // Real move to movie_r2!
    let (st, moved) = arr_req(
        &app,
        Method::PUT,
        "/radarr/api/v3/movie/editor",
        Some(&admin_key),
        Some(json!({
            "movieIds": [m_target.summary.id.as_i64()],
            "rootFolderPath": movie_r2,
            "moveFiles": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "PUT /movie/editor move failed: {moved}");
    assert_eq!(moved[0]["rootFolderPath"], movie_r2);
    let expected_new_movie = std::path::Path::new(&movie_r2)
        .join("Original Title (2024)")
        .join(&imported_m.media_file.relative_path);
    assert!(!old_movie_path.exists(), "old movie file should have been moved");
    assert!(expected_new_movie.exists(), "new movie file should exist at {}", expected_new_movie.display());

    // 4. Series: Season 0 excluded from totalEpisodeCount; PUT /episode/monitor strict 4-case & atomicity.
    let s1 = runtime
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Series 4C".into(),
            year: Some(2024),
            overview: None,
            status: None,
            poster_url: None,
            backdrop_url: None,
            runtime_mins: None,
            content_rating: None,
            original_language: None,
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: None,
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::Tvdb, "883001".into())],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();
    runtime
        .catalog
        .sync_seasons_and_episodes(
            s1.id,
            vec![
                UpsertSeasonInput {
                    season_number: 0,
                    name: Some("Specials".into()),
                    overview: None,
                    poster_url: None,
                    air_date: None,
                    episodes: vec![UpsertEpisodeInput {
                        tvdb_id: None,
                        episode_number: 1,
                        title: Some("Special 1".into()),
                        overview: None,
                        air_date: Some("2024-01-01".into()),
                        air_timestamp: None,
                        runtime_mins: Some(20),
                        absolute_number: None,
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                    }],
                },
                UpsertSeasonInput {
                    season_number: 1,
                    name: Some("Season 1".into()),
                    overview: None,
                    poster_url: None,
                    air_date: None,
                    episodes: vec![UpsertEpisodeInput {
                        tvdb_id: None,
                        episode_number: 1,
                        title: Some("Ep 1".into()),
                        overview: None,
                        air_date: Some("2024-01-02".into()),
                        air_timestamp: None,
                        runtime_mins: Some(45),
                        absolute_number: Some(1),
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                    }],
                },
            ],
            None,
        )
        .await
        .unwrap();
    let t_s1 = runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: s1.id,
            library_id: tv_lib_1.id,
            root_folder_id: tv_lib_1.root_folders[0].id,
            label: "Default".into(),
            folder_path: "Series 4C (2024)".into(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: true,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: true,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();
    let ep1_id = t_s1
        .episodes
        .iter()
        .find(|e| e.season_number == 1)
        .unwrap()
        .episode_id
        .as_i64();

    let s2 = runtime
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Series 4C Lib2".into(),
            year: Some(2024),
            overview: None,
            status: None,
            poster_url: None,
            backdrop_url: None,
            runtime_mins: None,
            content_rating: None,
            original_language: None,
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: None,
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::Tvdb, "883002".into())],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();
    runtime
        .catalog
        .sync_seasons_and_episodes(
            s2.id,
            vec![UpsertSeasonInput {
                season_number: 1,
                name: Some("Season 1".into()),
                overview: None,
                poster_url: None,
                air_date: None,
                episodes: vec![UpsertEpisodeInput {
                    tvdb_id: None,
                    episode_number: 1,
                    title: Some("Lib2 Ep1".into()),
                    overview: None,
                    air_date: Some("2024-01-03".into()),
                    air_timestamp: None,
                    runtime_mins: Some(45),
                    absolute_number: Some(1),
                    scene_season_number: None,
                    scene_episode_number: None,
                    scene_absolute_number: None,
                }],
            }],
            None,
        )
        .await
        .unwrap();
    let t_s2 = runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: s2.id,
            library_id: tv_lib_2.id,
            root_folder_id: tv_lib_2.root_folders[0].id,
            label: "Default".into(),
            folder_path: "Series 4C Lib2 (2024)".into(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: true,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: true,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();
    let lib2_ep1_id = t_s2.episodes[0].episode_id.as_i64();

    // Season 0 excluded from series statistics.totalEpisodeCount.
    let (st, s_json) = arr_req(
        &app,
        Method::GET,
        &format!("/sonarr/api/v3/series/{}", t_s1.summary.id.as_i64()),
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(s_json["statistics"]["totalEpisodeCount"], 1);

    // Wrong-scope /radarr/api/v3/episode/monitor -> 400.
    let (st, _) = arr_req(
        &app,
        Method::PUT,
        "/radarr/api/v3/episode/monitor",
        Some(&admin_key),
        Some(json!({ "episodeIds": [ep1_id], "monitored": false })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 4-case IDs: empty, invalid, missing, foreign cross-library -> zero partial mutations.
    for (body, expected) in [
        (json!({ "episodeIds": [], "monitored": false }), StatusCode::BAD_REQUEST),
        (json!({ "episodeIds": [-1, 0], "monitored": false }), StatusCode::BAD_REQUEST),
        (json!({ "episodeIds": [999_999_999], "monitored": false }), StatusCode::NOT_FOUND),
        (json!({ "episodeIds": [ep1_id, 999_999_999], "monitored": false }), StatusCode::NOT_FOUND),
    ] {
        let (st, _) = arr_req(
            &app,
            Method::PUT,
            "/sonarr/api/v3/episode/monitor",
            Some(&admin_key),
            Some(body),
        )
        .await;
        assert_eq!(st, expected);
    }
    let (st, _) = arr_req(
        &app,
        Method::PUT,
        &format!("/arr/library/{}/api/v3/episode/monitor", tv_lib_1.id.as_i64()),
        Some(&admin_key),
        Some(json!({ "episodeIds": [ep1_id, lib2_ep1_id], "monitored": false })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let ep1_after = runtime.targets.get_target(t_s1.summary.id).await.unwrap();
    assert!(
        ep1_after
            .episodes
            .iter()
            .find(|e| e.episode_id.as_i64() == ep1_id)
            .unwrap()
            .monitored,
        "ep1 must remain monitored after failed atomic batch"
    );

    // Duplicates deduplicate cleanly and succeed.
    let (st, mon_ok) = arr_req(
        &app,
        Method::PUT,
        "/sonarr/api/v3/episode/monitor",
        Some(&admin_key),
        Some(json!({ "episodeIds": [ep1_id, ep1_id], "monitored": false })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(mon_ok.as_array().unwrap().len(), 1);

    // Series editor real moveFiles: true check.
    let _ = (tv_r1, tv_r2);
    let (st, s_moved) = arr_req(
        &app,
        Method::PUT,
        "/sonarr/api/v3/series/editor",
        Some(&admin_key),
        Some(json!({
            "seriesIds": [t_s1.summary.id.as_i64()],
            "rootFolderPath": tv_lib_1.root_folders[1].path,
            "moveFiles": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(s_moved[0]["rootFolderPath"], tv_lib_1.root_folders[1].path);

    // Comma-separated ?movieId=1,2 does not dump full library, and invalid CSV tokens return 400.
    let (st, mf_filtered) = arr_req(
        &app,
        Method::GET,
        &format!("/radarr/api/v3/moviefile?movieId={},{}", m_target.summary.id.as_i64(), m_target.summary.id.as_i64()),
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(mf_filtered.as_array().unwrap().len(), 1);
    for bad_q in ["?movieId=1,bad", "?movieId=1,", "?movieId=1,-2"] {
        let (st, _) = arr_req(
            &app,
            Method::GET,
            &format!("/radarr/api/v3/moviefile{bad_q}"),
            Some(&admin_key),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "expected 400 for {bad_q}");
    }

    // Bulk file delete rejects invalid mixed IDs and preserves file.
    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        "/radarr/api/v3/moviefile/bulk",
        Some(&admin_key),
        Some(json!({ "movieFileIds": [imported_m.media_file.id.as_i64(), -5] })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(expected_new_movie.exists());

    // Audit entries emitted for bulk edit & episode monitor.
    let audits = marquee_db::entities::audit_logs::Entity::find()
        .all(runtime.db.read().conn())
        .await
        .unwrap();
    assert!(audits.iter().any(|a| a.event_type == "media.targets_bulk_edited"));
    assert!(audits.iter().any(|a| a.event_type == "media.episodes_monitored"));
}
