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
            default_label: None,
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
            on_issue_created: false,
            on_issue_resolved: false,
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

#[tokio::test]
async fn arr_v3_slice1b_manual_import_rbac_download_id_and_root_confinement() {
    use marquee_db::migration::sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let (dir, runtime, app, admin, admin_key) =
        boot_admin_env("arr_v3_slice1b.sqlite", ProxyConfig::default()).await;

    let mut mm_cfg = runtime.importer.get_media_management_config().await.unwrap();
    mm_cfg.use_hardlinks = false;
    mm_cfg.use_ffprobe = false;
    runtime
        .importer
        .update_media_management_config(mm_cfg)
        .await
        .unwrap();

    let movie_lib = create_test_lib(&dir, &runtime, "Movies", "m_s1b", MediaType::Movie).await;
    let tv_lib = create_test_lib(&dir, &runtime, "Series", "s_s1b", MediaType::Series).await;

    let movie_item = runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Slice1B Movie".to_string(),
            year: Some(2025),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(100),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "918273".to_string())],
            aliases: vec![],
            genres: vec![],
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
            folder_path: "Slice1B Movie (2025)".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();

    let show_a = runtime
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Slice1B Show A".to_string(),
            year: Some(2025),
            overview: None,
            status: Some("continuing".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(45),
            content_rating: None,
            original_language: Some("en".to_string()),
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: None,
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::Tvdb, "818281".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    runtime
        .catalog
        .sync_seasons_and_episodes(
            show_a.id,
            vec![UpsertSeasonInput {
                season_number: 1,
                name: Some("Season 1".to_string()),
                overview: None,
                poster_url: None,
                air_date: Some("2025-01-01".to_string()),
                episodes: vec![UpsertEpisodeInput {
                    episode_number: 1,
                    tvdb_id: None,
                    absolute_number: Some(1),
                    scene_season_number: None,
                    scene_episode_number: None,
                    scene_absolute_number: None,
                    title: Some("A1".to_string()),
                    overview: None,
                    air_date: Some("2025-01-01".to_string()),
                    air_timestamp: None,
                    runtime_mins: Some(45),
                }],
            }],
            None,
        )
        .await
        .unwrap();
    let show_a_ep1 = runtime
        .catalog
        .get_item(show_a.id)
        .await
        .unwrap()
        .seasons[0]
        .episodes[0]
        .id
        .as_i64();
    let show_a_target = runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: show_a.id,
            library_id: tv_lib.id,
            root_folder_id: tv_lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Slice1B Show A (2025)".to_string(),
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
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();

    let show_b = runtime
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Slice1B Show B".to_string(),
            year: Some(2025),
            overview: None,
            status: Some("continuing".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(45),
            content_rating: None,
            original_language: Some("en".to_string()),
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: None,
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::Tvdb, "818282".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    runtime
        .catalog
        .sync_seasons_and_episodes(
            show_b.id,
            vec![UpsertSeasonInput {
                season_number: 1,
                name: Some("Season 1".to_string()),
                overview: None,
                poster_url: None,
                air_date: Some("2025-01-01".to_string()),
                episodes: vec![UpsertEpisodeInput {
                    episode_number: 1,
                    tvdb_id: None,
                    absolute_number: Some(1),
                    scene_season_number: None,
                    scene_episode_number: None,
                    scene_absolute_number: None,
                    title: Some("B1".to_string()),
                    overview: None,
                    air_date: Some("2025-01-01".to_string()),
                    air_timestamp: None,
                    runtime_mins: Some(45),
                }],
            }],
            None,
        )
        .await
        .unwrap();
    let show_b_ep1 = runtime
        .catalog
        .get_item(show_b.id)
        .await
        .unwrap()
        .seasons[0]
        .episodes[0]
        .id
        .as_i64();

    // 1. Root-confinement bypass guard: seed_relocate_path = "/{category}" and "/etc/{category}"
    // must NEVER allow a non-system.settings principal to access files outside configured roots.
    let dl_dir = dir.path().join("torrents_s1b");
    let outside_dir = dir.path().join("outside_s1b");
    std::fs::create_dir_all(&dl_dir).unwrap();
    std::fs::create_dir_all(&outside_dir).unwrap();
    let outside_file = outside_dir.join("secret.mkv");
    std::fs::write(&outside_file, b"outside").unwrap();
    let torrent_movie = dl_dir.join("Slice1B.Movie.2025.1080p.WEB-DL.mkv");
    std::fs::write(&torrent_movie, b"torrent-movie-bytes").unwrap();
    let ep_file_a = dl_dir.join("Slice1B.Show.A.S01E01.1080p.WEB-DL.mkv");
    std::fs::write(&ep_file_a, b"ep-a-bytes").unwrap();
    let ep_file_b = dl_dir.join("Slice1B.Show.A.S01E01.Alt.1080p.WEB-DL.mkv");
    std::fs::write(&ep_file_b, b"ep-b-bytes").unwrap();

    let qbit_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&qbit_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/app/version"))
        .respond_with(ResponseTemplate::new(200).set_body_string("v5.0.3"))
        .mount(&qbit_srv)
        .await;
    let dl_dir_str = dl_dir.to_string_lossy().to_string();
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "hash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "name": "Slice1B.Movie.2025.1080p.WEB-DL",
                "size": 19,
                "progress": 1.0,
                "dlspeed": 0,
                "eta": 0,
                "state": "uploading",
                "category": "movies",
                "content_path": torrent_movie.to_string_lossy().to_string(),
                "save_path": dl_dir_str
            },
            {
                "hash": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                "name": "Untracked.Release.2025",
                "size": 19,
                "progress": 1.0,
                "dlspeed": 0,
                "eta": 0,
                "state": "uploading",
                "category": "other",
                "content_path": dl_dir_str,
                "save_path": dl_dir_str
            }
        ])))
        .mount(&qbit_srv)
        .await;

    let dc = runtime
        .acquisition
        .create_download_client(marquee_core::SaveDownloadClientInput {
            options: Default::default(),
            name: "Slice1BQbit".to_string(),
            client_type: marquee_domain::DownloadClientType::Qbittorrent,
            base_url: qbit_srv.uri(),
            username: None,
            secret: Some("tok".to_string()),
            category_movies: Some("movies".to_string()),
            category_tv: Some("tv".to_string()),
            category_anime: None,
            priority: 1,
            enabled: true,
            remove_completed: false,
            remove_failed: false,
            add_paused: false,
            ignore_tls_errors: false,
            seed_relocate_path: Some("/{category}".to_string()),
            tag_ids: vec![],
        })
        .await
        .unwrap();
    let etc_rejected = runtime
        .acquisition
        .create_download_client(marquee_core::SaveDownloadClientInput {
            options: Default::default(),
            name: "Slice1BEtc".to_string(),
            client_type: marquee_domain::DownloadClientType::Qbittorrent,
            base_url: "http://127.0.0.1:1".to_string(),
            username: None,
            secret: None,
            category_movies: None,
            category_tv: None,
            category_anime: None,
            priority: 2,
            enabled: false,
            remove_completed: false,
            remove_failed: false,
            add_paused: false,
            ignore_tls_errors: false,
            seed_relocate_path: Some("/etc/{category}".to_string()),
            tag_ids: vec![],
        })
        .await;
    assert!(
        matches!(etc_rejected, Err(marquee_core::CoreError::Validation { .. })),
        "expected Validation rejecting /etc/{{category}}, got {etc_rejected:?}"
    );
    // Also simulate a legacy DB row with seed_relocate_path = "/etc/{category}" for defense in depth.
    let now_legacy = chrono::Utc::now().fixed_offset();
    runtime
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                marquee_db::entities::download_clients::ActiveModel {
                    name: Set("Slice1BLegacyEtc".to_string()),
                    client_type: Set("qbittorrent".to_string()),
                    protocol: Set("torrent".to_string()),
                    base_url: Set("http://127.0.0.1:1".to_string()),
                    priority: Set(2),
                    enabled: Set(false),
                    remove_completed: Set(false),
                    remove_failed: Set(false),
                    add_paused: Set(false),
                    ignore_tls_errors: Set(false),
                    seed_relocate_path: Set(Some("/etc/{category}".to_string())),
                    created_at: Set(now_legacy),
                    updated_at: Set(now_legacy),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, marquee_core::CoreError>(())
            })
        })
        .await
        .unwrap();

    let non_settings_principal = marquee_core::AuthPrincipal {
        user_id: admin.user_id,
        username: admin.username.clone(),
        email: None,
        roles: vec![],
        permissions: vec![
            "library.view".to_string(),
            "library.manage".to_string(),
            "library.delete".to_string(),
        ]
        .into_iter()
        .collect(),
        auth_method: marquee_core::AuthMethod::ApiKey { scoped: false },
        api_key_id: None,
        session_token_hash: None,
        session_provider: None,
        session_subject: None,
        credential_expires_at: None,
        auth_epoch: 0,
    };
    let confined = runtime
        .ensure_path_within_configured_roots(&non_settings_principal, &outside_file, "forbidden")
        .await;
    assert!(
        matches!(confined, Err(marquee_core::CoreError::Forbidden(_))),
        "expected Forbidden for outside path with seed_relocate_path='/{{category}}', got {confined:?}"
    );

    // Add RPM for dl_dir and insert tracked download in NeedsManualImport for the torrent movie.
    runtime
        .acquisition
        .create_remote_path_mapping(marquee_core::SaveRemotePathMappingInput {
            host: "*".to_string(),
            remote_path: dl_dir.to_string_lossy().to_string(),
            local_path: dl_dir.to_string_lossy().to_string(),
        })
        .await
        .unwrap();
    let now = chrono::Utc::now().fixed_offset();
    let td_id = runtime
        .db
        .write_tx(|tx| {
            let cid = dc.id.as_i64();
            let mid = movie_item.id.as_i64();
            let tid = movie_target.summary.id.as_i64();
            Box::pin(async move {
                let td = marquee_db::entities::tracked_downloads::ActiveModel {
                    client_id: Set(Some(cid)),
                    external_id: Set(Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())),
                    protocol: Set("torrent".to_string()),
                    release_title: Set("Slice1B.Movie.2025.1080p.WEB-DL".to_string()),
                    media_item_id: Set(Some(mid)),
                    version_target_id: Set(Some(tid)),
                    state: Set(marquee_domain::DownloadState::NeedsManualImport
                        .as_str()
                        .to_string()),
                    grabbed_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, marquee_core::CoreError>(td.id)
            })
        })
        .await
        .unwrap();

    // 2. GET /api/v3/manualimport?downloadId=... requires queue.view and fails closed on scope.
    let (_, manage_only_key) = runtime
        .auth
        .create_api_key(
            admin.user_id,
            "ManageOnlyNoQueue",
            Some(vec!["library.manage".into(), "library.delete".into()]),
        )
        .await
        .unwrap();
    let (st, _) = arr_req(
        &app,
        Method::GET,
        "/api/v3/manualimport?downloadId=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        Some(&manage_only_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/manualimport?downloadId=bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // 2b. Non-queue.manage caller cannot attach NeedsManualImport downloadId even with Copy.
    let (_, no_q_manage_key) = runtime
        .auth
        .create_api_key(
            admin.user_id,
            "NoQueueManage",
            Some(vec![
                "queue.view".into(),
                "library.manage".into(),
                "library.delete".into(),
            ]),
        )
        .await
        .unwrap();
    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/manualimport",
        Some(&no_q_manage_key),
        Some(json!([{
            "path": torrent_movie.to_string_lossy().to_string(),
            "movieId": movie_target.summary.id.as_i64(),
            "downloadId": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "importMode": "Copy"
        }])),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 2c. Cross-media-item downloadId hijack is rejected with 400 Bad Request.
    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/api/v3/manualimport",
        Some(&admin_key),
        Some(json!([{
            "path": ep_file_a.to_string_lossy().to_string(),
            "seriesId": show_a_target.summary.id.as_i64(),
            "episodeIds": [show_a_ep1],
            "downloadId": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "importMode": "Copy"
        }])),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 3. POST /api/v3/manualimport with torrent downloadId + importMode="Auto" copies (does not move!)
    // and records tracked_download_id + protocol="torrent" in activity_history.
    let (st, body) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/manualimport",
        Some(&admin_key),
        Some(json!([{
            "path": torrent_movie.to_string_lossy().to_string(),
            "movieId": movie_target.summary.id.as_i64(),
            "downloadId": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "importMode": "Auto"
        }])),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "unexpected response: {body}");
    assert!(torrent_movie.exists(), "torrent Auto import MUST copy, not move");
    let td_after = marquee_db::entities::tracked_downloads::Entity::find_by_id(td_id)
        .one(runtime.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        td_after.state,
        marquee_domain::DownloadState::Imported.as_str()
    );
    let hist_rows = marquee_db::entities::activity_history::Entity::find()
        .filter(marquee_db::entities::activity_history::Column::TrackedDownloadId.eq(td_id))
        .all(runtime.db.read().conn())
        .await
        .unwrap();
    assert!(!hist_rows.is_empty());
    assert_eq!(hist_rows[0].protocol.as_deref(), Some("torrent"));

    // 4. Strict 4-case episodeIds validation + atomic batch pre-validation.
    let sid = show_a_target.summary.id.as_i64();
    for (bad_eps, expected) in [
        (json!([999_999_999]), StatusCode::NOT_FOUND),
        (json!([show_b_ep1]), StatusCode::NOT_FOUND),
        (json!(["bad"]), StatusCode::BAD_REQUEST),
        (json!([0]), StatusCode::BAD_REQUEST),
        (json!([-1]), StatusCode::BAD_REQUEST),
        (json!("not-an-array"), StatusCode::BAD_REQUEST),
        (json!([]), StatusCode::BAD_REQUEST),
    ] {
        let (st, _) = arr_req(
            &app,
            Method::POST,
            "/sonarr/api/v3/manualimport",
            Some(&admin_key),
            Some(json!([{
                "path": ep_file_a.to_string_lossy().to_string(),
                "seriesId": sid,
                "episodeIds": bad_eps,
                "importMode": "Copy"
            }])),
        )
        .await;
        assert_eq!(st, expected, "episodeIds={bad_eps}");
    }
    // Movie rejects non-empty episodeIds.
    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/manualimport",
        Some(&admin_key),
        Some(json!([{
            "path": torrent_movie.to_string_lossy().to_string(),
            "movieId": movie_target.summary.id.as_i64(),
            "episodeIds": [show_a_ep1],
            "importMode": "Copy"
        }])),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Atomic batch pre-validation: item 0 is valid Move, item 1 has foreign episodeId -> item 0 untouched.
    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/sonarr/api/v3/manualimport",
        Some(&admin_key),
        Some(json!([
            {
                "path": ep_file_a.to_string_lossy().to_string(),
                "seriesId": sid,
                "episodeIds": [show_a_ep1],
                "importMode": "Move"
            },
            {
                "path": ep_file_b.to_string_lossy().to_string(),
                "seriesId": sid,
                "episodeIds": [show_b_ep1],
                "importMode": "Move"
            }
        ])),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert!(ep_file_a.exists(), "item 0 must NOT be moved when item 1 fails pre-validation");

    // Duplicate valid episodeIds are deduplicated and succeed via ManualImport command.
    let (st, cmd_body) = arr_req(
        &app,
        Method::POST,
        "/sonarr/api/v3/command",
        Some(&admin_key),
        Some(json!({
            "name": "ManualImport",
            "files": [{
                "path": ep_file_a.to_string_lossy().to_string(),
                "seriesId": sid,
                "episodeIds": [show_a_ep1, show_a_ep1],
                "importMode": "Copy"
            }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "unexpected command body: {cmd_body}");
}

#[tokio::test]
async fn arr_v3_slice2c_release_strict_ids_indexer_cache_bulk_queue_and_audit() {
    use marquee_db::migration::sea_orm::{ActiveModelTrait, EntityTrait, Set};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let (dir, runtime, app, _admin, admin_key) =
        boot_admin_env("arr_v3_slice2c.sqlite", ProxyConfig::default()).await;

    let movie_lib = create_test_lib(&dir, &runtime, "Movies", "m_s2c", MediaType::Movie).await;
    let tv_lib = create_test_lib(&dir, &runtime, "Series", "s_s2c", MediaType::Series).await;

    let movie_item = runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Slice2C Movie".to_string(),
            year: Some(2025),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(100),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "777201".to_string())],
            aliases: vec![],
            genres: vec![],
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
            folder_path: "Slice2C Movie (2025)".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();

    let show = runtime
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Slice2C Show".to_string(),
            year: Some(2025),
            overview: None,
            status: Some("continuing".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(45),
            content_rating: None,
            original_language: Some("en".to_string()),
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: None,
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::Tvdb, "777202".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    runtime
        .catalog
        .sync_seasons_and_episodes(
            show.id,
            vec![UpsertSeasonInput {
                season_number: 1,
                name: Some("Season 1".to_string()),
                overview: None,
                poster_url: None,
                air_date: Some("2025-01-01".to_string()),
                episodes: vec![UpsertEpisodeInput {
                    episode_number: 1,
                    tvdb_id: None,
                    absolute_number: Some(1),
                    scene_season_number: None,
                    scene_episode_number: None,
                    scene_absolute_number: None,
                    title: Some("Ep1".to_string()),
                    overview: None,
                    air_date: Some("2025-01-01".to_string()),
                    air_timestamp: None,
                    runtime_mins: Some(45),
                }],
            }],
            None,
        )
        .await
        .unwrap();
    let show_ep1 = runtime
        .catalog
        .get_item(show.id)
        .await
        .unwrap()
        .seasons[0]
        .episodes[0]
        .id
        .as_i64();
    let show_target = runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: show.id,
            library_id: tv_lib.id,
            root_folder_id: tv_lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Slice2C Show (2025)".to_string(),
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
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();

    // 1. Strict episodeIds parsing on POST /release.
    for bad_eps in [
        json!([-1, 0]),
        json!(["bad"]),
        json!("bad"),
        json!([]),
        json!([show_ep1, -5]),
    ] {
        let (st, _) = arr_req(
            &app,
            Method::POST,
            "/sonarr/api/v3/release",
            Some(&admin_key),
            Some(json!({
                "seriesId": show_target.summary.id.as_i64(),
                "episodeIds": bad_eps,
                "guid": "g1",
                "downloadUrl": "magnet:?xt=urn:btih:1111111111111111111111111111111111111111",
                "title": "Slice2C.Show.S01E01.1080p.WEB-DL-GRP"
            })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "episodeIds={bad_eps}");
    }
    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/release",
        Some(&admin_key),
        Some(json!({
            "movieId": movie_target.summary.id.as_i64(),
            "episodeIds": [show_ep1],
            "guid": "g2",
            "downloadUrl": "magnet:?xt=urn:btih:2222222222222222222222222222222222222222",
            "title": "Slice2C.Movie.2025.1080p.WEB-DL-GRP"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 2. Explicit indexerId cache isolation (never falls back to unprefixed entry from another indexer).
    runtime
        .acquisition
        .remember_search_releases(
            movie_target.summary.id,
            true,
            &[marquee_core::EvaluatedReleaseView {
                indexer_id: marquee_domain::IndexerId::new(1),
                indexer_name: "IndexerOne".to_string(),
                guid: "shared-guid-s2c".to_string(),
                title: "Slice2C.Movie.2025.1080p.WEB-DL-IDX1".to_string(),
                download_url: "magnet:?xt=urn:btih:3333333333333333333333333333333333333333"
                    .to_string(),
                download_url_redacted: "magnet:?xt=urn:btih:3333333333333333333333333333333333333333"
                    .to_string(),
                info_url: None,
                protocol: marquee_domain::DownloadProtocol::Torrent,
                size_bytes: Some(1_000_000),
                seeders: Some(10),
                leechers: None,
                peers: None,
                grabs: None,
                info_hash: None,
                published_at: None,
                age_hours: None,
                is_freeleech: false,
                flags: vec![],
                quality: "WEBDL-1080p".to_string(),
                quality_rank: Some(1),
                matched_formats: vec![],
                custom_format_score: 0,
                preferred_size_delta_tenths: None,
                accepted: true,
                rejection_reasons: vec![],
                is_blocklisted: false,
                is_upgrade: false,
                matched_episode_ids: vec![],
                is_season_pack: false,
                revision: (0, 0),
            }],
        )
        .await;
    assert!(
        runtime
            .acquisition
            .lookup_cached_release_by_guid(
                Some(marquee_domain::IndexerId::new(999_999_999)),
                "shared-guid-s2c",
            )
            .await
            .is_none()
    );
    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/release",
        Some(&admin_key),
        Some(json!({
            "guid": "shared-guid-s2c",
            "indexerId": 999_999_999
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    for bad_idx in [json!(-1), json!("abc"), json!(1.5), json!(true)] {
        let (st, _) = arr_req(
            &app,
            Method::POST,
            "/radarr/api/v3/release",
            Some(&admin_key),
            Some(json!({
                "guid": "shared-guid-s2c",
                "indexerId": bad_idx
            })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "indexerId={bad_idx}");
    }

    // 3. POST /release and POST /release/push record audit logs without leaking raw downloadUrl.
    let qbit = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&qbit)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/app/version"))
        .respond_with(ResponseTemplate::new(200).set_body_string("v5.0.3"))
        .mount(&qbit)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&qbit)
        .await;
    runtime
        .acquisition
        .create_download_client(marquee_core::SaveDownloadClientInput {
            options: Default::default(),
            name: "Slice2CQbit".to_string(),
            client_type: marquee_domain::DownloadClientType::Qbittorrent,
            base_url: qbit.uri(),
            username: None,
            secret: Some("tok".to_string()),
            category_movies: Some("movies".to_string()),
            category_tv: Some("tv".to_string()),
            category_anime: None,
            priority: 1,
            enabled: true,
            remove_completed: false,
            remove_failed: false,
            add_paused: false,
            ignore_tls_errors: false,
            seed_relocate_path: None,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    let secret_hash = "4444444444444444444444444444444444444444";
    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/release",
        Some(&admin_key),
        Some(json!({
            "movieId": movie_target.summary.id.as_i64(),
            "guid": "grab-audit-test",
            "downloadUrl": format!("magnet:?xt=urn:btih:{secret_hash}"),
            "title": "Slice2C.Movie.2025.1080p.WEB-DL-AUDIT"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Push a release that gets delayed (using a 60m torrent delay profile on show_target).
    let prof = runtime
        .quality
        .create_profile(SaveQualityProfileInput {
            default_label: None,
            name: "Slice2C Push".to_string(),
            media_type: VirtualMediaType::Series,
            mode: ProfileMode::Advanced,
            language: "any".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "Bluray-1080p".to_string(),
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
                    name: "Bluray-1080p".to_string(),
                    allowed: true,
                    min_mb_per_min: None,
                    max_mb_per_min: None,
                    preferred_mb_per_min: None,
                    group: None,
                },
            ],
            format_scores: Default::default(),
            simple_config: None,
        })
        .await
        .unwrap();
    let _ = runtime
        .targets
        .update_target(
            show_target.summary.id,
            marquee_core::UpdateVersionTargetInput {
                quality_profile_id: Some(Some(prof.id)),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let dps = runtime.quality.list_delay_profiles().await.unwrap();
    let default_dp = dps.into_iter().find(|d| d.is_default).unwrap();
    let _ = runtime
        .quality
        .update_delay_profile(
            default_dp.id,
            SaveDelayProfileInput {
                name: default_dp.name,
                priority: default_dp.priority,
                enabled: true,
                is_default: true,
                media_type: RuleMediaScope::Any,
                enable_usenet: true,
                enable_torrent: true,
                preferred_protocol: PreferredProtocol::Usenet,
                usenet_delay_mins: 0,
                torrent_delay_mins: 60,
                fallback_protocol_delay_mins: 120,
                min_usenet_age_mins: 0,
                bypass_if_highest_quality: true,
                bypass_if_above_cf_score: Some(1000),
                tag_ids: vec![],
            },
        )
        .await
        .unwrap();

    let (st, push_body) = arr_req(
        &app,
        Method::POST,
        "/sonarr/api/v3/release/push",
        Some(&admin_key),
        Some(json!({
            "title": "Slice2C.Show.S01E01.1080p.WEB-DL-PUSH",
            "downloadUrl": "magnet:?xt=urn:btih:5555555555555555555555555555555555555555",
            "protocol": "Torrent",
            "tvdbId": 777202
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "push body: {push_body}");

    let logs = marquee_db::entities::audit_logs::Entity::find()
        .all(runtime.db.read().conn())
        .await
        .unwrap();
    let grab_log = logs
        .iter()
        .find(|l| l.event_type == "downloads.release_grabbed")
        .expect("expected downloads.release_grabbed audit entry");
    assert!(!grab_log.details_json.as_deref().unwrap_or("").contains(secret_hash));
    assert!(
        logs.iter().any(|l| l.event_type == "downloads.release_pushed"),
        "expected downloads.release_pushed audit entry"
    );

    // 4. Bulk queue 4-case validation + pre-validation + dedup + pagination beyond offset 200.
    for bad_ids in [json!([]), json!([-1])] {
        let (st, _) = arr_req(
            &app,
            Method::POST,
            "/sonarr/api/v3/queue/grab/bulk",
            Some(&admin_key),
            Some(json!({ "ids": bad_ids })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "grab/bulk ids={bad_ids}");
        let (st, _) = arr_req(
            &app,
            Method::DELETE,
            "/sonarr/api/v3/queue/bulk",
            Some(&admin_key),
            Some(json!({ "ids": bad_ids })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "delete/bulk ids={bad_ids}");
    }
    for missing_ids in [json!([999_999_999]), json!([1_000_999_999])] {
        let (st, _) = arr_req(
            &app,
            Method::POST,
            "/sonarr/api/v3/queue/grab/bulk",
            Some(&admin_key),
            Some(json!({ "ids": missing_ids })),
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND, "grab/bulk ids={missing_ids}");
        let (st, _) = arr_req(
            &app,
            Method::DELETE,
            "/sonarr/api/v3/queue/bulk",
            Some(&admin_key),
            Some(json!({ "ids": missing_ids })),
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND, "delete/bulk ids={missing_ids}");
    }

    // Insert 201 earlier TV delayed grabs + 1 later Movie delayed grab (beyond global offset 200).
    let now = chrono::Utc::now();
    let movie_pdg_id = runtime
        .db
        .write_tx(|tx| {
            let show_mid = show.id.as_i64();
            let show_tid = show_target.summary.id.as_i64();
            let movie_mid = movie_item.id.as_i64();
            let movie_tid = movie_target.summary.id.as_i64();
            Box::pin(async move {
                for idx in 0..201i64 {
                    let ts = (now + chrono::Duration::seconds(10 + idx)).fixed_offset();
                    marquee_db::entities::pending_delayed_grabs::ActiveModel {
                        media_item_id: Set(show_mid),
                        version_target_id: Set(show_tid),
                        protocol: Set("torrent".to_string()),
                        release_title: Set(format!("Slice2C.Pad.{idx}")),
                        download_url_enc: Set("enc".to_string()),
                        reason: Set("pad".to_string()),
                        published_at: Set(now.fixed_offset()),
                        grab_after_at: Set(ts),
                        state: Set("pending".to_string()),
                        retry_count: Set(0),
                        fallback_triggered: Set(false),
                        created_at: Set(now.fixed_offset()),
                        updated_at: Set(now.fixed_offset()),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                }
                let late_ts = (now + chrono::Duration::hours(5)).fixed_offset();
                let m = marquee_db::entities::pending_delayed_grabs::ActiveModel {
                    media_item_id: Set(movie_mid),
                    version_target_id: Set(movie_tid),
                    protocol: Set("torrent".to_string()),
                    release_title: Set("Slice2C.Movie.Beyond200".to_string()),
                    download_url_enc: Set("enc".to_string()),
                    reason: Set("pad".to_string()),
                    published_at: Set(now.fixed_offset()),
                    grab_after_at: Set(late_ts),
                    state: Set("pending".to_string()),
                    retry_count: Set(0),
                    fallback_triggered: Set(false),
                    created_at: Set(now.fixed_offset()),
                    updated_at: Set(now.fixed_offset()),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, marquee_core::CoreError>(m.id)
            })
        })
        .await
        .unwrap();
    let movie_qid = 1_000_000_000 + movie_pdg_id;

    // Movie hold past offset 200 MUST appear on /radarr/api/v3/queue.
    let (st, q_body) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/queue?page=1&pageSize=20",
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let q_records = q_body["records"].as_array().unwrap();
    assert!(
        q_records.iter().any(|r| r["id"].as_i64() == Some(movie_qid)),
        "expected delayed movie grab {movie_qid} past offset 200 in /radarr/api/v3/queue"
    );

    // Out-of-scope bulk delete on /sonarr rejects movie_qid with 404.
    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        "/sonarr/api/v3/queue/bulk",
        Some(&admin_key),
        Some(json!({ "ids": [movie_qid] })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Mixed valid + missing pre-validation leaves valid delayed grab still Pending.
    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        "/radarr/api/v3/queue/bulk",
        Some(&admin_key),
        Some(json!({ "ids": [movie_qid, 1_000_999_999] })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(
        runtime
            .acquisition
            .get_pending_delayed_grab(marquee_domain::PendingDelayedGrabId::new(movie_pdg_id))
            .await
            .unwrap()
            .unwrap()
            .state,
        marquee_domain::DelayedGrabState::Pending
    );

    // Duplicate valid IDs deduplicate and cancel cleanly.
    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        "/radarr/api/v3/queue/bulk",
        Some(&admin_key),
        Some(json!({ "ids": [movie_qid, movie_qid] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        runtime
            .acquisition
            .get_pending_delayed_grab(marquee_domain::PendingDelayedGrabId::new(movie_pdg_id))
            .await
            .unwrap()
            .unwrap()
            .state,
        marquee_domain::DelayedGrabState::Cancelled
    );
}

#[tokio::test]
async fn arr_v3_slice3c_rbac_embed_bulk_blocklist_sort_and_radarr_events() {
    use chrono::{Duration, Utc};
    use marquee_db::entities::activity_history;
    use marquee_db::migration::sea_orm::{ActiveModelTrait, Set};
    use marquee_domain::DownloadProtocol;

    let (dir, runtime, app, admin, admin_key) =
        boot_admin_env("arr_v3_slice3c.sqlite", ProxyConfig::default()).await;
    let (_, queue_only_key) = runtime
        .auth
        .create_api_key(
            admin.user_id,
            "Slice3CQueueOnly",
            Some(vec!["queue.view".into()]),
        )
        .await
        .unwrap();

    let movies_lib = create_test_lib(&dir, &runtime, "Movies3C", "movies_3c", MediaType::Movie).await;
    let tv_lib = create_test_lib(&dir, &runtime, "TV3C", "tv_3c", MediaType::Series).await;
    let movie_item = runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Slice3C Movie".into(),
            year: Some(2025),
            overview: None,
            status: Some("released".into()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(110),
            content_rating: None,
            original_language: Some("en".into()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "330001".into())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    let movie_target = runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie_item.id,
            library_id: movies_lib.id,
            root_folder_id: movies_lib.root_folders[0].id,
            label: "Default".into(),
            folder_path: "Slice3C Movie (2025)".into(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();
    let show_item = runtime
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Slice3C Show".into(),
            year: Some(2025),
            overview: None,
            status: Some("continuing".into()),
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: None,
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(45),
            content_rating: None,
            original_language: Some("en".into()),
            external_ids: vec![(ExternalIdProvider::TmdbTv, "330002".into())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    let _show_target = runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: show_item.id,
            library_id: tv_lib.id,
            root_folder_id: tv_lib.root_folders[0].id,
            label: "Default".into(),
            folder_path: "Slice3C Show (2025)".into(),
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
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();

    let bl_alpha = runtime
        .acquisition
        .add_blocklist_entry(marquee_core::AddBlocklistInput {
            media_item_id: Some(movie_item.id),
            episode_ids: vec![],
            indexer_name: Some("IdxB".into()),
            protocol: DownloadProtocol::Torrent,
            release_title: "Alpha.Movie.2025.1080p".into(),
            download_id: None,
            reason: "bad alpha".into(),
        })
        .await
        .unwrap();
    let bl_zeta = runtime
        .acquisition
        .add_blocklist_entry(marquee_core::AddBlocklistInput {
            media_item_id: Some(movie_item.id),
            episode_ids: vec![],
            indexer_name: Some("IdxA".into()),
            protocol: DownloadProtocol::Torrent,
            release_title: "Zeta.Movie.2025.1080p".into(),
            download_id: None,
            reason: "bad zeta".into(),
        })
        .await
        .unwrap();
    let bl_show = runtime
        .acquisition
        .add_blocklist_entry(marquee_core::AddBlocklistInput {
            media_item_id: Some(show_item.id),
            episode_ids: vec![],
            indexer_name: Some("IdxC".into()),
            protocol: DownloadProtocol::Torrent,
            release_title: "Show.S01E01.1080p".into(),
            download_id: None,
            reason: "bad show".into(),
        })
        .await
        .unwrap();

    let t0 = Utc::now().fixed_offset() - Duration::hours(3);
    let t1 = t0 + Duration::hours(1);
    let t2 = t0 + Duration::hours(2);
    runtime
        .db
        .write_tx(|tx| {
            let mid = movie_item.id.as_i64();
            let tid = movie_target.summary.id.as_i64();
            Box::pin(async move {
                activity_history::ActiveModel {
                    event_type: Set("deleted".into()),
                    media_item_id: Set(Some(mid)),
                    version_target_id: Set(Some(tid)),
                    source_title: Set("Hist.Deleted.2025".into()),
                    details_json: Set("{}".into()),
                    created_at: Set(t0),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                activity_history::ActiveModel {
                    event_type: Set("imported".into()),
                    media_item_id: Set(Some(mid)),
                    version_target_id: Set(Some(tid)),
                    source_title: Set("Hist.Imported.2025".into()),
                    details_json: Set("{}".into()),
                    created_at: Set(t1),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                activity_history::ActiveModel {
                    event_type: Set("relocated".into()),
                    media_item_id: Set(Some(mid)),
                    version_target_id: Set(Some(tid)),
                    source_title: Set("Hist.Relocated.2025".into()),
                    details_json: Set("{}".into()),
                    created_at: Set(t2),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, marquee_core::CoreError>(())
            })
        })
        .await
        .unwrap();

    // 1. queue.view-only caller does NOT receive embedded movie/host path payloads;
    //    admin (queue.view + library.view) DOES.
    let (st, bl_qo) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/blocklist",
        Some(&queue_only_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(bl_qo["records"][0].get("movie").is_none());
    let (st, bl_admin) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/blocklist",
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(bl_admin["records"][0].get("movie").is_some());

    let (st, hist_qo) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/history?includeMovie=true",
        Some(&queue_only_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(hist_qo["pageSize"], 20);
    assert!(hist_qo["records"][0].get("movie").is_none());

    // 2. Invalid protocols filter returns empty page (never drops filter).
    let (st, bl_invalid) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/blocklist?protocols=bogus",
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(bl_invalid["totalRecords"], 0);

    // 3. Cross-page SQL sorting on /blocklist and /history.
    let (st, bl_p1) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/blocklist?sortKey=sourceTitle&sortDirection=ascending&page=1&pageSize=1",
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(bl_p1["records"][0]["sourceTitle"], "Alpha.Movie.2025.1080p");
    let (st, bl_p2) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/blocklist?sortKey=sourceTitle&sortDirection=ascending&page=2&pageSize=1",
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(bl_p2["records"][0]["sourceTitle"], "Zeta.Movie.2025.1080p");

    let (st, h_asc_p1) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/history?sortKey=date&sortDirection=ascending&page=1&pageSize=1",
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(h_asc_p1["records"][0]["sourceTitle"], "Hist.Deleted.2025");

    // 4. Radarr numeric eventType mapping (6=Deleted, 7=Imported, 8=Relocated) + /history/since validation.
    for (evt, expected) in [
        ("6", "Hist.Deleted.2025"),
        ("7", "Hist.Imported.2025"),
        ("8", "Hist.Relocated.2025"),
    ] {
        let (st, resp) = arr_req(
            &app,
            Method::GET,
            &format!("/radarr/api/v3/history?eventType={evt}"),
            Some(&admin_key),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(resp["totalRecords"], 1, "eventType={evt}: {resp}");
        assert_eq!(resp["records"][0]["sourceTitle"], expected);
    }
    let (st, _) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/history/since?date=2026-05-01garbage",
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let naive_dt = (t1 + Duration::minutes(1)).naive_utc().format("%Y-%m-%dT%H:%M:%S");
    let (st, since_ok) = arr_req(
        &app,
        Method::GET,
        &format!("/radarr/api/v3/history/since?date={naive_dt}"),
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(since_ok.as_array().unwrap().len(), 1);
    assert_eq!(since_ok[0]["sourceTitle"], "Hist.Relocated.2025");

    // 5. Strict 4-case DELETE /radarr/api/v3/blocklist/bulk contract.
    for bad in [
        json!({ "ids": [] }),
        json!({ "ids": [-1] }),
        json!({ "ids": [bl_alpha.id.as_i64(), -1] }),
    ] {
        let (st, _) = arr_req(
            &app,
            Method::DELETE,
            "/radarr/api/v3/blocklist/bulk",
            Some(&admin_key),
            Some(bad),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }
    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        "/radarr/api/v3/blocklist/bulk",
        Some(&admin_key),
        Some(json!({ "ids": [999_999_999] })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    // Foreign series ID mixed with valid movie ID -> atomic 404 (movie entry survives!).
    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        "/radarr/api/v3/blocklist/bulk",
        Some(&admin_key),
        Some(json!({ "ids": [bl_alpha.id.as_i64(), bl_show.id.as_i64()] })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert!(
        runtime
            .acquisition
            .get_blocklist_entry(bl_alpha.id)
            .await
            .unwrap()
            .is_some(),
        "valid entry must NOT be deleted on atomic 404"
    );
    // Duplicate valid IDs deduplicate and delete cleanly.
    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        "/radarr/api/v3/blocklist/bulk",
        Some(&admin_key),
        Some(json!({ "ids": [bl_alpha.id.as_i64(), bl_alpha.id.as_i64(), bl_zeta.id.as_i64()] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        runtime
            .acquisition
            .get_blocklist_entry(bl_alpha.id)
            .await
            .unwrap()
            .is_none()
    );
}
