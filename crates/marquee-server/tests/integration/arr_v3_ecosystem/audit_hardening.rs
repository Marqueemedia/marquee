//! Regression tests for the Arr v3 audit hardening pass (H-1..H-11, M-5, M-6, M-8, M-9, M-10).

use super::*;
use marquee_core::{
    ChannelPublicConfig, CreateVersionTargetInput, EnqueueJobRequest, JOB_CONFIG_BACKUP,
    JOB_LIBRARY_RESCAN, JOB_RSS_SYNC, SaveDelayProfileInput, SaveNotificationChannelInput,
    SaveQualityProfileInput, UpsertMovieInput, UpsertSeriesInput,
};
use marquee_domain::quality::{CANONICAL_QUALITIES, QualityTierConfig};
use marquee_domain::{
    EpisodeOrdering, ExternalIdProvider, NotificationChannelType, PreferredProtocol, ProfileMode,
    QueueClass, RuleMediaScope, SeriesType, SourceKind, VirtualMediaType,
};

async fn create_test_lib(
    dir: &TempDir,
    runtime: &AppRuntime,
    name: &str,
    folder: &str,
    media_type: MediaType,
) -> marquee_core::LibraryView {
    let root = dir.path().join(folder);
    std::fs::create_dir_all(&root).unwrap();
    runtime
        .libraries
        .create(CreateLibraryInput {
            name: name.to_string(),
            media_type,
            default_quality_profile_id: None,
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
            root_folders: vec![root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn arr_v3_audit_h1_h2_h3_rbac_and_command_boundaries() {
    let (dir, runtime, app, admin, admin_key) =
        boot_admin_env("arr_v3_audit_h1_h3.sqlite", ProxyConfig::default()).await;
    let movie_lib = create_test_lib(&dir, &runtime, "Movies", "m_h1", MediaType::Movie).await;

    let (_, view_key) = runtime
        .auth
        .create_api_key(admin.user_id, "ViewOnly", Some(vec!["library.view".into()]))
        .await
        .unwrap();
    let (_, queue_view_key) = runtime
        .auth
        .create_api_key(admin.user_id, "QueueViewOnly", Some(vec!["queue.view".into()]))
        .await
        .unwrap();
    let (_, settings_only_key) = runtime
        .auth
        .create_api_key(
            admin.user_id,
            "SettingsOnly",
            Some(vec!["system.settings".into()]),
        )
        .await
        .unwrap();

    // H-1: Pre-body RBAC rejects unauthorized callers with 403 before JSON/field validation (400/422).
    for (method, path) in [
        (Method::POST, "/radarr/api/v3/movie"),
        (Method::POST, "/sonarr/api/v3/series"),
        (Method::POST, "/radarr/api/v3/qualityprofile"),
        (Method::POST, "/radarr/api/v3/customformat"),
        (Method::POST, "/radarr/api/v3/delayprofile"),
        (Method::POST, "/radarr/api/v3/exclusions"),
        (Method::PUT, "/radarr/api/v3/config/naming"),
        (Method::POST, "/radarr/api/v3/indexer"),
        (Method::POST, "/radarr/api/v3/notification"),
        (Method::PUT, "/radarr/api/v3/collection/1"),
        (Method::DELETE, "/radarr/api/v3/queue/1"),
        (Method::POST, "/radarr/api/v3/manualimport"),
        (Method::POST, "/radarr/api/v3/command"),
    ] {
        let (st, _) = arr_req(&app, method.clone(), path, Some(&view_key), Some(json!({}))).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "expected 403 for {method} {path}");
    }

    // H-2: Non-admin with system.settings running Backup is downgraded to config_json.
    let (st, cmd) = arr_req(
        &app,
        Method::POST,
        "/api/v3/command",
        Some(&settings_only_key),
        Some(json!({ "name": "Backup" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let backup_job_id = cmd["id"].as_i64().unwrap();
    let backup_job = runtime.jobs.get(JobId::new(backup_job_id)).await.unwrap();
    assert_eq!(backup_job.kind, JOB_CONFIG_BACKUP);
    assert_eq!(backup_job.payload["kind"], "config_json");
    assert_eq!(
        backup_job.dedup_key.as_deref(),
        Some("config_backup:config_json")
    );

    // H-3: GET /command* accepts queue.view or library.view and filters job kinds per permission.
    let lib_job = runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_LIBRARY_RESCAN.to_string(),
            queue_class: QueueClass::DiskIo,
            dedup_key: Some("test:lib_scan".into()),
            priority: 5,
            payload: json!({ "library_id": movie_lib.id.as_i64(), "arr_scope": "radarr" }),
            max_attempts: 1,
            created_by_user_id: Some(admin.user_id),
        })
        .await
        .unwrap();
    let rss_job = runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_RSS_SYNC.to_string(),
            queue_class: QueueClass::ExternalApi,
            dedup_key: Some("test:rss".into()),
            priority: 5,
            payload: json!({ "arr_scope": "radarr" }),
            max_attempts: 1,
            created_by_user_id: Some(admin.user_id),
        })
        .await
        .unwrap();

    let (st, q_cmds) = arr_req(&app, Method::GET, "/api/v3/command", Some(&queue_view_key), None).await;
    assert_eq!(st, StatusCode::OK);
    let q_ids: Vec<i64> = q_cmds
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["id"].as_i64())
        .collect();
    assert!(q_ids.contains(&rss_job.job_id.as_i64()));
    assert!(!q_ids.contains(&lib_job.job_id.as_i64()));
    assert!(!q_ids.contains(&backup_job_id));

    let (st, v_cmds) = arr_req(&app, Method::GET, "/api/v3/command", Some(&view_key), None).await;
    assert_eq!(st, StatusCode::OK);
    let v_ids: Vec<i64> = v_cmds
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["id"].as_i64())
        .collect();
    assert!(v_ids.contains(&lib_job.job_id.as_i64()));
    assert!(!v_ids.contains(&rss_job.job_id.as_i64()));
    assert!(!v_ids.contains(&backup_job_id));

    // M-10: Library-scoped diskspace returns only that library's roots (omits data_dir).
    let (st, ds) = arr_req(
        &app,
        Method::GET,
        &format!("/arr/library/{}/api/v3/diskspace", movie_lib.id.as_i64()),
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let paths: Vec<&str> = ds
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["path"].as_str())
        .collect();
    assert_eq!(paths, vec![movie_lib.root_folders[0].path.as_str()]);
}

#[tokio::test]
async fn arr_v3_audit_h5_h6_h11_quality_scoping_and_preservation() {
    let (dir, runtime, app, _admin, admin_key) =
        boot_admin_env("arr_v3_audit_quality.sqlite", ProxyConfig::default()).await;
    let movie_lib = create_test_lib(&dir, &runtime, "Movies", "m_q", MediaType::Movie).await;
    let tv_lib = create_test_lib(&dir, &runtime, "Series", "s_q", MediaType::Series).await;

    // H-5: Delay profile scope isolation + non-Arr field preservation on PUT.
    let dp = runtime
        .quality
        .create_delay_profile(SaveDelayProfileInput {
            name: "Custom Movie Delay".into(),
            priority: 2,
            enabled: true,
            is_default: false,
            media_type: RuleMediaScope::Movie,
            enable_usenet: true,
            enable_torrent: true,
            preferred_protocol: PreferredProtocol::None,
            usenet_delay_mins: 60,
            torrent_delay_mins: 120,
            fallback_protocol_delay_mins: 15,
            min_usenet_age_mins: 30,
            bypass_if_highest_quality: true,
            bypass_if_above_cf_score: Some(100),
            tag_ids: vec![],
        })
        .await
        .unwrap();

    let (st, dp_get) = arr_req(
        &app,
        Method::GET,
        &format!("/arr/library/{}/api/v3/delayprofile/{}", movie_lib.id.as_i64(), dp.id.as_i64()),
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(dp_get["preferredProtocol"], "none");

    let (st, _) = arr_req(
        &app,
        Method::GET,
        &format!("/arr/library/{}/api/v3/delayprofile/{}", tv_lib.id.as_i64(), dp.id.as_i64()),
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, _) = arr_req(
        &app,
        Method::PUT,
        &format!("/radarr/api/v3/delayprofile/{}", dp.id.as_i64()),
        Some(&admin_key),
        Some(json!({
            "enableUsenet": true,
            "enableTorrent": true,
            "preferredProtocol": "torrent",
            "usenetDelay": 10,
            "torrentDelay": 20,
            "order": 3
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let after = runtime.quality.get_delay_profile(dp.id).await.unwrap();
    assert_eq!(after.name, "Custom Movie Delay");
    assert!(!after.is_default);
    assert_eq!(after.fallback_protocol_delay_mins, 15);
    assert_eq!(after.min_usenet_age_mins, 30);

    // H-6 & M-1: qualitydefinition scope isolation & strict numeric validation.
    let (_, movie_defs) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/qualitydefinition",
        Some(&admin_key),
        None,
    )
    .await;
    let movie_def_id = movie_defs[0]["id"].as_i64().unwrap();
    let (st, _) = arr_req(
        &app,
        Method::GET,
        &format!("/sonarr/api/v3/qualitydefinition/{movie_def_id}"),
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = arr_req(
        &app,
        Method::PUT,
        &format!("/radarr/api/v3/qualitydefinition/{movie_def_id}"),
        Some(&admin_key),
        Some(json!({ "minSize": 0, "maxSize": "invalid" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = arr_req(
        &app,
        Method::PUT,
        "/radarr/api/v3/qualitydefinition/update",
        Some(&admin_key),
        Some(json!([{ "id": 0, "minSize": 0 }])),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // H-11: Quality profile language mapping, group allowed, and MB/min carry-forward on PUT.
    let mut qualities: Vec<QualityTierConfig> = CANONICAL_QUALITIES
        .iter()
        .map(|name| QualityTierConfig {
            name: (*name).to_string(),
            allowed: false,
            min_mb_per_min: None,
            max_mb_per_min: None,
            preferred_mb_per_min: None,
            group: None,
        })
        .collect();
    if let Some(q1) = qualities.iter_mut().find(|q| q.name == "WEBDL-1080p") {
        q1.allowed = false;
        q1.group = Some("WEB 1080p".into());
        q1.min_mb_per_min = Some(12.5);
        q1.max_mb_per_min = Some(85.0);
    }
    if let Some(q2) = qualities.iter_mut().find(|q| q.name == "WEBRip-1080p") {
        q2.allowed = true;
        q2.group = Some("WEB 1080p".into());
    }
    let qp = runtime
        .quality
        .create_profile(SaveQualityProfileInput {
            name: "Japanese Group".into(),
            media_type: VirtualMediaType::Movie,
            language: "Japanese".into(),
            mode: ProfileMode::Advanced,
            upgrade_allowed: true,
            cutoff_quality: "WEB 1080p".into(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities,
            format_scores: Default::default(),
            simple_config: None,
        })
        .await
        .unwrap();
    let (st, mut qp_json) = arr_req(
        &app,
        Method::GET,
        &format!("/radarr/api/v3/qualityprofile/{}", qp.id.as_i64()),
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(qp_json["language"]["id"], 8);
    assert_eq!(qp_json["language"]["name"], "Japanese");
    let group_item = qp_json["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["name"] == "WEB 1080p")
        .unwrap();
    assert_eq!(group_item["allowed"], true);
    assert_eq!(qp_json["cutoff"], group_item["id"]);

    qp_json["name"] = json!("Japanese Group Renamed");
    let (st, _) = arr_req(
        &app,
        Method::PUT,
        &format!("/radarr/api/v3/qualityprofile/{}", qp.id.as_i64()),
        Some(&admin_key),
        Some(qp_json),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let qp_after = runtime.quality.get_profile(qp.id).await.unwrap();
    let webdl = qp_after
        .qualities
        .iter()
        .find(|q| q.name == "WEBDL-1080p")
        .unwrap();
    assert_eq!(webdl.min_mb_per_min, Some(12.5));
    assert_eq!(webdl.max_mb_per_min, Some(85.0));
}

#[tokio::test]
async fn arr_v3_audit_h8_h9_h10_m5_m6_m8_m9() {
    let (dir, runtime, app, _admin, admin_key) =
        boot_admin_env("arr_v3_audit_media_int.sqlite", ProxyConfig::default()).await;
    let movie_lib = create_test_lib(&dir, &runtime, "Movies", "m_h8", MediaType::Movie).await;
    let tv_lib = create_test_lib(&dir, &runtime, "Series", "s_h8", MediaType::Series).await;

    // H-8: PUT /series with monitored: false + monitored season keeps series unmonitored.
    let series_item = runtime
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Parent Flag Test".into(),
            year: Some(2024),
            overview: None,
            status: Some("Returning Series".into()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(45),
            content_rating: None,
            original_language: None,
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: None,
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::Tvdb, "888001".into())],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();
    runtime
        .catalog
        .sync_seasons_and_episodes(
            series_item.id,
            vec![UpsertSeasonInput {
                season_number: 1,
                name: Some("Season 1".into()),
                overview: None,
                poster_url: None,
                air_date: Some("2024-01-01".into()),
                episodes: vec![UpsertEpisodeInput {
                    episode_number: 1,
                    tvdb_id: None,
                    absolute_number: Some(1),
                    scene_season_number: None,
                    scene_episode_number: None,
                    scene_absolute_number: None,
                    title: Some("Pilot".into()),
                    overview: None,
                    air_date: Some("2024-01-01".into()),
                    air_timestamp: None,
                    runtime_mins: Some(45),
                }],
            }],
            None,
        )
        .await
        .unwrap();
    let series_target = runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: series_item.id,
            library_id: tv_lib.id,
            root_folder_id: tv_lib.root_folders[0].id,
            label: "Default".into(),
            folder_path: "Parent Flag Test".into(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::None,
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
    let (st, put_res) = arr_req(
        &app,
        Method::PUT,
        &format!("/sonarr/api/v3/series/{}", series_target.summary.id.as_i64()),
        Some(&admin_key),
        Some(json!({
            "monitored": false,
            "seasons": [{ "seasonNumber": 1, "monitored": true }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(put_res["monitored"], false);

    // H-9: POST /series with addOptions.monitor = "none" ignores seasons[].monitored = true.
    let h9_item = runtime
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Selective Preset Test".into(),
            year: Some(2024),
            overview: None,
            status: Some("Returning Series".into()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(45),
            content_rating: None,
            original_language: None,
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: None,
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::Tvdb, "888002".into())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    runtime
        .catalog
        .sync_seasons_and_episodes(
            h9_item.id,
            vec![UpsertSeasonInput {
                season_number: 1,
                name: Some("Season 1".into()),
                overview: None,
                poster_url: None,
                air_date: Some("2024-01-01".into()),
                episodes: vec![UpsertEpisodeInput {
                    episode_number: 1,
                    tvdb_id: None,
                    absolute_number: Some(1),
                    scene_season_number: None,
                    scene_episode_number: None,
                    scene_absolute_number: None,
                    title: Some("Pilot".into()),
                    overview: None,
                    air_date: Some("2024-01-01".into()),
                    air_timestamp: None,
                    runtime_mins: Some(45),
                }],
            }],
            None,
        )
        .await
        .unwrap();
    let (st, add_res) = arr_req(
        &app,
        Method::POST,
        "/sonarr/api/v3/series",
        Some(&admin_key),
        Some(json!({
            "title": "Selective Preset Test",
            "tvdbId": 888002,
            "rootFolderPath": tv_lib.root_folders[0].path,
            "folder": "Selective Preset Test",
            "monitored": true,
            "addOptions": { "monitor": "none" },
            "seasons": [{ "seasonNumber": 1, "monitored": true }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(add_res["statistics"]["episodeCount"], 0);

    // H-10: applyTags defaults to "add" on movie editor.
    let tag_a = runtime.tags.create("TagA").await.unwrap();
    let tag_b = runtime.tags.create("TagB").await.unwrap();
    let movie_item = runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Editor Tags Movie".into(),
            year: Some(2024),
            overview: None,
            status: Some("Released".into()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(100),
            content_rating: None,
            original_language: None,
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "991100".into())],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();
    let movie_target = runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie_item.id,
            library_id: movie_lib.id,
            root_folder_id: movie_lib.root_folders[0].id,
            label: "Default".into(),
            folder_path: "Editor Tags Movie (2024)".into(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![tag_a.id],
            inherit_library_defaults: true,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();
    let (st, edited) = arr_req(
        &app,
        Method::PUT,
        "/radarr/api/v3/movie/editor",
        Some(&admin_key),
        Some(json!({
            "movieIds": [movie_target.summary.id.as_i64()],
            "tags": [tag_b.id.as_i64()]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let result_tags: Vec<i64> = edited[0]["tags"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_i64)
        .collect();
    assert!(result_tags.contains(&tag_a.id.as_i64()));
    assert!(result_tags.contains(&tag_b.id.as_i64()));

    // M-5: Notification PUT preserves non-Arr flags & caps tags at 100.
    let notif = runtime
        .notifications
        .create(SaveNotificationChannelInput {
            name: "Keep Flags".into(),
            channel_type: NotificationChannelType::Webhook,
            enabled: false,
            allow_insecure_tls: true,
            on_grab: false,
            on_import: true,
            on_upgrade: true,
            on_rename: false,
            on_delete: false,
            on_download_failed: false,
            on_health_issue: true,
            on_request_pending: true,
            on_request_approved: true,
            on_request_declined: false,
            on_request_available: true,
            tag_ids: vec![],
            config: ChannelPublicConfig {
                url: Some("https://example.com/hook".into()),
                ..Default::default()
            },
            secrets: None,
        })
        .await
        .unwrap();
    let (st, _) = arr_req(
        &app,
        Method::PUT,
        &format!("/radarr/api/v3/notification/{}", notif.id.as_i64()),
        Some(&admin_key),
        Some(json!({
            "name": "Keep Flags Updated",
            "implementation": "Webhook",
            "fields": [{ "name": "url", "value": "https://example.com/hook" }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let notif_after = runtime.notifications.get(notif.id).await.unwrap();
    assert!(!notif_after.enabled);
    assert!(notif_after.allow_insecure_tls);
    assert!(!notif_after.on_download_failed);
    assert!(notif_after.on_request_pending);
    assert!(notif_after.on_request_approved);
    assert!(notif_after.on_request_available);

    let too_many_tags: Vec<i64> = (1..=101).collect();
    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/notification",
        Some(&admin_key),
        Some(json!({
            "name": "TooMany",
            "implementation": "Webhook",
            "fields": [{ "name": "url", "value": "https://example.com/hook" }],
            "tags": too_many_tags
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // M-6: Indexer caps tags (100) and categories (500).
    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/indexer",
        Some(&admin_key),
        Some(json!({
            "name": "TooManyCats",
            "implementation": "Torznab",
            "fields": [
                { "name": "baseUrl", "value": "https://example.com" },
                { "name": "categories", "value": (1..=501).collect::<Vec<i32>>() }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // M-8: Releases rejects negative seasonNumber and >500 episodeIds.
    let (st, _) = arr_req(
        &app,
        Method::GET,
        &format!(
            "/sonarr/api/v3/release?seriesId={}&seasonNumber=-1",
            series_target.summary.id.as_i64()
        ),
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/sonarr/api/v3/release",
        Some(&admin_key),
        Some(json!({
            "seriesId": series_target.summary.id.as_i64(),
            "episodeIds": (1..=501).collect::<Vec<i64>>(),
            "guid": "x",
            "downloadUrl": "https://example.com/a.torrent",
            "title": "Test"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // M-9: Manual import rejects invalid importMode and path traversal.
    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/manualimport",
        Some(&admin_key),
        Some(json!([{
            "path": format!("{}/../escape.mkv", movie_lib.root_folders[0].path),
            "movieId": movie_target.summary.id.as_i64(),
            "importMode": "copy"
        }])),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/manualimport",
        Some(&admin_key),
        Some(json!([{
            "path": format!("{}/movie.mkv", movie_lib.root_folders[0].path),
            "movieId": movie_target.summary.id.as_i64(),
            "importMode": "bogus"
        }])),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}
