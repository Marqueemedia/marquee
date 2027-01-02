//! Wave 1B RBAC/scope isolation, Wave 3A ecosystem parity, Seerr case-insensitive routes, presets, and nzb360 tests.

use super::*;
use axum::body::Body;
use axum::http::Request;
use http_body_util::BodyExt;
use marquee_core::{CreateVersionTargetInput, UpsertMovieInput};
use marquee_domain::{ExternalIdProvider, SourceKind};
use tower::ServiceExt;
use crate::common::send;

#[tokio::test]
async fn wave_1b_arr_v3_rbac_and_scope_isolation() {
    use marquee_core::{EnqueueJobRequest, JOB_CONFIG_BACKUP, SaveIndexerInput};
    use marquee_domain::{FreeleechMode, IndexerProtocol, QueueClass};

    let (dir, runtime, app, admin, admin_key) =
        boot_admin_env("arr_v3_wave1b.sqlite", ProxyConfig::default()).await;

    let movies_root = dir.path().join("movies_w1b");
    let tv_root = dir.path().join("tv_w1b");
    std::fs::create_dir_all(&movies_root).unwrap();
    std::fs::create_dir_all(&tv_root).unwrap();

    let _movie_lib = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "Movies W1B".to_string(),
            media_type: MediaType::Movie,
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
            root_folders: vec![movies_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let _tv_lib = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "TV W1B".to_string(),
            media_type: MediaType::Series,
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
            root_folders: vec![tv_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    // Scoped key with library.view + library.manage + library.delete (NO queue.manage, NO system.settings).
    let (_, lib_key) = runtime
        .auth
        .create_api_key(
            admin.user_id,
            "LibOnly",
            Some(vec![
                "library.view".to_string(),
                "library.manage".to_string(),
                "library.delete".to_string(),
            ]),
        )
        .await
        .unwrap();

    // 1. Non-library system jobs (config_backup) are hidden from /command and /command/{id} without system.settings.
    let backup_job = runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_CONFIG_BACKUP.to_string(),
            queue_class: QueueClass::DiskIo,
            dedup_key: None,
            priority: 5,
            payload: json!({ "arr_command": "Backup", "arr_scope": "radarr" }),
            max_attempts: 1,
            created_by_user_id: Some(admin.user_id),
        })
        .await
        .unwrap();

    let (st, cmds) = arr_req(&app, Method::GET, "/radarr/api/v3/command", Some(&lib_key), None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        cmds.as_array()
            .unwrap()
            .iter()
            .all(|c| c["id"].as_i64() != Some(backup_job.job_id.as_i64())),
        "config_backup job must be hidden from non-system.settings callers"
    );
    let (st, _) = arr_req(
        &app,
        Method::GET,
        &format!("/radarr/api/v3/command/{}", backup_job.job_id.as_i64()),
        Some(&lib_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = arr_req(
        &app,
        Method::GET,
        &format!("/radarr/api/v3/command/{}", backup_job.job_id.as_i64()),
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 2. Queue/search commands require queue.manage.
    for cmd_name in [
        "DownloadedMoviesScan",
        "DownloadedEpisodesScan",
        "RefreshMonitoredDownloads",
        "RssSync",
        "MoviesSearch",
        "MissingMoviesSearch",
        "SeriesSearch",
        "SeasonSearch",
        "EpisodeSearch",
        "MissingEpisodeSearch",
    ] {
        let (st, _) = arr_req(
            &app,
            Method::POST,
            "/radarr/api/v3/command",
            Some(&lib_key),
            Some(json!({ "name": cmd_name })),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{cmd_name} must require queue.manage");
    }

    // 3. add_movie / add_series with searchFor* requires queue.manage.
    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/movie",
        Some(&lib_key),
        Some(json!({
            "title": "Blocked Search Movie",
            "year": 2024,
            "tmdbId": 999111,
            "rootFolderPath": movies_root.to_string_lossy(),
            "addOptions": { "searchForMovie": true }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/sonarr/api/v3/series",
        Some(&lib_key),
        Some(json!({
            "title": "Blocked Search Series",
            "year": 2024,
            "tvdbId": 999222,
            "rootFolderPath": tv_root.to_string_lossy(),
            "addOptions": { "searchForCutoffUnmetEpisodes": true }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 4. /health requires system.settings; /diskspace omits data_dir & out-of-scope roots for non-admins.
    let (st, _) = arr_req(&app, Method::GET, "/radarr/api/v3/health", Some(&lib_key), None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = arr_req(&app, Method::GET, "/radarr/api/v3/health", Some(&admin_key), None).await;
    assert_eq!(st, StatusCode::OK);

    let (st, disks) =
        arr_req(&app, Method::GET, "/radarr/api/v3/diskspace", Some(&lib_key), None).await;
    assert_eq!(st, StatusCode::OK);
    let disk_paths: Vec<&str> = disks
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|d| d["path"].as_str())
        .collect();
    assert!(disk_paths.contains(&movies_root.to_string_lossy().as_ref()));
    assert!(!disk_paths.contains(&tv_root.to_string_lossy().as_ref()));
    assert!(!disk_paths.contains(&dir.path().to_string_lossy().as_ref()));

    // 5. /tag/detail omits indexerIds/downloadClientIds without system.settings; DELETE /tag/{id}
    //    requires library.delete AND system.settings when attached to an indexer.
    let tag = runtime.tags.create("indexer-tag").await.unwrap();
    let free_tag = runtime.tags.create("free-tag").await.unwrap();
    let _idx = runtime
        .acquisition
        .create_indexer(SaveIndexerInput {
            name: "Tagged Indexer".to_string(),
            protocol: IndexerProtocol::Torznab,
            base_url: "http://127.0.0.1:19117".to_string(),
            api_key: None,
            categories: vec![2000],
            enabled: true,
            enable_rss: true,
            enable_interactive_search: true,
            enable_automatic_search: true,
            priority: 1,
            rate_limit_per_min: 60,
            minimum_seeders: 0,
            use_proxy: false,
            download_client_id: None,
            api_path: None,
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            season_pack_seed_time_mins: None,
            freeleech_mode: FreeleechMode::None,
            skip_stalled_strikes: false,
            tag_ids: vec![tag.id],
        })
        .await
        .unwrap();

    let (st, limited_tags) =
        arr_req(&app, Method::GET, "/radarr/api/v3/tag/detail", Some(&lib_key), None).await;
    assert_eq!(st, StatusCode::OK);
    let limited_tag_row = limited_tags
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"].as_i64() == Some(tag.id.as_i64()))
        .unwrap();
    assert!(limited_tag_row.get("indexerIds").is_none());
    assert!(limited_tag_row.get("downloadClientIds").is_none());

    let (st, admin_tags) =
        arr_req(&app, Method::GET, "/radarr/api/v3/tag/detail", Some(&admin_key), None).await;
    assert_eq!(st, StatusCode::OK);
    let admin_tag_row = admin_tags
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"].as_i64() == Some(tag.id.as_i64()))
        .unwrap();
    assert_eq!(admin_tag_row["indexerIds"].as_array().unwrap().len(), 1);

    // Deleting indexer-attached tag without system.settings is 403; unattached tag with library.delete is 200.
    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        &format!("/radarr/api/v3/tag/{}", tag.id.as_i64()),
        Some(&lib_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        &format!("/radarr/api/v3/tag/{}", free_tag.id.as_i64()),
        Some(&lib_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Deleting without library.delete is 403 even on unattached tag.
    let (_, manage_only_key) = runtime
        .auth
        .create_api_key(
            admin.user_id,
            "ManageOnly",
            Some(vec!["library.view".to_string(), "library.manage".to_string()]),
        )
        .await
        .unwrap();
    let tag2 = runtime.tags.create("another-tag").await.unwrap();
    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        &format!("/radarr/api/v3/tag/{}", tag2.id.as_i64()),
        Some(&manage_only_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}
#[tokio::test]
async fn wave_3a_arr_v3_ecosystem_parity() {
    use marquee_core::{
        AddBlocklistInput, SaveQualityProfileInput, UpsertMediaFileInput,
    };
    use marquee_domain::quality::{CANONICAL_QUALITIES, QualityTierConfig, SimpleProfileConfig};
    use marquee_domain::{
        DownloadProtocol, ProfileMode, VirtualMediaType,
    };

    let (dir, runtime, app, admin, api_key) =
        boot_admin_env("arr_v3_wave3a.sqlite", ProxyConfig::default()).await;

    let movies_root = dir.path().join("movies_w3a");
    let tv_root = dir.path().join("tv_w3a");
    std::fs::create_dir_all(&movies_root).unwrap();
    std::fs::create_dir_all(&tv_root).unwrap();

    let movie_lib = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "Movies W3A".to_string(),
            media_type: MediaType::Movie,
            root_folders: vec![movies_root.to_string_lossy().to_string()],
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let tv_lib = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "TV W3A".to_string(),
            media_type: MediaType::Series,
            root_folders: vec![tv_root.to_string_lossy().to_string()],
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let tag = runtime.tags.create("wave3a-tag").await.unwrap();

    // 1. POST /movie omitting rootFolderPath (deriving from `path`) + searchForMovie -> JOB_TARGET_SEARCH
    let movie_path = movies_root.join("Inception (2010)");
    let (st, m1_json) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/movie",
        Some(&api_key),
        Some(json!({
            "title": "Inception",
            "year": 2010,
            "tmdbId": 27205,
            "status": "Released",
            "path": movie_path.to_string_lossy(),
            "monitored": true,
            "tags": [tag.id.as_i64()],
            "addOptions": { "searchForMovie": true }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let m1_id = m1_json["id"].as_i64().unwrap();
    assert_eq!(m1_json["status"], "released");
    assert_eq!(m1_json["isAvailable"], true);
    assert_eq!(m1_json["titleSlug"], "inception");
    assert_eq!(
        m1_json["rootFolderPath"],
        movies_root.to_string_lossy().as_ref()
    );
    assert_eq!(m1_json["path"], movie_path.to_string_lossy().as_ref());

    // Verify addOptions.searchForMovie enqueued JOB_TARGET_SEARCH with `version_target_id` (NOT missing_upgrade_sweep / target_id).
    let jobs_page = runtime
        .jobs
        .list(
            marquee_core::PageRequest {
                page: Some(1),
                page_size: Some(20),
            },
            None,
            None,
        )
        .await
        .unwrap();
    let add_movie_job = jobs_page
        .items
        .iter()
        .find(|j| j.payload.get("version_target_id").and_then(Value::as_i64) == Some(m1_id))
        .expect("add_movie should enqueue target_search with version_target_id");
    assert_eq!(add_movie_job.kind, marquee_core::JOB_TARGET_SEARCH);
    assert!(add_movie_job.payload.get("target_id").is_none());

    // Future unreleased movie should have isAvailable == false and normalized status == "announced".
    let (st, m2_json) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/movie",
        Some(&api_key),
        Some(json!({
            "title": "Future SciFi",
            "year": 2099,
            "tmdbId": 999888,
            "status": "Planned",
            "rootFolderPath": movies_root.to_string_lossy(),
            "monitored": true,
            "minimumAvailability": "released"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let m2_id = m2_json["id"].as_i64().unwrap();
    assert_eq!(m2_json["status"], "announced");
    assert_eq!(m2_json["isAvailable"], false);

    // 2. Lookup enrichment: added movie in scope returns full movie JSON (id, path, added, statistics).
    let (st, lookup_arr) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/movie/lookup?term=tmdb:27205",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(lookup_arr[0]["id"], m1_id);
    assert_eq!(lookup_arr[0]["path"], movie_path.to_string_lossy().as_ref());
    assert!(lookup_arr[0].get("added").is_some());
    assert!(lookup_arr[0].get("statistics").is_some());

    let (st, lookup_tmdb) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/movie/lookup/tmdb?tmdbId=27205",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(lookup_tmdb["id"], m1_id);

    // 3. Series with Season 0 + Season 1 + Season 2, path fallback, and statistics.seasonCount excluding Season 0.
    let series_path = tv_root.join("Andor");
    let (st, s1_json) = arr_req(
        &app,
        Method::POST,
        "/sonarr/api/v3/series",
        Some(&api_key),
        Some(json!({
            "title": "Andor",
            "year": 2022,
            "tvdbId": 393189,
            "status": "Returning Series",
            "path": series_path.to_string_lossy(),
            "monitored": true,
            "tags": [tag.id.as_i64()],
            "addOptions": { "searchForMissingEpisodes": true }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let s1_id = s1_json["id"].as_i64().unwrap();
    assert_eq!(s1_json["status"], "continuing");
    assert_eq!(s1_json["ended"], false);
    assert_eq!(s1_json["titleSlug"], "andor");
    assert_eq!(s1_json["path"], series_path.to_string_lossy().as_ref());

    let s1_target = runtime
        .targets
        .get_target(VersionTargetId::new(s1_id))
        .await
        .unwrap();
    runtime
        .catalog
        .sync_seasons_and_episodes(
            s1_target.summary.media_item_id,
            vec![
                UpsertSeasonInput {
                    season_number: 0,
                    name: Some("Specials".to_string()),
                    overview: None,
                    poster_url: None,
                    air_date: None,
                    episodes: vec![UpsertEpisodeInput {
                        episode_number: 1,
                        tvdb_id: None,
                        absolute_number: None,
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Special 1".to_string()),
                        overview: None,
                        air_date: Some("2022-09-01".to_string()),
                        air_timestamp: None,
                        runtime_mins: Some(20),
                    }],
                },
                UpsertSeasonInput {
                    season_number: 1,
                    name: Some("Season 1".to_string()),
                    overview: None,
                    poster_url: None,
                    air_date: Some("2022-09-21".to_string()),
                    episodes: vec![
                        UpsertEpisodeInput {
                            episode_number: 1,
                            tvdb_id: None,
                            absolute_number: Some(1),
                            scene_season_number: None,
                            scene_episode_number: None,
                            scene_absolute_number: None,
                            title: Some("Kassa".to_string()),
                            overview: None,
                            air_date: Some("2022-09-21".to_string()),
                            air_timestamp: None,
                            runtime_mins: Some(42),
                        },
                        UpsertEpisodeInput {
                            episode_number: 2,
                            tvdb_id: None,
                            absolute_number: Some(2),
                            scene_season_number: None,
                            scene_episode_number: None,
                            scene_absolute_number: None,
                            title: Some("That Would Be Me".to_string()),
                            overview: None,
                            air_date: Some("2022-09-21".to_string()),
                            air_timestamp: None,
                            runtime_mins: Some(38),
                        },
                    ],
                },
            ],
            Some(&runtime.quality),
        )
        .await
        .unwrap();

    let (st, s1_get) = arr_req(
        &app,
        Method::GET,
        &format!("/sonarr/api/v3/series/{s1_id}"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    // Season 0 is excluded from statistics.seasonCount!
    assert_eq!(s1_get["statistics"]["seasonCount"], 1);
    assert_eq!(s1_get["seasons"].as_array().unwrap().len(), 2);

    // 4. Commands: targeted search, multi-ID, episode search, refresh, sweep, unknown -> 400, out-of-scope -> 404.
    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/command",
        Some(&api_key),
        Some(json!({ "name": "TotallyBogusCommand" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/command",
        Some(&api_key),
        Some(json!({ "name": "MoviesSearch", "movieIds": [s1_id] })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, multi_msearch) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/command",
        Some(&api_key),
        Some(json!({ "name": "MoviesSearch", "movieIds": [m1_id, m2_id] })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let multi_job = runtime
        .jobs
        .get(JobId::new(multi_msearch["id"].as_i64().unwrap()))
        .await
        .unwrap();
    assert_eq!(multi_job.kind, marquee_core::JOB_TARGET_SEARCH);
    assert_eq!(multi_job.payload["version_target_ids"], json!([m1_id, m2_id]));

    let (st, season_cmd) = arr_req(
        &app,
        Method::POST,
        "/sonarr/api/v3/command",
        Some(&api_key),
        Some(json!({ "name": "SeasonSearch", "seriesId": s1_id, "seasonNumber": 1 })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let season_job = runtime
        .jobs
        .get(JobId::new(season_cmd["id"].as_i64().unwrap()))
        .await
        .unwrap();
    assert_eq!(season_job.kind, marquee_core::JOB_TARGET_SEARCH);
    assert_eq!(season_job.payload["version_target_id"], s1_id);
    assert_eq!(season_job.payload["season"], 1);

    // Get episode IDs for EpisodeSearch and repeated-param tests
    let (st, eps_list) = arr_req(
        &app,
        Method::GET,
        &format!("/sonarr/api/v3/episode?seriesId={s1_id}&seasonNumber=1"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let eps_arr = eps_list.as_array().unwrap();
    assert_eq!(eps_arr.len(), 2);
    let ep1_id = eps_arr[0]["id"].as_i64().unwrap();
    let ep2_id = eps_arr[1]["id"].as_i64().unwrap();

    let (st, ep_cmd) = arr_req(
        &app,
        Method::POST,
        "/sonarr/api/v3/command",
        Some(&api_key),
        Some(json!({ "name": "EpisodeSearch", "episodeIds": [ep1_id, ep2_id] })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let ep_job = runtime
        .jobs
        .get(JobId::new(ep_cmd["id"].as_i64().unwrap()))
        .await
        .unwrap();
    assert_eq!(ep_job.kind, marquee_core::JOB_TARGET_SEARCH);
    assert_eq!(ep_job.payload["search_targets"].as_array().unwrap().len(), 2);

    let (st, refresh_cmd) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/command",
        Some(&api_key),
        Some(json!({ "name": "RefreshMovie", "movieId": m1_id })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let refresh_job = runtime
        .jobs
        .get(JobId::new(refresh_cmd["id"].as_i64().unwrap()))
        .await
        .unwrap();
    assert_eq!(refresh_job.kind, marquee_core::JOB_LIBRARY_RESCAN);
    assert_eq!(refresh_job.payload["version_target_id"], m1_id);

    let (st, missing_cmd) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/command",
        Some(&api_key),
        Some(json!({ "name": "MissingMoviesSearch" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let missing_job = runtime
        .jobs
        .get(JobId::new(missing_cmd["id"].as_i64().unwrap()))
        .await
        .unwrap();
    assert_eq!(missing_job.kind, marquee_core::JOB_MISSING_UPGRADE_SWEEP);
    assert_eq!(missing_job.payload["media_types"], json!(["movie"]));

    // 5. Repeated query params (?episodeIds=1&episodeIds=2) + Bazarr file metadata + GET/PUT /episode/{id}
    let (st, rep_eps) = arr_req(
        &app,
        Method::GET,
        &format!("/sonarr/api/v3/episode?episodeIds={ep1_id}&episodeIds={ep2_id}"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(rep_eps.as_array().unwrap().len(), 2);

    let ep_file = runtime
        .targets
        .upsert_media_file(UpsertMediaFileInput {
            version_target_id: VersionTargetId::new(s1_id),
            relative_path: "Season 01/Andor - S01E01 - Kassa.mkv".to_string(),
            size_bytes: 2_000_000,
            part_number: None,
            resolution: Some("1080p".to_string()),
            video_codec: Some("x265".to_string()),
            hdr_format: None,
            audio_codec: Some("DDP".to_string()),
            audio_channels: Some("5.1".to_string()),
            audio_languages: Some("eng, jpn".to_string()),
            subtitle_languages: Some("eng, spa".to_string()),
            release_group: Some("NTb".to_string()),
            quality_source: Some("WEB-DL".to_string()),
            quality_tier: Some("WEBDL-1080p".to_string()),
            custom_format_score: Some(50),
            edition: None,
            original_filename: Some("Andor.S01E01.1080p.WEB-DL.DDP5.1-NTb.mkv".to_string()),
            indexer_flags: vec![],
            revision: None,
            media_info_json: None,
            episode_ids: vec![marquee_domain::EpisodeId::new(ep1_id)],
        })
        .await
        .unwrap();

    let (st, ep_by_file) = arr_req(
        &app,
        Method::GET,
        &format!(
            "/sonarr/api/v3/episode?episodeFileId={}&includeEpisodeFile=true",
            ep_file.id.as_i64()
        ),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ep_by_file.as_array().unwrap().len(), 1);
    assert_eq!(ep_by_file[0]["id"], ep1_id);
    assert_eq!(
        ep_by_file[0]["episodeFile"]["mediaInfo"]["audioLanguages"],
        "eng/jpn"
    );
    assert_eq!(
        ep_by_file[0]["episodeFile"]["mediaInfo"]["subtitles"],
        "eng/spa"
    );
    assert_eq!(
        ep_by_file[0]["episodeFile"]["sceneName"],
        "Andor.S01E01.1080p.WEB-DL.DDP5.1-NTb"
    );
    assert_eq!(
        ep_by_file[0]["episodeFile"]["originalFilePath"],
        "Andor.S01E01.1080p.WEB-DL.DDP5.1-NTb.mkv"
    );
    assert_eq!(
        ep_by_file[0]["episodeFile"]["languages"],
        json!([
            { "id": 1, "name": "English" },
            { "id": 8, "name": "Japanese" }
        ])
    );

    let (st, ep_single) = arr_req(
        &app,
        Method::GET,
        &format!("/sonarr/api/v3/episode/{ep1_id}?includeEpisodeFile=true"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ep_single["id"], ep1_id);
    assert!(ep_single["episodeFile"].is_object());

    let (st, ep_put) = arr_req(
        &app,
        Method::PUT,
        &format!("/sonarr/api/v3/episode/{ep1_id}"),
        Some(&api_key),
        Some(json!({ "monitored": false })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ep_put["monitored"], false);

    // 6. Scope-aware Custom Formats (Sonarr vs Radarr SourceSpecification, unknown spec, exceptLanguage, IndexerFlag)
    let (st, scf) = arr_req(
        &app,
        Method::POST,
        "/sonarr/api/v3/customformat",
        Some(&api_key),
        Some(json!({
            "name": "Sonarr Spec Parity",
            "includeCustomFormatWhenRenaming": false,
            "specifications": [
                {
                    "name": "WEB Source",
                    "implementation": "SourceSpecification",
                    "negate": false,
                    "required": true,
                    "fields": [{ "name": "value", "value": 3 }]
                },
                {
                    "name": "Not English",
                    "implementation": "LanguageSpecification",
                    "negate": false,
                    "required": true,
                    "fields": [
                        { "name": "value", "value": 1 },
                        { "name": "exceptLanguage", "value": true }
                    ]
                },
                {
                    "name": "Internal Flag",
                    "implementation": "IndexerFlagSpecification",
                    "negate": false,
                    "required": false,
                    "fields": [{ "name": "value", "value": 32 }]
                },
                {
                    "name": "Season Pack",
                    "implementation": "ReleaseTypeSpecification",
                    "negate": false,
                    "required": false,
                    "fields": [{ "name": "value", "value": 2 }]
                }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let scf_id = scf["id"].as_i64().unwrap();
    let s_specs = scf["specifications"].as_array().unwrap();
    assert_eq!(s_specs[0]["fields"][0]["value"], 3); // Sonarr WEB = 3
    assert_eq!(s_specs[1]["negate"], false);
    assert_eq!(s_specs[1]["fields"][1]["name"], "exceptLanguage");
    assert_eq!(s_specs[1]["fields"][1]["value"], true);
    assert_eq!(s_specs[2]["fields"][0]["value"], 32); // integer bitmask
    assert_eq!(s_specs[3]["implementation"], "ReleaseTypeSpecification");

    // Reading the same CF from Radarr translates SourceSpecification to Radarr ID 7 (webdl).
    let (st, rcf) = arr_req(
        &app,
        Method::GET,
        &format!("/radarr/api/v3/customformat/{scf_id}"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(rcf["specifications"][0]["fields"][0]["value"], 7);

    // 7. Scope-aware /config/naming/{id} & /config/mediamanagement/{id}
    let (st, r_naming) = arr_req(
        &app,
        Method::PUT,
        "/radarr/api/v3/config/naming/1",
        Some(&api_key),
        Some(json!({
            "colonReplacementFormat": "spaceDashSpace",
            "multiEpisodeStyle": "prefixedRange"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(r_naming["colonReplacementFormat"], "spaceDashSpace");
    assert_eq!(r_naming["multiEpisodeStyle"], "prefixedRange");

    let (st, s_naming) = arr_req(
        &app,
        Method::GET,
        "/sonarr/api/v3/config/naming/1",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(s_naming["colonReplacementFormat"], 3);
    assert_eq!(s_naming["multiEpisodeStyle"], 5);

    let (st, lib_tv_naming) = arr_req(
        &app,
        Method::GET,
        &format!("/arr/library/{}/api/v3/config/naming/1", tv_lib.id.as_i64()),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(lib_tv_naming["colonReplacementFormat"], 3);

    let (st, _) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/config/naming/2",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, _) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/config/mediamanagement/1",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/config/mediamanagement/99",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // 8. History endpoints (/history/since, /history/movie, /history/series) + camelCase eventType
    let src_m = dir.path().join("Inception.2010.1080p.BluRay.mkv");
    std::fs::write(&src_m, vec![1u8; 512]).unwrap();
    runtime
        .importer
        .import_file(ImportFileRequest {
            source_path: src_m,
            version_target_id: VersionTargetId::new(m1_id),
            episode_ids: vec![],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: Some("Inception.2010.1080p.BluRay".to_string()),
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();

    let (st, m_hist) = arr_req(
        &app,
        Method::GET,
        &format!("/radarr/api/v3/history/movie?movieId={m1_id}"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let m_hist_arr = m_hist.as_array().unwrap();
    assert!(!m_hist_arr.is_empty());
    assert_eq!(m_hist_arr[0]["eventType"], "downloadFolderImported");

    let (st, since_hist) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/history/since?date=2020-01-01&eventType=downloadFolderImported",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!since_hist.as_array().unwrap().is_empty());

    let (st, s_hist) = arr_req(
        &app,
        Method::GET,
        &format!("/sonarr/api/v3/history/series?seriesId={s1_id}&seasonNumber=1"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(s_hist.is_array());

    // 9. Blocklist endpoints + scope isolation
    let m1_target = runtime
        .targets
        .get_target(VersionTargetId::new(m1_id))
        .await
        .unwrap();
    let bl_movie = runtime
        .acquisition
        .add_blocklist_entry(AddBlocklistInput {
            media_item_id: Some(m1_target.summary.media_item_id),
            episode_ids: Vec::new(),
            indexer_name: Some("TestIdx".to_string()),
            protocol: DownloadProtocol::Torrent,
            release_title: "Inception.2010.BAD.mkv".to_string(),
            download_id: Some("dl-m1".to_string()),
            reason: "Failed import".to_string(),
        })
        .await
        .unwrap();
    let bl_series = runtime
        .acquisition
        .add_blocklist_entry(AddBlocklistInput {
            media_item_id: Some(s1_target.summary.media_item_id),
            episode_ids: Vec::new(),
            indexer_name: Some("TestIdx".to_string()),
            protocol: DownloadProtocol::Usenet,
            release_title: "Andor.S01E01.BAD.nzb".to_string(),
            download_id: Some("dl-s1".to_string()),
            reason: "Missing articles".to_string(),
        })
        .await
        .unwrap();

    let (st, radarr_bl) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/blocklist?protocols=torrent",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(radarr_bl["totalRecords"], 1);
    assert_eq!(radarr_bl["records"][0]["movieId"], m1_id);

    // Deleting series blocklist item from Radarr scope -> 404
    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        &format!("/radarr/api/v3/blocklist/{}", bl_series.id.as_i64()),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        &format!("/radarr/api/v3/blocklist/{}", bl_movie.id.as_i64()),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        "/sonarr/api/v3/blocklist/bulk",
        Some(&api_key),
        Some(json!({ "ids": [bl_series.id.as_i64()] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 10. Interactive /release + /movie/editor + /series/editor + /tag/detail
    let (st, rels) = arr_req(
        &app,
        Method::GET,
        &format!("/radarr/api/v3/release?movieId={m1_id}"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(rels.is_array());

    let (st, _) = arr_req(
        &app,
        Method::GET,
        &format!("/radarr/api/v3/release?movieId={s1_id}"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (_, lib_only_key) = runtime
        .auth
        .create_api_key(
            admin.user_id,
            "LibOnlyW3A",
            Some(vec!["library.view".to_string(), "library.manage".to_string()]),
        )
        .await
        .unwrap();
    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/release",
        Some(&lib_only_key),
        Some(json!({ "movieId": m1_id, "guid": "x" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // /tag/detail populates movieIds & seriesIds in scope!
    let (st, r_tag_details) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/tag/detail",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let r_tag = r_tag_details
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"].as_i64() == Some(tag.id.as_i64()))
        .unwrap();
    assert!(
        r_tag["movieIds"]
            .as_array()
            .unwrap()
            .contains(&json!(m1_id))
    );

    let (st, edited_movies) = arr_req(
        &app,
        Method::PUT,
        "/radarr/api/v3/movie/editor",
        Some(&api_key),
        Some(json!({
            "movieIds": [m1_id, m2_id],
            "monitored": false,
            "tags": [tag.id.as_i64()],
            "applyTags": "add"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(edited_movies.as_array().unwrap().len(), 2);
    assert_eq!(edited_movies[0]["monitored"], false);
    assert_eq!(edited_movies[1]["monitored"], false);

    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        "/radarr/api/v3/movie/editor",
        Some(&api_key),
        Some(json!({ "movieIds": [m2_id], "deleteFiles": false })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, edited_series) = arr_req(
        &app,
        Method::PUT,
        "/sonarr/api/v3/series/editor",
        Some(&api_key),
        Some(json!({
            "seriesIds": [s1_id],
            "monitored": false,
            "seasonFolder": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(edited_series[0]["monitored"], false);
    assert_eq!(edited_series[0]["seasonFolder"], false);

    // 11. Audit 11 P1-2: Protect Simple quality profiles on PUT /qualityprofile/{id}
    let simple_qualities: Vec<QualityTierConfig> = CANONICAL_QUALITIES
        .iter()
        .map(|q| QualityTierConfig {
            name: (*q).to_string(),
            allowed: true,
            min_mb_per_min: None,
            max_mb_per_min: None,
            preferred_mb_per_min: None,
            group: None,
        })
        .collect();
    let simple_qp = runtime
        .quality
        .create_profile(SaveQualityProfileInput {
            default_label: None,
            name: "Simple H265 Profile".to_string(),
            media_type: VirtualMediaType::Movie,
            language: "any".to_string(),
            mode: ProfileMode::Simple,
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: simple_qualities,
            format_scores: Default::default(),
            simple_config: Some(SimpleProfileConfig {
                enabled: true,
                codec: "h265".to_string(),
                ..Default::default()
            }),
        })
        .await
        .unwrap();

    // Updating a Simple profile without CF scores preserves Simple mode & simple_config!
    let (st, _) = arr_req(
        &app,
        Method::PUT,
        &format!("/radarr/api/v3/qualityprofile/{}", simple_qp.id.as_i64()),
        Some(&api_key),
        Some(json!({
            "name": "Simple H265 Renamed",
            "upgradeAllowed": true,
            "cutoff": 3,
            "items": [
                { "quality": { "id": 3, "name": "WEBDL-2160p" }, "allowed": true, "items": [] }
            ],
            "formatItems": []
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let reloaded_qp = runtime.quality.get_profile(simple_qp.id).await.unwrap();
    assert_eq!(reloaded_qp.mode, ProfileMode::Simple);
    assert_eq!(
        reloaded_qp
            .simple_config
            .as_ref()
            .map(|c| c.codec.as_str()),
        Some("h265")
    );

    // Pushing Custom Format scores onto a Simple profile returns 409 Conflict!
    let (st, _) = arr_req(
        &app,
        Method::PUT,
        &format!("/radarr/api/v3/qualityprofile/{}", simple_qp.id.as_i64()),
        Some(&api_key),
        Some(json!({
            "name": "Simple H265 With CF",
            "upgradeAllowed": true,
            "cutoff": 3,
            "items": [
                { "quality": { "id": 3, "name": "WEBDL-2160p" }, "allowed": true, "items": [] }
            ],
            "formatItems": [
                { "format": scf_id, "name": "Sonarr Spec Parity", "score": 500 }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    // Cleanup check: movie_lib still intact
    assert!(movie_lib.id.as_i64() > 0);
}
#[tokio::test]
async fn seerr_case_insensitive_routes_and_preset_scopes() {
    let (_dir, runtime, app, admin, _admin_key) =
        boot_admin_env("seerr_case_routes.sqlite", ProxyConfig::default()).await;

    // Create a scoped API key matching the UI "Seerr / Jellyseerr" preset.
    let (_summary, seerr_key) = runtime
        .auth
        .create_api_key(
            admin.user_id,
            "Seerr",
            Some(vec![
                "library.view".to_string(),
                "library.manage".to_string(),
                "queue.view".to_string(),
                "queue.manage".to_string(),
            ]),
        )
        .await
        .unwrap();

    let movie_lib = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            root_folders: vec![],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let profiles = runtime.quality.list_profiles().await.unwrap();
    let any_profile_id = profiles[0].id.as_i64();

    // 1. Seerr calls GET /qualityProfile (camelCase) on Radarr & Sonarr during Test.
    for uri in [
        "/radarr/api/v3/qualityProfile",
        "/radarr/api/v3/qualityProfile/",
        "/radarr/api/v3/profile",
        "/sonarr/api/v3/qualityProfile",
        "/api/v3/qualityProfile",
        &format!("/arr/library/{}/api/v3/qualityProfile", movie_lib.id.as_i64()),
    ] {
        let (st, body) = arr_req(&app, Method::GET, uri, Some(&seerr_key), None).await;
        assert_eq!(st, StatusCode::OK, "expected 200 OK for {uri}: {body}");
        assert!(
            body.as_array().is_some_and(|a| !a.is_empty()),
            "expected non-empty profile list for {uri}: {body}"
        );
    }

    // 2. Single profile lookup with mixed case, trailing slash, and library scope + {id}.
    for uri in [
        format!("/radarr/api/v3/qualityProfile/{any_profile_id}"),
        format!("/radarr/api/v3/qualityProfile/{any_profile_id}/"),
        format!("/radarr/api/v3/profile/{any_profile_id}"),
        format!(
            "/arr/library/{}/api/v3/qualityProfile/{any_profile_id}/",
            movie_lib.id.as_i64()
        ),
    ] {
        let (st, body) = arr_req(&app, Method::GET, &uri, Some(&seerr_key), None).await;
        assert_eq!(st, StatusCode::OK, "expected 200 OK for {uri}: {body}");
        assert_eq!(body["id"], any_profile_id);
    }

    // 3. Other camelCase Arr endpoints and Seerr queue polling with the preset key.
    for uri in [
        "/radarr/api/v3/rootFolder",
        "/sonarr/api/v3/languageProfile",
        "/radarr/api/v3/diskSpace",
        "/radarr/api/v3/queue",
        "/sonarr/api/v3/queue",
        "/radarr/api/",
        "/sonarr/api/",
    ] {
        let (st, body) = arr_req(&app, Method::GET, uri, Some(&seerr_key), None).await;
        assert_eq!(st, StatusCode::OK, "expected 200 OK for {uri}: {body}");
    }

    // 4. Auth is enforced BEFORE case-insensitive fallback dispatch.
    let (st, _) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/qualityProfile",
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // 5. Unknown mixed-case paths still return 404 without recursing.
    let (st, body) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/DoesNotExist/",
        Some(&seerr_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "body={body}");
}
#[tokio::test]
async fn arr_v3_presets_exclusions_commands_and_calendar_parity() {
    let (dir, runtime, app, admin, _admin_key) =
        boot_admin_env("arr_presets_parity.sqlite", ProxyConfig::default()).await;

    let movie_root = dir.path().join("movies");
    std::fs::create_dir_all(&movie_root).unwrap();
    let movie_lib = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            root_folders: vec![movie_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let rf_id = movie_lib.root_folders[0].id.as_i64();

    // Helper to create a key with exact UI preset scopes
    let make_key = |name: &'static str, scopes: &[&str]| {
        let rt = runtime.clone();
        let uid = admin.user_id;
        let scopes: Vec<String> = scopes.iter().map(|s| (*s).to_string()).collect();
        async move {
            rt.auth
                .create_api_key(uid, name, Some(scopes))
                .await
                .unwrap()
                .1
        }
    };

    let bazarr_key = make_key("Bazarr", &["library.view", "library.manage", "queue.view"]).await;
    let homepage_key =
        make_key("Homepage", &["library.view", "queue.view", "calendar.view"]).await;
    let maintainerr_key = make_key(
        "Maintainerr",
        &["library.view", "library.manage", "library.delete", "queue.view"],
    )
    .await;
    let huntarr_key = make_key("Huntarr", &["library.view", "queue.view", "queue.manage"]).await;

    // 1. Bazarr preset: library, history, rootFolder/{id}, languageProfile/{id}, and case-insensitive RescanFolders
    for uri in [
        "/radarr/api/v3/movie",
        "/radarr/api/v3/history",
        &format!("/radarr/api/v3/rootFolder/{rf_id}"),
        "/sonarr/api/v3/languageProfile/1",
    ] {
        let (st, body) = arr_req(&app, Method::GET, uri, Some(&bazarr_key), None).await;
        assert_eq!(st, StatusCode::OK, "bazarr GET {uri}: {body}");
    }
    let (st, cmd) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/command",
        Some(&bazarr_key),
        Some(json!({ "name": "rescanfolders" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "case-insensitive command: {cmd}");
    assert_eq!(cmd["name"], "RescanFolders");

    // 2. Maintainerr preset: /exclusions and /importlistexclusion full CRUD + scope isolation
    let (st, created) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/exclusions",
        Some(&maintainerr_key),
        Some(json!({
            "tmdbId": 550,
            "movieTitle": "Fight Club",
            "movieYear": 1999
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "create exclusion: {created}");
    let excl_id = created["id"].as_i64().unwrap();
    assert_eq!(created["tmdbId"], 550);
    assert_eq!(created["movieTitle"], "Fight Club");

    // Visible on Radarr (/exclusions & /importListExclusion/paged), isolated from Sonarr
    let (st, list) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/importListExclusion",
        Some(&maintainerr_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(list.as_array().unwrap().len(), 1);

    let (st, paged) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/exclusions/paged?page=1&pageSize=10",
        Some(&maintainerr_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(paged["totalRecords"], 1);

    let (st, sonarr_list) = arr_req(
        &app,
        Method::GET,
        "/sonarr/api/v3/importListExclusion",
        Some(&maintainerr_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(sonarr_list.as_array().unwrap().is_empty());

    // Read-only Homepage key cannot delete exclusions (403); Maintainerr key can (200)
    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        &format!("/radarr/api/v3/exclusions/{excl_id}"),
        Some(&homepage_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        &format!("/radarr/api/v3/exclusions/{excl_id}"),
        Some(&maintainerr_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 3. Homepage preset: movie, wanted/missing, queue/status, and calendar (with airDateUtc + series)
    for uri in [
        "/radarr/api/v3/movie",
        "/radarr/api/v3/wanted/missing",
        "/radarr/api/v3/queue/status",
        "/sonarr/api/v3/calendar",
    ] {
        let (st, body) = arr_req(&app, Method::GET, uri, Some(&homepage_key), None).await;
        assert_eq!(st, StatusCode::OK, "homepage GET {uri}: {body}");
    }

    // 4. Huntarr / Cleanuparr preset: wanted/cutoff, queue, blocklist, and case-insensitive rssSync command
    for uri in [
        "/radarr/api/v3/wanted/cutoff",
        "/radarr/api/v3/queue",
        "/radarr/api/v3/blocklist",
    ] {
        let (st, body) = arr_req(&app, Method::GET, uri, Some(&huntarr_key), None).await;
        assert_eq!(st, StatusCode::OK, "huntarr GET {uri}: {body}");
    }
    let (st, cmd) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/command",
        Some(&huntarr_key),
        Some(json!({ "name": "rsssync" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "huntarr rssSync: {cmd}");
    assert_eq!(cmd["name"], "RssSync");
}
#[tokio::test]
async fn nzb360_dashboard_widgets_payload_contract() {
    use chrono::NaiveDate;
    use marquee_core::{CreateVersionTargetInput, UpsertMovieInput, UpsertSeriesInput};
    use marquee_domain::{EpisodeOrdering, ExternalIdProvider, SeriesType, SourceKind};

    let (dir, runtime, app, _admin, api_key) =
        boot_admin_env("nzb360_contract.sqlite", ProxyConfig::default()).await;

    let movie_root = dir.path().join("movies");
    let tv_root = dir.path().join("tv");
    std::fs::create_dir_all(&movie_root).unwrap();
    std::fs::create_dir_all(&tv_root).unwrap();

    let movie_lib = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            root_folders: vec![movie_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let tv_lib = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "TV".to_string(),
            media_type: MediaType::Series,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            root_folders: vec![tv_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let today = chrono::Utc::now().date_naive();
    let release_day = (today + chrono::Duration::days(3))
        .format("%Y-%m-%d")
        .to_string();

    let movie_item = runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Dune Part Two".to_string(),
            year: Some(2024),
            overview: Some("Paul Atreides unites with the Fremen.".to_string()),
            status: Some("Released".to_string()),
            poster_url: Some("https://image.tmdb.org/t/p/w500/poster.jpg".to_string()),
            backdrop_url: Some("https://image.tmdb.org/t/p/w1280/fanart.jpg".to_string()),
            runtime_mins: Some(166),
            content_rating: Some("PG-13".to_string()),
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: Some(release_day.clone()),
            digital_release_date: Some(release_day.clone()),
            physical_release_date: None,
            external_ids: vec![
                (ExternalIdProvider::TmdbMovie, "693134".to_string()),
                (ExternalIdProvider::Imdb, "tt15239678".to_string()),
            ],
            aliases: vec![],
            genres: vec!["Science Fiction".to_string()],
            synced_now: true,
        })
        .await
        .unwrap();

    let movie_target = runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie_item.id,
            library_id: movie_lib.id,
            root_folder_id: movie_lib.root_folders[0].id,
            label: "Default".to_string(),
            edition: None,
            preferred_language: None,
            folder_path: "Dune Part Two (2024)".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();

    // Import a movie file so movieFile.mediaInfo.audioChannels is exercised
    let src_mkv = dir.path().join("Dune.Part.Two.2024.1080p.WEB-DL.DDP5.1.mkv");
    std::fs::write(&src_mkv, vec![0u8; 2048]).unwrap();
    runtime
        .importer
        .import_file(ImportFileRequest {
            source_path: src_mkv,
            version_target_id: movie_target.summary.id,
            episode_ids: vec![],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: Some("Dune.Part.Two.2024.1080p.WEB-DL.DDP5.1-FLUX".to_string()),
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();

    let tv_item = runtime
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Severance".to_string(),
            year: Some(2022),
            overview: Some("Work-life balance taken literally.".to_string()),
            status: Some("Continuing".to_string()),
            poster_url: Some("https://image.tmdb.org/t/p/w500/sev_poster.jpg".to_string()),
            backdrop_url: Some("https://image.tmdb.org/t/p/w1280/sev_fanart.jpg".to_string()),
            runtime_mins: Some(50),
            content_rating: Some("TV-MA".to_string()),
            original_language: Some("en".to_string()),
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: Some("Apple TV+".to_string()),
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![
                (ExternalIdProvider::TmdbTv, "95396".to_string()),
                (ExternalIdProvider::Tvdb, "371980".to_string()),
                (ExternalIdProvider::Imdb, "tt11280740".to_string()),
            ],
            aliases: vec![],
            genres: vec!["Drama".to_string()],
            synced_now: true,
        })
        .await
        .unwrap();
    runtime
        .catalog
        .sync_seasons_and_episodes(
            tv_item.id,
            vec![UpsertSeasonInput {
                season_number: 1,
                name: Some("Season 1".to_string()),
                overview: None,
                poster_url: None,
                air_date: Some(release_day.clone()),
                episodes: vec![UpsertEpisodeInput {
                    episode_number: 1,
                    tvdb_id: None,
                    absolute_number: Some(1),
                    scene_season_number: None,
                    scene_episode_number: None,
                    scene_absolute_number: None,
                    title: Some("Good News About Hell".to_string()),
                    overview: Some("Mark leads the team.".to_string()),
                    air_date: Some(release_day.clone()),
                    air_timestamp: NaiveDate::parse_from_str(&release_day, "%Y-%m-%d")
                        .ok()
                        .and_then(|d| d.and_hms_opt(0, 0, 0))
                        .map(|ndt| chrono::DateTime::<chrono::Utc>::from_naive_utc_and_offset(ndt, chrono::Utc)),
                    runtime_mins: Some(57),
                }],
            }],
            None,
        )
        .await
        .unwrap();

    let tv_target = runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: tv_item.id,
            library_id: tv_lib.id,
            root_folder_id: tv_lib.root_folders[0].id,
            label: "Default".to_string(),
            edition: None,
            preferred_language: None,
            folder_path: "Severance (2022)".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: true,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();
    let ep1_id = tv_target.episodes[0].episode_id;

    // Import an episode file so Sonarr history & episodeFile.mediaInfo.audioChannels are exercised
    let ep_mkv = dir.path().join("Severance.S01E01.1080p.WEB-DL.DDP5.1.mkv");
    std::fs::write(&ep_mkv, vec![0u8; 2048]).unwrap();
    runtime
        .importer
        .import_file(ImportFileRequest {
            source_path: ep_mkv,
            version_target_id: tv_target.summary.id,
            episode_ids: vec![ep1_id],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: Some("Severance.S01E01.1080p.WEB-DL-FLUX".to_string()),
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();

    // 1. GET /radarr/api/v3/movie: numeric audioChannels, ISO-8601 UTC dates, ratings, poster + fanart
    let (st, movies) = arr_req(&app, Method::GET, "/radarr/api/v3/movie", Some(&api_key), None).await;
    assert_eq!(st, StatusCode::OK);
    let m = &movies.as_array().unwrap()[0];
    assert!(m["movieFile"]["mediaInfo"]["audioChannels"].is_number(), "audioChannels must be numeric: {m}");
    assert!(m["ratings"]["tmdb"]["value"].is_number());
    assert!(m["digitalRelease"].as_str().unwrap().contains('T'));
    assert!(m["inCinemas"].as_str().unwrap().contains('T'));
    assert!(m.get("physicalRelease").is_none(), "unset date must be omitted rather than null");
    assert_eq!(m["images"].as_array().unwrap().len(), 2);
    let m_poster_url = m["images"][0]["url"].as_str().unwrap();
    assert!(
        m_poster_url.starts_with("/radarr/MediaCover/") && m_poster_url.contains("lastWrite="),
        "expected Radarr local MediaCover URL with lastWrite, got {m_poster_url}"
    );
    assert!(m["images"][0]["remoteUrl"].as_str().unwrap().starts_with("https://"));
    assert_eq!(m["certification"], "PG-13");
    assert!(m["imdbId"].is_string());

    // MediaCover root & /api/v3 endpoints enforce auth (401) and ArrScope isolation (404 cross-scope).
    let unauth_cover = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(m_poster_url)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth_cover.status(), StatusCode::UNAUTHORIZED);

    let cross_scope_cover = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!(
                    "/sonarr/MediaCover/{}/poster.jpg?apikey={api_key}",
                    movie_target.summary.id.as_i64()
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cross_scope_cover.status(), StatusCode::NOT_FOUND);

    // 2. GET /radarr/api/v3/history?includeMovie=true ("Downloaded Recently")
    let (st, radarr_hist) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/history?page=1&pageSize=25&includeMovie=true",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let h0 = &radarr_hist["records"].as_array().unwrap()[0];
    assert!(h0["movie"].is_object(), "includeMovie=true must embed full movie: {h0}");
    assert_eq!(h0["movie"]["tmdbId"], 693134);
    assert!(h0["data"].is_object(), "history data must never be null: {h0}");
    assert!(h0["movieId"].is_i64());
    assert!(h0["quality"]["quality"]["source"].is_string());

    // 3. GET /sonarr/api/v3/history?includeSeries=true&includeEpisode=true ("Downloaded Recently")
    let (st, sonarr_hist) = arr_req(
        &app,
        Method::GET,
        "/sonarr/api/v3/history?page=1&pageSize=25&includeSeries=true&includeEpisode=true",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let sh0 = &sonarr_hist["records"].as_array().unwrap()[0];
    assert!(sh0["series"].is_object(), "includeSeries=true must embed series: {sh0}");
    assert_eq!(sh0["series"]["tvdbId"], 371980);
    assert!(sh0["episode"].is_object(), "includeEpisode=true must embed episode: {sh0}");
    assert_eq!(sh0["episode"]["seasonNumber"], 1);
    assert!(sh0["data"].is_object(), "history data must default to empty object: {sh0}");

    // 4. GET /radarr/api/v3/calendar & /sonarr/api/v3/calendar?includeSeries=true ("Upcoming")
    let start_s = today.format("%Y-%m-%d").to_string();
    let end_s = (today + chrono::Duration::days(10))
        .format("%Y-%m-%d")
        .to_string();
    let (st, radarr_cal) = arr_req(
        &app,
        Method::GET,
        &format!("/radarr/api/v3/calendar?start={start_s}&end={end_s}"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let rc0 = &radarr_cal.as_array().unwrap()[0];
    assert_eq!(rc0["tmdbId"], 693134);
    assert!(rc0["ratings"]["tmdb"].is_object());
    assert!(rc0["images"].as_array().unwrap().len() == 2);

    let (st, sonarr_cal) = arr_req(
        &app,
        Method::GET,
        &format!("/sonarr/api/v3/calendar?start={start_s}&end={end_s}&includeSeries=true"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let sc0 = &sonarr_cal.as_array().unwrap()[0];
    assert!(sc0["airDateUtc"].as_str().unwrap().contains('T'));
    assert_eq!(sc0["series"]["tvdbId"], 371980);
    assert!(sc0["series"]["ratings"].is_object());
    assert_eq!(sc0["series"]["images"].as_array().unwrap().len(), 2);
    let s_poster_url = sc0["series"]["images"][0]["url"].as_str().unwrap();
    assert!(
        s_poster_url.starts_with("/sonarr/MediaCover/") && s_poster_url.contains("lastWrite="),
        "expected Sonarr local MediaCover URL with lastWrite, got {s_poster_url}"
    );
}

#[tokio::test]
async fn local_artwork_cache_v1_and_mediacover_end_to_end() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const TINY_JPEG: &[u8] = &[
        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x01, 0x00,
        0x48, 0x00, 0x48, 0x00, 0x00, 0xFF, 0xDB, 0x00, 0x43, 0x00, 0x03, 0x02, 0x02, 0x03, 0x02,
        0x02, 0x03, 0x03, 0x03, 0x03, 0x04, 0x03, 0x03, 0x04, 0x05, 0x08, 0x05, 0x05, 0x04, 0x04,
        0x05, 0x0A, 0x07, 0x07, 0x06, 0x08, 0x0C, 0x0A, 0x0C, 0x0C, 0x0B, 0x0A, 0x0B, 0x0B, 0x0D,
        0x0E, 0x12, 0x10, 0x0D, 0x0E, 0x11, 0x0E, 0x0B, 0x0B, 0x10, 0x16, 0x10, 0x11, 0x13, 0x14,
        0x15, 0x15, 0x15, 0x0C, 0x0F, 0x17, 0x18, 0x16, 0x14, 0x18, 0x12, 0x14, 0x15, 0x14, 0xFF,
        0xC0, 0x00, 0x0B, 0x08, 0x00, 0x01, 0x00, 0x01, 0x01, 0x01, 0x11, 0x00, 0xFF, 0xC4, 0x00,
        0x14, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0xFF, 0xC4, 0x00, 0x14, 0x10, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xFF, 0xDA, 0x00, 0x08,
        0x01, 0x01, 0x00, 0x00, 0x3F, 0x00, 0x37, 0xFF, 0xD9,
    ];

    let mock_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/poster.jpg"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(TINY_JPEG))
        .mount(&mock_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/fanart.jpg"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(TINY_JPEG))
        .mount(&mock_server)
        .await;

    let (dir, runtime, app, _admin, api_key) =
        boot_admin_env("artwork_http_e2e.sqlite", ProxyConfig::default()).await;
    runtime.artwork.set_allow_local_fetch_for_tests(true);
    marquee_core::ArtworkService::spawn_worker(runtime.clone());

    let (_, admin_session) = runtime
        .auth
        .login_local("admin", "StrongPassword123!", None, None)
        .await
        .expect("admin login");
    let admin_cookie = format!("marquee_v2_session={admin_session}");

    let movies_root = dir.path().join("movies_art");
    std::fs::create_dir_all(&movies_root).unwrap();
    let movie_lib = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "Movies Art".to_string(),
            media_type: MediaType::Movie,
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
            is_default: true,
            root_folders: vec![movies_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let poster_url = format!("{}/poster.jpg", mock_server.uri());
    let fanart_url = format!("{}/fanart.jpg", mock_server.uri());
    let movie = runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Artwork E2E".to_string(),
            year: Some(2025),
            overview: None,
            status: Some("released".to_string()),
            poster_url: Some(poster_url.clone()),
            backdrop_url: Some(fanart_url),
            runtime_mins: Some(115),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "515151".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    let target = runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie.id,
            library_id: movie_lib.id,
            root_folder_id: movie_lib.root_folders[0].id,
            label: "Default".to_string(),
            edition: None,
            preferred_language: None,
            folder_path: "Artwork E2E (2025)".to_string(),
            quality_profile_id: movie_lib.default_quality_profile_id,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();

    // 1. GET /api/v1/artwork/media/{media_id}/poster?size=250 -> 200 image/jpeg + ETag + nosniff
    let art_uri = format!("/api/v1/artwork/media/{}/poster?size=250", movie.id.as_i64());
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(&art_uri)
                .header("X-Api-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        res.headers().get(axum::http::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some("image/jpeg")
    );
    assert_eq!(
        res.headers().get(axum::http::header::X_CONTENT_TYPE_OPTIONS).and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    let etag = res
        .headers()
        .get(axum::http::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .expect("ETag header")
        .to_string();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    assert!(bytes.starts_with(&[0xFF, 0xD8]), "expected JPEG SOI header");

    // 2. GET /api/v1/media/{media_id} exposes 12-hex poster_rev while preserving canonical poster_url
    let (st, media_json) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/media/{}", movie.id.as_i64()),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let poster_rev = media_json["poster_rev"].as_str().expect("poster_rev");
    assert_eq!(poster_rev.len(), 12);
    assert!(poster_rev.chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(media_json["poster_url"].as_str(), Some(poster_url.as_str()));

    // 3. Revisioned URL sets immutable Cache-Control and honors If-None-Match -> 304
    let rev_uri = format!(
        "/api/v1/artwork/media/{}/poster?size=250&v={poster_rev}",
        movie.id.as_i64()
    );
    let rev_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(&rev_uri)
                .header("X-Api-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(rev_res.status(), StatusCode::OK);
    assert_eq!(
        rev_res
            .headers()
            .get(axum::http::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("private, max-age=31536000, immutable")
    );

    let not_mod = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(&rev_uri)
                .header("X-Api-Key", &api_key)
                .header(axum::http::header::IF_NONE_MATCH, &etag)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(not_mod.status(), StatusCode::NOT_MODIFIED);

    // 4. Radarr /movie images[] URL & both /MediaCover and /api/v3/mediacover serve JPEG
    let (st, movies) = arr_req(&app, Method::GET, "/radarr/api/v3/movie", Some(&api_key), None).await;
    assert_eq!(st, StatusCode::OK);
    let m_url = movies[0]["images"][0]["url"].as_str().unwrap();
    let expected_prefix = format!("/radarr/MediaCover/{}/poster.jpg?lastWrite=", target.summary.id.as_i64());
    assert!(m_url.starts_with(&expected_prefix), "unexpected url: {m_url}");

    let mc_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("{m_url}&apikey={api_key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(mc_res.status(), StatusCode::OK);
    assert_eq!(
        mc_res.headers().get(axum::http::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some("image/jpeg")
    );

    let v3_mc_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!(
                    "/radarr/api/v3/mediacover/{}/poster-250.jpg",
                    target.summary.id.as_i64()
                ))
                .header("X-Api-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(v3_mc_res.status(), StatusCode::OK);
    assert_eq!(
        v3_mc_res.headers().get(axum::http::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some("image/jpeg")
    );

    // 5. GET /api/v1/system/artwork/stats
    let (st, stats_json) = send_json(
        &app,
        Method::GET,
        "/api/v1/system/artwork/stats",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(stats_json["cached_items"].as_u64().unwrap() >= 1);
    assert!(stats_json["total_bytes"].as_u64().unwrap() > 0);

    // 6. POST /api/v1/system/artwork/sync -> 202 Accepted
    let (st, sync_json) = send_json(
        &app,
        Method::POST,
        "/api/v1/system/artwork/sync",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    assert!(sync_json.get("job_id").is_some());

    // 7. DELETE /api/v1/system/artwork/cache rejects API key (403) and succeeds for Admin session (200)
    let (st, _) = send_json(
        &app,
        Method::DELETE,
        "/api/v1/system/artwork/cache",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _, cleared_json) = send(
        &app,
        Method::DELETE,
        "/api/v1/system/artwork/cache",
        &[("Cookie", admin_cookie.as_str()), ("X-Requested-With", "Marquee")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(cleared_json["cleared_rows"].as_u64().unwrap() >= 1);

    // 8. Phase 2: banner & clearlogo caching, collection rejection, and MediaCoverProxy security.
    Mock::given(method("GET"))
        .and(path("/banner.jpg"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(TINY_JPEG))
        .mount(&mock_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/clearlogo.png"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(TINY_JPEG))
        .mount(&mock_server)
        .await;
    let banner_url = format!("{}/banner.jpg", mock_server.uri());
    let clearlogo_url = format!("{}/clearlogo.png", mock_server.uri());
    {
        use marquee_db::entities::media_artwork;
        use marquee_db::migration::sea_orm::{ActiveModelTrait, Set};
        let now = chrono::Utc::now().fixed_offset();
        let mid = movie.id.as_i64();
        let b_url = banner_url.clone();
        let c_url = clearlogo_url.clone();
        runtime
            .db
            .write_tx_retry(|tx| {
                let b_url = b_url.clone();
                let c_url = c_url.clone();
                Box::pin(async move {
                    for (kind, url) in [("banner", b_url), ("clearlogo", c_url)] {
                        let hash = marquee_core::crypto::sha256_hex(&url);
                        media_artwork::ActiveModel {
                            media_item_id: Set(Some(mid)),
                            season_id: Set(None),
                            collection_id: Set(None),
                            kind: Set(kind.to_string()),
                            source_url: Set(url),
                            source_url_hash: Set(hash),
                            state: Set("pending".to_string()),
                            byte_size: Set(0),
                            variants_mask: Set(0),
                            failure_count: Set(0),
                            updated_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?;
                    }
                    Ok::<(), marquee_core::CoreError>(())
                })
            })
            .await
            .unwrap();
    }

    // Native v1 serves banner-70 (JPEG) and clearlogo (PNG with alpha preserved).
    let b_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/v1/artwork/media/{}/banner?size=70", movie.id.as_i64()))
                .header("X-Api-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(b_res.status(), StatusCode::OK);
    assert_eq!(
        b_res.headers().get(axum::http::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some("image/jpeg")
    );
    let b_bytes = b_res.into_body().collect().await.unwrap().to_bytes();
    assert!(b_bytes.starts_with(&[0xFF, 0xD8]));

    let c_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/v1/artwork/media/{}/clearlogo", movie.id.as_i64()))
                .header("X-Api-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(c_res.status(), StatusCode::OK);
    assert_eq!(
        c_res.headers().get(axum::http::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some("image/png")
    );
    let c_bytes = c_res.into_body().collect().await.unwrap().to_bytes();
    assert!(c_bytes.starts_with(b"\x89PNG"));

    // Arr v3 /MediaCover serves banner-70.jpg and clearlogo.png.
    let arr_b = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!(
                    "/radarr/MediaCover/{}/banner-70.jpg?apikey={api_key}",
                    target.summary.id.as_i64()
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(arr_b.status(), StatusCode::OK);
    assert_eq!(
        arr_b.headers().get(axum::http::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some("image/jpeg")
    );

    let arr_c = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!(
                    "/radarr/MediaCover/{}/clearlogo.png?apikey={api_key}",
                    target.summary.id.as_i64()
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(arr_c.status(), StatusCode::OK);
    assert_eq!(
        arr_c.headers().get(axum::http::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some("image/png")
    );

    // Collections reject clearlogo & banner (400 Bad Request).
    let (col_logo_st, _) = send_json(
        &app,
        Method::GET,
        "/api/v1/artwork/collections/1/clearlogo",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(col_logo_st, StatusCode::BAD_REQUEST);

    // MediaCoverProxy enforces auth (401), RBAC (403), and rejects tampered tokens (404).
    let valid_token = runtime
        .artwork
        .sign_proxy_token("https://image.tmdb.org/t/p/w500/example.jpg", "poster.jpg")
        .expect("signed proxy token");
    let proxy_unauth = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/radarr/MediaCoverProxy/{valid_token}/poster.jpg"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(proxy_unauth.status(), StatusCode::UNAUTHORIZED);

    let (_, narrow_key) = runtime
        .auth
        .create_api_key(
            _admin.user_id,
            "QueueOnlyProxyTest",
            Some(vec!["queue.view".to_string()]),
        )
        .await
        .unwrap();
    let proxy_forbidden = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/radarr/MediaCoverProxy/{valid_token}/poster.jpg"))
                .header("X-Api-Key", &narrow_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(proxy_forbidden.status(), StatusCode::FORBIDDEN);

    // Library-scoped MediaCoverProxy must enforce library.view BEFORE checking library existence (no 404 oracle).
    let scoped_proxy_forbidden = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!(
                    "/arr/library/999999/MediaCoverProxy/{valid_token}/poster.jpg"
                ))
                .header("X-Api-Key", &narrow_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(scoped_proxy_forbidden.status(), StatusCode::FORBIDDEN);

    let mut bad_token = valid_token.clone();
    bad_token.replace_range(0..1, if bad_token.starts_with('0') { "1" } else { "0" });
    let proxy_tampered = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/radarr/MediaCoverProxy/{bad_token}/poster.jpg"))
                .header("X-Api-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(proxy_tampered.status(), StatusCode::NOT_FOUND);

    // Unadded Radarr movie lookup emits signed /radarr/MediaCoverProxy URL for TMDB poster.
    let lookup_movie = runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Proxy Preview Film".to_string(),
            year: Some(2026),
            overview: None,
            status: Some("released".to_string()),
            poster_url: Some("https://image.tmdb.org/t/p/w500/proxy_preview.jpg".to_string()),
            backdrop_url: None,
            runtime_mins: Some(110),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "626262".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    assert!(lookup_movie.id.as_i64() > 0);
    let (st, lookup_arr) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/movie/lookup?term=tmdb:626262",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let lp_url = lookup_arr[0]["images"][0]["url"].as_str().expect("lookup url");
    assert!(
        lp_url.starts_with("/radarr/MediaCoverProxy/") && lp_url.ends_with("/poster.jpg"),
        "expected signed MediaCoverProxy URL, got {lp_url}"
    );
    assert_eq!(
        lookup_arr[0]["images"][0]["remoteUrl"].as_str(),
        Some("https://image.tmdb.org/t/p/w500/proxy_preview.jpg")
    );

    // 9. Library-scoped /arr/library/{library_id}/api/v3/mediacover* routes + zero-perm oracle check
    let (st, lib_mc) = arr_req(
        &app,
        Method::GET,
        &format!(
            "/arr/library/{}/api/v3/mediacover/{}/poster-250.jpg",
            movie_lib.id.as_i64(),
            movie.id.as_i64()
        ),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "library-scoped mediacover failed: {lib_mc}");

    let (st, lib_col_mc) = arr_req(
        &app,
        Method::GET,
        &format!(
            "/arr/library/{}/api/v3/mediacover/collection/999999/poster.jpg",
            movie_lib.id.as_i64()
        ),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "library-scoped collection mediacover should route and 404: {lib_col_mc}");

    let proxy_token = lp_url
        .split('/')
        .nth(3)
        .expect("proxy token segment");
    let (st, lib_proxy) = arr_req(
        &app,
        Method::GET,
        &format!(
            "/arr/library/{}/api/v3/mediacoverproxy/{proxy_token}/poster.jpg",
            movie_lib.id.as_i64()
        ),
        Some(&api_key),
        None,
    )
    .await;
    assert_ne!(st, StatusCode::UNAUTHORIZED, "library-scoped proxy must auth: {lib_proxy}");
    assert_ne!(st, StatusCode::FORBIDDEN, "library-scoped proxy must authorize: {lib_proxy}");

    // Zero-permission caller must get 403 (not 404 library-existence oracle) on unknown library ID.
    let zero_user = runtime
        .iam
        .create_user(
            marquee_core::CreateUserInput {
                username: "zero_mc".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("StrongPassword123!".to_string())),
                role_ids: vec![],
                disabled: false,
            },
            None,
            marquee_core::AuditContext::default(),
        )
        .await
        .unwrap();
    let (_, zero_key) = runtime
        .auth
        .create_api_key(zero_user.id, "zero-mc-key", None)
        .await
        .unwrap();
    let (st, _) = arr_req(
        &app,
        Method::GET,
        "/arr/library/999999/api/v3/mediacover/1/poster.jpg",
        Some(&zero_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "zero-perm caller must not probe library existence");

    // 10. Arr v3 quality endpoints reject non-object bodies, invalid preferredProtocol, and negative delays with 400.
    for (method, path, body) in [
        (Method::POST, "/radarr/api/v3/qualityprofile", json!([])),
        (Method::POST, "/radarr/api/v3/customformat", json!([])),
        (
            Method::POST,
            "/radarr/api/v3/delayprofile",
            json!({ "preferredProtocol": "pigeon" }),
        ),
        (
            Method::POST,
            "/radarr/api/v3/delayprofile",
            json!({ "preferredProtocol": "usenet", "usenetDelay": -10 }),
        ),
    ] {
        let (st, resp) = arr_req(&app, method.clone(), path, Some(&api_key), Some(body)).await;
        assert_eq!(
            st,
            StatusCode::BAD_REQUEST,
            "{method} {path} must reject invalid payload with 400: {resp}"
        );
    }

    // 11. Clean shutdown of background artwork workers
    runtime.shutdown.cancel();
    runtime.tasks.close();
    runtime.tasks.wait().await;
}
