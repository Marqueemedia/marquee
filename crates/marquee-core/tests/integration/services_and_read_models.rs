use std::collections::BTreeMap;

use chrono::{Duration, Utc};
use serde_json::json;
use tempfile::TempDir;
use wiremock::matchers::{header_exists, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use marquee_core::{
    AppRuntime, AuditLogFilter, AutomationSettings, BrowseSortField, CreateLibraryInput,
    CreateUserInput, CreateVersionTargetInput, GeneralSettings, ImportFileRequest, ImportMode,
    LibraryBrowseQuery, MediaCatalogFilter, OUTBOX_TOPIC_MEDIA_SERVER_REFRESH,
    OUTBOX_TOPIC_NOTIFICATION_DISPATCH, OutboxDispatcher, OutboxEventInput, PageRequest,
    PermissionOverrideInput, SaveMediaServerInput,
    SaveNotificationChannelInput, SaveQualityProfileInput, SaveRoleInput, SaveVirtualLibraryInput,
    SetupRequest, SortDirection, UpdateAuthSettingsInput, UpdateMetadataSettingsInput,
    UpdateUserInput, UpsertEpisodeInput, UpsertMovieInput, UpsertSeasonInput, UpsertSeriesInput,
    VirtualLibraryRules, WantedFilter,
};
use marquee_domain::quality::QualityTierConfig;
use marquee_domain::{
    EpisodeOrdering, ExternalIdProvider, MediaServerType, MediaType, MinimumAvailability,
    MonitorPreset, NotificationChannelType, PermissionEffect, ProfileMode, ScanProfileMode,
    SeriesType, SourceKind, VirtualMediaType,
};
use marquee_integrations::{ChannelPublicConfig, ChannelSecretConfig, PathMapping};

async fn boot_runtime() -> (AppRuntime, TempDir) {
    crate::common::boot_runtime_with_data_dir("phase4a.db").await
}

#[tokio::test]
async fn media_server_and_notification_crud_and_outbox_delivery() {
    let (runtime, _dir) = boot_runtime().await;
    let mock = MockServer::start().await;

    // Mock Jellyfin system info + libraries + refresh endpoint
    Mock::given(method("GET"))
        .and(path("/System/Info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ServerName": "Test Jellyfin",
            "Version": "10.10.0"
        })))
        .mount(&mock)
        .await;

    Mock::given(method("GET"))
        .and(path("/Library/VirtualFolders"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "ItemId": "lib-1",
                "Name": "Movies",
                "CollectionType": "movies",
                "Locations": ["/media/movies"]
            }
        ])))
        .mount(&mock)
        .await;

    Mock::given(method("POST"))
        .and(path("/Library/Media/Updated"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&mock)
        .await;

    // Mock generic webhook notification endpoint with HMAC signature header
    Mock::given(method("POST"))
        .and(path("/hook"))
        .and(header_exists("X-Marquee-Signature-256"))
        .respond_with(ResponseTemplate::new(200))
        .expect(2) // 1 test + 1 outbox grab dispatch
        .mount(&mock)
        .await;

    // 1. Media server CRUD + test
    let srv = runtime
        .media_servers
        .create(
            SaveMediaServerInput {
                name: "Primary Jellyfin".to_string(),
                server_type: MediaServerType::Jellyfin,
                base_url: mock.uri(),
                api_token: Some("jf-super-secret-token".to_string()),
                plex_discovery_token: None,
                plex_machine_id: None,
                allow_insecure_tls: false,
                enabled: true,
                notify_on_import: true,
                notify_on_upgrade: true,
                notify_on_rename: true,
                notify_on_delete: true,
                path_mappings: vec![PathMapping {
                    local_prefix: "/data/movies".to_string(),
                    remote_prefix: "/media/movies".to_string(),
                }],
            },
            None,
        )
        .await
        .expect("create media server");
    assert!(srv.has_api_token);

    let test_res = runtime
        .media_servers
        .test_connection(srv.id)
        .await
        .expect("test media server");
    assert_eq!(test_res.server_name, "Test Jellyfin");

    let refreshed_view = runtime.media_servers.get(srv.id).await.expect("get server");
    assert_eq!(refreshed_view.last_status.as_deref(), Some("ok"));
    assert_eq!(refreshed_view.server_name.as_deref(), Some("Test Jellyfin"));

    // 2. Notification channel CRUD + secret preservation on partial update + test
    let chan = runtime
        .notifications
        .create(SaveNotificationChannelInput {
            name: "Ops Webhook".to_string(),
            channel_type: NotificationChannelType::Webhook,
            enabled: true,
            allow_insecure_tls: false,
            on_grab: true,
            on_import: true,
            on_upgrade: true,
            on_rename: false,
            on_delete: false,
            on_download_failed: true,
            on_health_issue: true,
            config: ChannelPublicConfig {
                url: Some(format!("{}/hook", mock.uri())),
                ..Default::default()
            },
            secrets: Some(ChannelSecretConfig {
                signing_secret: Some("hmac-secret-123".to_string()),
                ..Default::default()
            }),
        })
        .await
        .expect("create notification channel");
    assert!(chan.has_signing_secret);

    // Partial update with secrets: None must preserve signing_secret
    let updated_chan = runtime
        .notifications
        .update(
            chan.id,
            SaveNotificationChannelInput {
                name: "Ops Webhook v2".to_string(),
                channel_type: NotificationChannelType::Webhook,
                enabled: true,
                allow_insecure_tls: false,
                on_grab: true,
                on_import: true,
                on_upgrade: true,
                on_rename: false,
                on_delete: false,
                on_download_failed: true,
                on_health_issue: true,
                config: ChannelPublicConfig {
                    url: Some(format!("{}/hook", mock.uri())),
                    ..Default::default()
                },
                secrets: None,
            },
        )
        .await
        .expect("update notification channel");
    assert!(updated_chan.has_signing_secret);

    runtime
        .notifications
        .test_channel(chan.id)
        .await
        .expect("test webhook channel");

    // 3. Enqueue both outbox topics and process via default_outbox_handler()
    runtime
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                OutboxDispatcher::enqueue_in_tx(
                    tx,
                    OutboxEventInput {
                        topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                        dedup_key: Some("lib:1:/data/movies/Dune".to_string()),
                        payload: json!({
                            "path": "/data/movies/Dune",
                            "event": "import",
                        }),
                    },
                )
                .await?;
                OutboxDispatcher::enqueue_in_tx(
                    tx,
                    OutboxEventInput {
                        topic: OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string(),
                        dedup_key: None,
                        payload: json!({
                            "event": "on_grab",
                            "title": "Dune (2021)",
                            "release_title": "Dune.2021.2160p.REMUX-FraMeSToR",
                            "quality": "Remux-2160p",
                        }),
                    },
                )
                .await?;
                Ok::<(), marquee_core::CoreError>(())
            })
        })
        .await
        .expect("enqueue outbox");

    let handler = runtime.default_outbox_handler();
    let summary = runtime
        .outbox
        .process_batch(&*handler)
        .await
        .expect("process outbox");
    assert_eq!(summary.sent, 2);
    assert_eq!(summary.retried, 0);
}

#[tokio::test]
async fn settings_and_system_backups_and_logs() {
    let (runtime, dir) = boot_runtime().await;

    // 1. General + Automation + Metadata settings (encrypted secrets)
    let general = runtime
        .settings
        .update_general(GeneralSettings {
            instance_name: "Marquee Lab".to_string(),
            public_url: "https://marquee.example.com".to_string(),
            timezone: "America/Toronto".to_string(),
            language: "en".to_string(),
            log_level: "debug".to_string(),
            analytics_enabled: false,
            ..Default::default()
        })
        .await
        .expect("update general");
    assert_eq!(general.instance_name, "Marquee Lab");

    let auto = runtime
        .settings
        .update_automation(AutomationSettings {
            rss_sync_interval_minutes: 20,
            ..Default::default()
        })
        .await
        .expect("update automation");
    assert_eq!(auto.rss_sync_interval_minutes, 20);

    let meta = runtime
        .settings
        .update_metadata(UpdateMetadataSettingsInput {
            settings: Default::default(),
            tmdb_api_key: Some("tmdb-secret-key".to_string()),
            tvdb_api_key: Some("tvdb-secret-key".to_string()),
            tvdb_pin: None,
            mdblist_api_key: None,
        })
        .await
        .expect("update metadata");
    assert!(meta.has_tmdb_api_key);
    assert!(meta.has_tvdb_api_key);
    assert!(!meta.has_tvdb_pin);

    // 2. System status, health, diagnostics, fs browse
    let status = runtime.system.status().await;
    assert_eq!(status.database_backend, "sqlite");

    let health = runtime.system.health().await.expect("health");
    assert!(!health.is_empty());

    let diag = runtime.system.diagnostics().await.expect("diagnostics");
    assert_eq!(diag.database_backend, "sqlite");

    let browse = runtime
        .system
        .browse_fs(Some(dir.path().to_str().unwrap()), true)
        .await
        .expect("browse_fs");
    assert!(!browse.entries.is_empty());

    // 3. Backups create/list/restore/delete (including requests.settings and encrypted quality github token)
    runtime
        .config_store
        .set_json(
            marquee_core::CONFIG_KEY_REQUESTS_SETTINGS,
            &marquee_core::RequestSettings::default(),
            1,
        )
        .await
        .expect("save requests.settings");
    runtime
        .config_store
        .set_secret(
            "settings.quality.github_token",
            &secrecy::SecretString::from("ghp_test_backup_token_12345".to_string()),
            1,
        )
        .await
        .expect("save quality github token");

    let backup = runtime
        .system
        .create_backup(Some("pre-upgrade"))
        .await
        .expect("create backup");
    assert!(backup.filename.contains("pre-upgrade"));
    assert!(backup.size_bytes > 0);

    let backups = runtime.system.list_backups().await.expect("list backups");
    assert_eq!(backups.len(), 1);

    // Overwrite general setting then restore from backup
    runtime
        .settings
        .update_general(GeneralSettings {
            instance_name: "Changed".to_string(),
            ..Default::default()
        })
        .await
        .expect("overwrite general");

    let restored = runtime
        .system
        .restore_backup(&backup.filename)
        .await
        .expect("restore backup");
    assert!(restored.settings_restored >= 3);

    runtime
        .system
        .delete_backup(&backup.filename)
        .await
        .expect("delete backup");
    assert!(runtime.system.list_backups().await.unwrap().is_empty());

    // 4. Logs tail with URL secret redaction
    let log_dir = runtime.system.log_dir().to_path_buf();
    std::fs::create_dir_all(&log_dir).unwrap();
    std::fs::write(
        log_dir.join("marquee.log"),
        "INFO starting up\nERROR failed fetching https://indexer.example/api?apikey=supersecret123\n",
    )
    .unwrap();
    let tail = runtime
        .system
        .tail_logs(None, 50, Some("ERROR"))
        .await
        .expect("tail logs");
    assert_eq!(tail.lines.len(), 1);
    assert!(!tail.lines[0].contains("supersecret123"));
}

#[tokio::test]
async fn read_models_dashboard_browse_virtual_libraries_wanted_and_calendar() {
    let (runtime, dir) = boot_runtime().await;

    let root_dir = dir.path().join("movies");
    let tv_root_dir = dir.path().join("tv");
    std::fs::create_dir_all(&root_dir).unwrap();
    std::fs::create_dir_all(&tv_root_dir).unwrap();

    let profile = runtime
        .quality
        .create_profile(SaveQualityProfileInput {
            name: "Test HD-1080p".to_string(),
            media_type: VirtualMediaType::Any,
            mode: ProfileMode::Advanced,
            upgrade_allowed: true,
            cutoff_quality: "Bluray-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: vec![
                QualityTierConfig {
                    name: "Bluray-1080p".to_string(),
                    allowed: true,
                    min_mb_per_min: None,
                    max_mb_per_min: None,
                    group: None,
                },
                QualityTierConfig {
                    name: "WEBDL-1080p".to_string(),
                    allowed: true,
                    min_mb_per_min: None,
                    max_mb_per_min: None,
                    group: None,
                },
                QualityTierConfig {
                    name: "HDTV-720p".to_string(),
                    allowed: true,
                    min_mb_per_min: None,
                    max_mb_per_min: None,
                    group: None,
                },
            ],
            format_scores: BTreeMap::new(),
            simple_config: None,
        })
        .await
        .expect("create quality profile");

    let lib = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "Main Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: Some(profile.id),
            scan_quality_profile_mode: ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            root_folders: vec![root_dir.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .expect("create library");
    let rf_id = lib.root_folders[0].id;

    // Movie A: missing monitored
    let movie_a = runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Arrival".to_string(),
            year: Some(2016),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(116),
            content_rating: Some("PG-13".to_string()),
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: Some(
                (Utc::now().date_naive() + Duration::days(2))
                    .format("%Y-%m-%d")
                    .to_string(),
            ),
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "329865".to_string())],
            aliases: vec![],
            genres: vec!["Sci-Fi".to_string()],
            synced_now: true,
        })
        .await
        .expect("upsert movie A");

    let target_a = runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie_a.id,
            library_id: lib.id,
            root_folder_id: rf_id,
            label: "Default".to_string(),
            folder_path: "Arrival (2016)".to_string(),
            quality_profile_id: Some(profile.id),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
        })
        .await
        .expect("create target A");

    // Movie B: has 720p file (cutoff unmet vs Bluray-1080p)
    let movie_b = runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Blade Runner 2049".to_string(),
            year: Some(2017),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(164),
            content_rating: Some("R".to_string()),
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "335984".to_string())],
            aliases: vec![],
            genres: vec!["Sci-Fi".to_string()],
            synced_now: true,
        })
        .await
        .expect("upsert movie B");

    let target_b = runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie_b.id,
            library_id: lib.id,
            root_folder_id: rf_id,
            label: "Default".to_string(),
            folder_path: "Blade Runner 2049 (2017)".to_string(),
            quality_profile_id: Some(profile.id),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
        })
        .await
        .expect("create target B");

    let src_file = dir.path().join("Blade.Runner.2049.2017.720p.HDTV.x264.mkv");
    std::fs::write(&src_file, vec![0u8; 4096]).unwrap();
    runtime
        .importer
        .import_file(ImportFileRequest {
            source_path: src_file,
            version_target_id: target_b.summary.id,
            episode_ids: vec![],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: Some("Blade.Runner.2049.2017.720p.HDTV.x264".to_string()),
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .expect("import movie B");

    // Series C: 1 past aired missing episode + 1 upcoming episode in 3 days
    let series_lib = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "TV".to_string(),
            media_type: MediaType::Series,
            default_quality_profile_id: Some(profile.id),
            scan_quality_profile_mode: ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            root_folders: vec![tv_root_dir.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .expect("create series lib");

    let series_c = runtime
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Severance".to_string(),
            year: Some(2022),
            overview: None,
            status: Some("continuing".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(50),
            content_rating: Some("TV-MA".to_string()),
            original_language: Some("en".to_string()),
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: Some("Apple TV+".to_string()),
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::TmdbTv, "95396".to_string())],
            aliases: vec![],
            genres: vec!["Thriller".to_string()],
            synced_now: true,
        })
        .await
        .expect("upsert series C");

    let yesterday = (Utc::now().date_naive() - Duration::days(1))
        .format("%Y-%m-%d")
        .to_string();
    let in_three_days = (Utc::now().date_naive() + Duration::days(3))
        .format("%Y-%m-%d")
        .to_string();
    runtime
        .catalog
        .sync_seasons_and_episodes(
            series_c.id,
            vec![UpsertSeasonInput {
                season_number: 1,
                name: Some("Season 1".to_string()),
                overview: None,
                poster_url: None,
                air_date: Some(yesterday.clone()),
                episodes: vec![
                    UpsertEpisodeInput {
                        episode_number: 1,
                        absolute_number: Some(1),
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Good News About Hell".to_string()),
                        overview: None,
                        air_date: Some(yesterday),
                        air_timestamp: None,
                        runtime_mins: Some(55),
                    },
                    UpsertEpisodeInput {
                        episode_number: 2,
                        absolute_number: Some(2),
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Half Loop".to_string()),
                        overview: None,
                        air_date: Some(in_three_days),
                        air_timestamp: None,
                        runtime_mins: Some(50),
                    },
                ],
            }],
            Some(&runtime.quality),
        )
        .await
        .expect("sync episodes");

    let _target_c = runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: series_c.id,
            library_id: series_lib.id,
            root_folder_id: series_lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Severance".to_string(),
            quality_profile_id: Some(profile.id),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: true,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
        })
        .await
        .expect("create target C");

    // 1. Dashboard summary
    let dash = runtime.read_models.dashboard().await.expect("dashboard");
    assert_eq!(dash.total_movies, 2);
    assert_eq!(dash.total_series, 1);
    assert_eq!(dash.missing_monitored_movies, 1);
    assert_eq!(dash.missing_monitored_episodes, 1); // Only aired S01E01; S01E02 (+3d) is unaired
    assert_eq!(dash.cutoff_unmet_targets, 1);
    assert!(dash.upcoming.len() >= 2); // Arrival digital release + Severance S01E02

    // 2. Browse with facets + scrubber
    let browse = runtime
        .read_models
        .browse(LibraryBrowseQuery {
            sort_by: BrowseSortField::SortTitle,
            sort_dir: SortDirection::Asc,
            include_facets: true,
            include_scrubber: true,
            ..Default::default()
        })
        .await
        .expect("browse");
    assert_eq!(browse.total, 3);
    assert_eq!(browse.items[0].version_target_id, target_a.summary.id);
    assert!(browse.facets.is_some());
    assert_eq!(browse.scrubber.as_ref().unwrap().len(), 3); // A, B, S
    assert!(browse.total_size_bytes > 0);
    assert_eq!(browse.missing_count, 2); // Arrival (missing movie) + Severance (missing aired S01E01)

    // 2b. Server aggregates stay full-query even when paginated (page_size = 1)
    let paged_browse = runtime
        .read_models
        .browse(LibraryBrowseQuery {
            sort_by: BrowseSortField::Added,
            sort_dir: SortDirection::Desc,
            page: Some(1),
            page_size: Some(1),
            ..Default::default()
        })
        .await
        .expect("paged browse");
    assert_eq!(paged_browse.items.len(), 1);
    assert_eq!(paged_browse.total, 3);
    assert_eq!(paged_browse.total_size_bytes, browse.total_size_bytes);
    assert_eq!(paged_browse.missing_count, 2);

    // 2c. starts_with must be honored on non-SortTitle sorts (SQL fast-path guard)
    let starts_s = runtime
        .read_models
        .browse(LibraryBrowseQuery {
            sort_by: BrowseSortField::Added,
            sort_dir: SortDirection::Desc,
            starts_with: Some("S".to_string()),
            ..Default::default()
        })
        .await
        .expect("browse starts_with S");
    assert_eq!(starts_s.total, 1);
    assert_eq!(starts_s.items[0].title, "Severance");

    // 2d. wanted_missing & wanted_cutoff filters
    let browse_missing = runtime
        .read_models
        .browse(LibraryBrowseQuery {
            wanted_missing: Some(true),
            ..Default::default()
        })
        .await
        .expect("browse wanted_missing");
    assert_eq!(browse_missing.total, 2);

    let browse_cutoff = runtime
        .read_models
        .browse(LibraryBrowseQuery {
            wanted_cutoff: Some(true),
            ..Default::default()
        })
        .await
        .expect("browse wanted_cutoff");
    assert_eq!(browse_cutoff.total, 1);

    // 2e. Disjunctive facets keep sibling media_types visible when filtering by one media_type
    let movie_filtered = runtime
        .read_models
        .browse(LibraryBrowseQuery {
            media_type: Some(MediaType::Movie),
            include_facets: true,
            ..Default::default()
        })
        .await
        .expect("browse movie disjunctive facets");
    assert_eq!(movie_filtered.total, 2);
    let mt_facets = &movie_filtered.facets.as_ref().unwrap().media_types;
    assert!(mt_facets.iter().any(|b| b.value == "movie" && b.count == 2));
    assert!(mt_facets.iter().any(|b| b.value == "series" && b.count == 1));

    // 2b. Content ratings on browse cards, disjunctive facets, query filter, and catalog filter
    assert_eq!(browse.items[0].content_rating.as_deref(), Some("PG-13"));
    assert_eq!(browse.items[1].content_rating.as_deref(), Some("R"));
    assert_eq!(browse.items[2].content_rating.as_deref(), Some("TV-MA"));
    let cr_facets = &browse.facets.as_ref().unwrap().content_ratings;
    assert!(cr_facets.iter().any(|b| b.value == "PG-13" && b.count == 1));
    assert!(cr_facets.iter().any(|b| b.value == "R" && b.count == 1));
    assert!(cr_facets.iter().any(|b| b.value == "TV-MA" && b.count == 1));

    let pg13_browse = runtime
        .read_models
        .browse(LibraryBrowseQuery {
            content_rating: Some("pg-13".to_string()),
            include_facets: true,
            ..Default::default()
        })
        .await
        .expect("browse filtered by content_rating");
    assert_eq!(pg13_browse.total, 1);
    assert_eq!(pg13_browse.items[0].title, "Arrival");
    // Disjunctive facets still show all ratings in scope.
    assert_eq!(
        pg13_browse
            .facets
            .as_ref()
            .unwrap()
            .content_ratings
            .len(),
        3
    );

    let r_catalog = runtime
        .catalog
        .list_items(
            MediaCatalogFilter {
                content_rating: Some("r".to_string()),
                ..Default::default()
            },
            PageRequest::default(),
        )
        .await
        .expect("catalog list filtered by content_rating");
    assert_eq!(r_catalog.total, 1);
    assert_eq!(r_catalog.items[0].title, "Blade Runner 2049");

    // 3. Virtual library CRUD & evaluation
    let vl = runtime
        .read_models
        .create_virtual_library(SaveVirtualLibraryInput {
            name: "Missing Movies".to_string(),
            media_type: VirtualMediaType::Movie,
            rules: VirtualLibraryRules {
                has_file: Some(false),
                ..Default::default()
            },
            enabled: true,
        })
        .await
        .expect("create virtual library");

    let vl_browse = runtime
        .read_models
        .browse(LibraryBrowseQuery {
            virtual_library_id: Some(vl.id),
            ..Default::default()
        })
        .await
        .expect("browse virtual library");
    assert_eq!(vl_browse.total, 1);
    assert_eq!(vl_browse.items[0].title, "Arrival");

    let vl_rated = runtime
        .read_models
        .create_virtual_library(SaveVirtualLibraryInput {
            name: "PG-13 & TV-MA".to_string(),
            media_type: VirtualMediaType::Any,
            rules: VirtualLibraryRules {
                content_ratings: vec!["PG-13".to_string(), "TV-MA".to_string()],
                ..Default::default()
            },
            enabled: true,
        })
        .await
        .expect("create content-rated virtual library");
    let vl_rated_browse = runtime
        .read_models
        .browse(LibraryBrowseQuery {
            virtual_library_id: Some(vl_rated.id),
            sort_by: BrowseSortField::SortTitle,
            sort_dir: SortDirection::Asc,
            ..Default::default()
        })
        .await
        .expect("browse content-rated virtual library");
    assert_eq!(vl_rated_browse.total, 2);
    assert_eq!(vl_rated_browse.items[0].title, "Arrival");
    assert_eq!(vl_rated_browse.items[1].title, "Severance");

    // 3b. Lightweight unmatched count matches full list_unmatched (global & per-library)
    let unmatched_full = runtime.catalog.list_unmatched(None).await.expect("list unmatched");
    let unmatched_cnt = runtime.catalog.count_unmatched(None).await.expect("count unmatched");
    assert_eq!(unmatched_cnt.unmatched_items_count, unmatched_full.unmatched_items.len());
    assert_eq!(unmatched_cnt.unmatched_files_count, unmatched_full.unmatched_files.len());
    assert_eq!(unmatched_cnt.total_count, unmatched_full.total_count);

    let series_unmatched_full = runtime
        .catalog
        .list_unmatched(Some(series_lib.id))
        .await
        .expect("list series unmatched");
    let series_unmatched_cnt = runtime
        .catalog
        .count_unmatched(Some(series_lib.id))
        .await
        .expect("count series unmatched");
    assert_eq!(
        series_unmatched_cnt.total_count,
        series_unmatched_full.total_count
    );

    // 4. Wanted missing & cutoff
    let missing = runtime
        .read_models
        .wanted_missing(WantedFilter::default())
        .await
        .expect("wanted missing");
    // Only Severance S01E01 (aired yesterday); Arrival (digital release +2d) and S01E02 (+3d) are unreleased.
    assert_eq!(missing.total, 1);
    let missing_all = runtime
        .read_models
        .wanted_missing(WantedFilter {
            include_unreleased: true,
            ..Default::default()
        })
        .await
        .expect("wanted missing including unreleased");
    assert_eq!(missing_all.total, 3);

    let cutoff = runtime
        .read_models
        .wanted_cutoff(WantedFilter::default())
        .await
        .expect("wanted cutoff");
    assert_eq!(cutoff.total, 1);
    assert_eq!(cutoff.items[0].title, "Blade Runner 2049");

    // 5. Calendar & .ics feed
    let start = Utc::now().date_naive() - Duration::days(2);
    let end = Utc::now().date_naive() + Duration::days(5);
    let ics = runtime
        .read_models
        .calendar_ics(start, end, false)
        .await
        .expect("calendar ics");
    assert!(ics.contains("BEGIN:VCALENDAR"));
    assert!(ics.contains("Severance S01E02"));
    assert!(ics.contains("Arrival"));
    assert!(ics.contains("END:VCALENDAR"));
}

#[tokio::test]
async fn iam_last_admin_guard_roles_and_external_auth_flows() {
    let (runtime, _dir) = boot_runtime().await;
    let mock = MockServer::start().await;

    // 1. Setup initial Admin
    let (admin, _admin_token) = runtime
        .auth
        .initial_setup(
            SetupRequest {
                username: "admin".to_string(),
                email: Some("admin@example.com".to_string()),
                password: "StrongPassword123!".to_string(),
            },
            None,
            None,
        )
        .await
        .expect("initial setup");

    // Last-admin lockout protection
    assert!(
        runtime
            .iam
            .delete_user(
                admin.user_id,
                Some(admin.user_id),
                marquee_core::AuditContext::default(),
            )
            .await
            .is_err()
    );
    assert!(
        runtime
            .iam
            .update_user(
                admin.user_id,
                UpdateUserInput {
                    username: None,
                    email: None,
                    password: None,
                    role_ids: None,
                    disabled: Some(true),
                },
                Some(admin.user_id),
                marquee_core::AuditContext::default(),
            )
            .await
            .is_err()
    );

    // 2. Built-in role protection (cannot delete or rename Viewer/User/Moderator, but can edit permissions)
    let roles = runtime.iam.list_roles().await.expect("list roles");
    let viewer = roles
        .iter()
        .find(|r| r.name == "Viewer")
        .expect("Viewer built-in role");
    assert!(
        runtime
            .iam
            .delete_role(
                viewer.id,
                Some(admin.user_id),
                marquee_core::AuditContext::default(),
            )
            .await
            .is_err(),
        "built-in Viewer role must not be deletable"
    );
    assert!(
        runtime
            .iam
            .update_role(
                viewer.id,
                SaveRoleInput {
                    name: "RenamedViewer".to_string(),
                    description: viewer.description.clone(),
                    permissions: viewer.permissions.clone(),
                },
                Some(admin.user_id),
                marquee_core::AuditContext::default(),
            )
            .await
            .is_err(),
        "built-in Viewer role must not be renameable"
    );
    let viewer_updated = runtime
        .iam
        .update_role(
            viewer.id,
            SaveRoleInput {
                name: "Viewer".to_string(),
                description: Some("Customized read-only access".to_string()),
                permissions: vec!["library.view".to_string()],
            },
            Some(admin.user_id),
            marquee_core::AuditContext::new(
                Some("10.0.0.5".to_string()),
                Some("MarqueeTest/1.0".to_string()),
            ),
        )
        .await
        .expect("updating permissions on built-in non-system role must succeed");
    assert_eq!(viewer_updated.permissions, vec!["library.view".to_string()]);

    // 2b. Custom role + second user + permission overrides
    let custom_role = runtime
        .iam
        .create_role(
            SaveRoleInput {
                name: "Curator".to_string(),
                description: Some("Can view and manage library".to_string()),
                permissions: vec!["library.view".to_string(), "library.manage".to_string()],
            },
            None,
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create role");

    let curator = runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "curator".to_string(),
                email: Some("curator@example.com".to_string()),
                password: Some("CuratorPass123!".to_string()),
                role_ids: vec![custom_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::new(
                Some("10.0.0.5".to_string()),
                Some("MarqueeTest/1.0".to_string()),
            ),
        )
        .await
        .expect("create user");
    assert!(curator.permissions.contains("library.manage"));

    let updated_curator = runtime
        .iam
        .set_user_permission_overrides(
            curator.id,
            vec![PermissionOverrideInput {
                permission: "library.manage".to_string(),
                effect: PermissionEffect::Deny,
            }],
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("set overrides");
    assert!(!updated_curator.permissions.contains("library.manage"));

    // 3. Configure external auth providers (Forward-Auth, Jellyfin, OIDC)
    let mut auth_cfg = runtime.settings.get_auth().await.unwrap().settings;
    auth_cfg.forward_auth.enabled = true;
    auth_cfg.forward_auth.auto_provision = true;
    auth_cfg.jellyfin.enabled = true;
    auth_cfg.jellyfin.server_url = mock.uri();
    auth_cfg.jellyfin.auto_provision = true;
    auth_cfg.oidc.enabled = true;
    auth_cfg.oidc.issuer_url = mock.uri();
    auth_cfg.oidc.client_id = "marquee-client".to_string();
    auth_cfg.oidc.auto_provision = true;

    runtime
        .settings
        .update_auth(UpdateAuthSettingsInput {
            settings: auth_cfg,
            oidc_client_secret: Some("oidc-secret".to_string()),
        })
        .await
        .expect("update auth settings");

    // 3a. Forward-Auth auto-provision + session validation
    let (fa_principal, fa_token) = runtime
        .external_auth
        .authenticate_forward_auth(
            "alice",
            Some("alice@example.com"),
            &[],
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("forward auth login");
    assert_eq!(fa_principal.username, "alice");
    let verified = runtime
        .auth
        .authenticate_session(&fa_token)
        .await
        .expect("verify forward auth session");
    assert_eq!(verified.user_id, fa_principal.user_id);

    // 3b. Jellyfin login against wiremock
    Mock::given(method("POST"))
        .and(path("/Users/AuthenticateByName"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "User": { "Id": "jf-user-99", "Name": "bob_jf" },
            "AccessToken": "jf-tok"
        })))
        .mount(&mock)
        .await;

    let (jf_principal, _jf_token) = runtime
        .external_auth
        .jellyfin_login("bob_jf", "pass", marquee_core::AuditContext::default())
        .await
        .expect("jellyfin login");
    assert_eq!(jf_principal.username, "bob_jf");

    // 3c. OIDC PKCE flow against wiremock (AUD-B1-006: requires verified id_token)
    const TEST_ED25519_PEM: &str = "-----BEGIN PRIVATE KEY-----\nMC4CAQAwBQYDK2VwBCIEIH0KFRVI1322hGatXszw4hURkZEdAax1owkoRdKr5f0C\n-----END PRIVATE KEY-----\n";
    const TEST_ED25519_X: &str = "_CaMrINlCa2FlXb3g7oek3YmLnIiNYH1aDogF6Oakck";

    Mock::given(method("GET"))
        .and(path("/.well-known/openid-configuration"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "issuer": mock.uri(),
            "authorization_endpoint": format!("{}/authorize", mock.uri()),
            "token_endpoint": format!("{}/token", mock.uri()),
            "userinfo_endpoint": format!("{}/userinfo", mock.uri()),
            "jwks_uri": format!("{}/jwks", mock.uri())
        })))
        .mount(&mock)
        .await;

    Mock::given(method("GET"))
        .and(path("/jwks"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "keys": [{
                "kty": "OKP",
                "crv": "Ed25519",
                "kid": "test-ed-1",
                "alg": "EdDSA",
                "use": "sig",
                "x": TEST_ED25519_X
            }]
        })))
        .mount(&mock)
        .await;

    Mock::given(method("GET"))
        .and(path("/userinfo"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "sub": "sub-carol-42",
            "preferred_username": "carol",
            "email": "carol@example.com"
        })))
        .mount(&mock)
        .await;

    // First verify that an OIDC token response without `id_token` is rejected.
    let no_id_token_guard = Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "oidc-access-123"
        })))
        .mount_as_scoped(&mock)
        .await;

    let oidc_start_reject = runtime
        .external_auth
        .oidc_start("https://marquee.example.com/api/v1/auth/oidc/callback")
        .await
        .expect("oidc start (reject)");
    let missing_id_tok_err = runtime
        .external_auth
        .oidc_callback(
            &oidc_start_reject.state,
            "auth-code-xyz",
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("userinfo-only OIDC login without id_token must be rejected");
    assert!(matches!(
        missing_id_tok_err,
        marquee_core::CoreError::Unauthorized(_)
    ));
    drop(no_id_token_guard);

    // Now return a properly signed EdDSA id_token matching the flow's nonce, iss, and aud.
    let oidc_start = runtime
        .external_auth
        .oidc_start("https://marquee.example.com/api/v1/auth/oidc/callback")
        .await
        .expect("oidc start");
    assert!(oidc_start.authorize_url.contains("code_challenge_method=S256"));
    let parsed_auth_url = url::Url::parse(&oidc_start.authorize_url).expect("parse authorize_url");
    let nonce = parsed_auth_url
        .query_pairs()
        .find(|(k, _)| k == "nonce")
        .map(|(_, v)| v.to_string())
        .expect("nonce in authorize_url");
    let mut jwt_header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::EdDSA);
    jwt_header.kid = Some("test-ed-1".to_string());
    let id_token = jsonwebtoken::encode(
        &jwt_header,
        &json!({
            "iss": mock.uri(),
            "aud": "marquee-client",
            "sub": "sub-carol-42",
            "nonce": nonce,
            "exp": (Utc::now().timestamp() + 300),
            "preferred_username": "carol",
            "email": "carol@example.com"
        }),
        &jsonwebtoken::EncodingKey::from_ed_pem(TEST_ED25519_PEM.as_bytes()).expect("ed pem"),
    )
    .expect("sign id_token");

    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "oidc-access-123",
            "id_token": id_token
        })))
        .mount(&mock)
        .await;

    let (oidc_principal, _oidc_token) = runtime
        .external_auth
        .oidc_callback(
            &oidc_start.state,
            "auth-code-xyz",
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("oidc callback");
    assert_eq!(oidc_principal.username, "carol");

    // 3d. AUD-B1-002, AUD-B1-003, AUD-B1-004, AUD-B1-007, AUD-B1-008 regressions:
    // list_users matches get_user effective permissions for system Admin.
    let admin_detail = runtime.iam.get_user(admin.user_id).await.expect("get admin");
    let listed_admin = runtime
        .iam
        .list_users()
        .await
        .expect("list users")
        .into_iter()
        .find(|u| u.id == admin.user_id)
        .expect("admin in list_users");
    assert_eq!(listed_admin.permissions, admin_detail.permissions);

    // Grant external Plex access (create mode), issue session, then revoke -> session invalidated & audit log well-formed.
    let granted = runtime
        .external_auth
        .grant_external_user_access(
            "plex",
            marquee_core::GrantExternalUserInput {
                external_id: "plex-sub-77".to_string(),
                external_username: "plex_friend".to_string(),
                external_email: Some("friend@example.com".to_string()),
                mode: "create".to_string(),
                marquee_user_id: None,
                role: Some("Viewer".to_string()),
            },
            Some(admin.user_id),
            marquee_core::AuditContext::new(
                Some("10.0.0.5".to_string()),
                Some("TestUA/1.0".to_string()),
            ),
        )
        .await
        .expect("grant plex access");
    let granted_uid: marquee_domain::UserId = granted.user_id.parse().expect("valid v7 uid");
    let (_p, friend_tok) = runtime
        .auth
        .issue_session_for_user(granted_uid, "plex", None, None, Some(7))
        .await
        .expect("issue session");
    assert!(runtime.auth.authenticate_session(&friend_tok).await.is_ok());

    // Duplicate email on external create maps to Conflict (not 500).
    let dup_err = runtime
        .external_auth
        .grant_external_user_access(
            "plex",
            marquee_core::GrantExternalUserInput {
                external_id: "plex-sub-78".to_string(),
                external_username: "plex_friend_dup".to_string(),
                external_email: Some("friend@example.com".to_string()),
                mode: "create".to_string(),
                marquee_user_id: None,
                role: Some("Viewer".to_string()),
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("duplicate email must fail with Conflict");
    assert!(matches!(dup_err, marquee_core::CoreError::Conflict(_)));

    // Revoke external access -> active session must be invalidated immediately.
    runtime
        .external_auth
        .revoke_external_user_access(
            "plex",
            "plex-sub-77",
            Some(admin.user_id),
            marquee_core::AuditContext::new(
                Some("10.0.0.5".to_string()),
                Some("TestUA/1.0".to_string()),
            ),
        )
        .await
        .expect("revoke plex access");
    assert!(
        runtime.auth.authenticate_session(&friend_tok).await.is_err(),
        "Revoking external access must invalidate active sessions"
    );

    // Verify audit log for external revoke has actor user_id, provider="plex", real IP, and target_user_id in details.
    let revoke_audits = runtime
        .iam
        .list_audit_logs(AuditLogFilter {
            event_type: Some("auth.plex_access_revoked".to_string()),
            ..Default::default()
        })
        .await
        .expect("revoke audit logs");
    assert_eq!(revoke_audits.items.len(), 1);
    let rev_entry = &revoke_audits.items[0];
    assert_eq!(rev_entry.user_id.as_deref(), Some(admin.user_id.to_string().as_str()));
    assert_eq!(rev_entry.provider.as_deref(), Some("plex"));
    assert_eq!(rev_entry.ip_address.as_deref(), Some("10.0.0.5"));
    assert_eq!(
        rev_entry.details.as_ref().and_then(|d| d.get("target_user_id")).and_then(|v| v.as_str()),
        Some(granted.user_id.as_str())
    );

    // Email > 254 chars rejected in IAM create_user.
    let long_email_err = runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "long_email_user".to_string(),
                email: Some(format!("{}@example.com", "a".repeat(250))),
                password: None,
                role_ids: vec![],
                disabled: false,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("email > 254 chars must fail validation");
    assert!(matches!(
        long_email_err,
        marquee_core::CoreError::Validation { .. }
    ));

    // Role CRUD audit log recorded (AUD-B1-008).
    let role_audits = runtime
        .iam
        .list_audit_logs(AuditLogFilter {
            event_type: Some("iam.role_created".to_string()),
            ..Default::default()
        })
        .await
        .expect("role_created audit logs");
    assert!(!role_audits.items.is_empty());

    // 4. Audit logs recorded & admin recovery works
    let audit = runtime
        .iam
        .list_audit_logs(AuditLogFilter::default())
        .await
        .expect("audit logs");
    assert!(audit.total >= 4);

    runtime
        .auth
        .recover_admin_password("admin", "RecoveredPass999!")
        .await
        .expect("recover admin");
    let (recovered_admin, _) = runtime
        .auth
        .login_local("admin", "RecoveredPass999!", None, None)
        .await
        .expect("login with recovered password");
    assert_eq!(recovered_admin.user_id, admin.user_id);
}

#[tokio::test]
async fn batch6_metadata_origin_guard_and_jellyfin_row_aad_decryption() {
    let (runtime, _dir) = boot_runtime().await;
    let mock = MockServer::start().await;

    // AUD-B6-001: Storing TMDB/TVDB keys and testing against a different override_base_url
    // without providing an explicit override_api_key must be rejected.
    runtime
        .settings
        .update_metadata(UpdateMetadataSettingsInput {
            settings: marquee_core::MetadataSettings {
                tmdb_base_url: mock.uri(),
                tvdb_base_url: mock.uri(),
                ..Default::default()
            },
            tmdb_api_key: Some("stored-tmdb-secret".to_string()),
            tvdb_api_key: Some("stored-tvdb-secret".to_string()),
            tvdb_pin: Some("1234-pin".to_string()),
            mdblist_api_key: None,
        })
        .await
        .expect("save metadata settings");

    let tmdb_exfil = runtime
        .settings
        .test_tmdb_with_url(None, Some("https://evil.example/3"))
        .await
        .expect_err("must refuse sending stored TMDB key to a different origin");
    assert!(matches!(
        tmdb_exfil,
        marquee_core::CoreError::Validation { .. }
    ));

    let tvdb_exfil = runtime
        .settings
        .test_tvdb_with_url(None, None, Some("https://evil.example/v4"))
        .await
        .expect_err("must refuse sending stored TVDB credentials to a different origin");
    assert!(matches!(
        tvdb_exfil,
        marquee_core::CoreError::Validation { .. }
    ));

    // AUD-B6-002: Jellyfin media server created with per-row AAD decrypts cleanly in list_jellyfin_auth_users.
    Mock::given(method("GET"))
        .and(path("/Users"))
        .and(wiremock::matchers::header("X-Emby-Token", "jf-row-aad-secret"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "Id": "jf-user-1",
                "Name": "Alice",
                "Policy": { "IsAdministrator": true, "IsDisabled": false }
            }
        ])))
        .mount(&mock)
        .await;

    let jf_server = runtime
        .media_servers
        .create(
            SaveMediaServerInput {
                name: "Living Room Jellyfin".to_string(),
                server_type: MediaServerType::Jellyfin,
                base_url: mock.uri(),
                api_token: Some("jf-row-aad-secret".to_string()),
                plex_discovery_token: None,
                plex_machine_id: None,
                allow_insecure_tls: false,
                enabled: true,
                notify_on_import: true,
                notify_on_upgrade: true,
                notify_on_rename: false,
                notify_on_delete: false,
                path_mappings: vec![],
            },
            None,
        )
        .await
        .expect("create jellyfin media server");

    let jf_users = runtime
        .external_auth
        .list_jellyfin_auth_users(Some(jf_server.id), &runtime.secret_key)
        .await
        .expect("list_jellyfin_auth_users must decrypt per-row AAD token");
    assert_eq!(jf_users.server_users.len(), 1);
    assert_eq!(jf_users.server_users[0].username, "Alice");
}

#[tokio::test]
async fn external_auth_audit_hardening_and_role_sync() {
    use sea_orm::{ActiveModelTrait, Set};

    let (runtime, _dir) = boot_runtime().await;
    let mock = MockServer::start().await;

    // Seed an initial Admin so we can test last-admin protection, grants, and recovery guard.
    let (admin, _) = runtime
        .auth
        .initial_setup(
            SetupRequest {
                username: "admin".to_string(),
                email: Some("admin@example.com".to_string()),
                password: "StrongPassword123!".to_string(),
            },
            None,
            None,
        )
        .await
        .expect("initial setup");

    // 1. OIDC discovery test parity: rejects missing jwks_uri and issuer mismatch, accepts blank issuer.
    {
        let _no_jwks = Mock::given(method("GET"))
            .and(path("/.well-known/openid-configuration"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issuer": mock.uri(),
                "authorization_endpoint": format!("{}/authorize", mock.uri()),
                "token_endpoint": format!("{}/token", mock.uri())
            })))
            .mount_as_scoped(&mock)
            .await;
        let err = runtime
            .external_auth
            .test_oidc_discovery(&mock.uri(), false)
            .await
            .expect_err("discovery without jwks_uri must fail test");
        assert!(matches!(err, marquee_core::CoreError::External(_)));
    }
    {
        let _mismatch = Mock::given(method("GET"))
            .and(path("/.well-known/openid-configuration"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issuer": "https://wrong-issuer.example.com",
                "authorization_endpoint": format!("{}/authorize", mock.uri()),
                "token_endpoint": format!("{}/token", mock.uri()),
                "jwks_uri": format!("{}/jwks", mock.uri())
            })))
            .mount_as_scoped(&mock)
            .await;
        let err = runtime
            .external_auth
            .test_oidc_discovery(&mock.uri(), false)
            .await
            .expect_err("discovery with mismatched issuer must fail test");
        assert!(matches!(err, marquee_core::CoreError::External(_)));
    }
    {
        let _blank_issuer = Mock::given(method("GET"))
            .and(path("/.well-known/openid-configuration"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issuer": "   ",
                "authorization_endpoint": format!("{}/authorize", mock.uri()),
                "token_endpoint": format!("{}/token", mock.uri()),
                "jwks_uri": format!("{}/jwks", mock.uri())
            })))
            .mount_as_scoped(&mock)
            .await;
        let res = runtime
            .external_auth
            .test_oidc_discovery(&mock.uri(), false)
            .await
            .expect("blank doc.issuer must fall back to configured issuer");
        assert_eq!(res.issuer, mock.uri());
    }

    // 2. Forward-Auth multi-group role mapping (order-independent) + role sync on subsequent login +
    //    empty-email normalization so two users with "" email both provision cleanly.
    let mut auth_cfg = runtime.settings.get_auth().await.unwrap().settings;
    auth_cfg.forward_auth.enabled = true;
    auth_cfg.forward_auth.auto_provision = true;
    auth_cfg.forward_auth.default_role = "User".to_string();
    auth_cfg.forward_auth.group_role_map = BTreeMap::from([
        ("everyone".to_string(), "Viewer".to_string()),
        ("admins".to_string(), "Admin".to_string()),
    ]);
    auth_cfg.plex.enabled = true;
    auth_cfg.plex.auto_provision = true;
    auth_cfg.plex.require_server_access = false;
    auth_cfg.plex.allowed_machine_ids = vec!["   ".to_string()];
    auth_cfg.jellyfin.enabled = true;
    auth_cfg.jellyfin.server_url = mock.uri();
    auth_cfg.jellyfin.auto_provision = false;
    runtime
        .settings
        .update_auth(UpdateAuthSettingsInput {
            settings: auth_cfg.clone(),
            oidc_client_secret: None,
        })
        .await
        .expect("save auth settings");

    // Two users with blank emails must both provision without hitting UNIQUE(email) conflict.
    let (p1, _) = runtime
        .external_auth
        .authenticate_forward_auth(
            "multi_role_user",
            Some("   "),
            &["everyone".to_string(), "admins".to_string()],
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("provision multi-role user");
    assert!(p1.roles.contains(&"Admin".to_string()));
    assert!(p1.roles.contains(&"Viewer".to_string()));

    let (p2, _) = runtime
        .external_auth
        .authenticate_forward_auth(
            "second_blank_email_user",
            Some(""),
            &["everyone".to_string()],
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("second blank email user must not conflict");
    assert_eq!(p2.roles, vec!["Viewer".to_string()]);

    // Subsequent login with updated groups removes `Admin` from provider-sourced roles and keeps `Viewer`.
    let (p1_synced, _) = runtime
        .external_auth
        .authenticate_forward_auth(
            "multi_role_user",
            Some(""),
            &["everyone".to_string()],
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("re-login syncs provider roles");
    assert_eq!(p1_synced.user_id, p1.user_id);
    assert_eq!(p1_synced.roles, vec!["Viewer".to_string()]);

    // 3. `AuthService::recover_admin_password` rejects non-Admin users.
    let non_admin_err = runtime
        .auth
        .recover_admin_password("second_blank_email_user", "NewValidPass123!")
        .await
        .expect_err("recover_admin_password must reject non-Admin users");
    assert!(matches!(non_admin_err, marquee_core::CoreError::Forbidden(_)));

    // 4. Pre-seeded empty `auth.plex_client_id` row updates cleanly (no PK violation) +
    //    concurrent `plex_poll` consumes the PIN atomically (only 1 succeeds) +
    //    whitespace-only `allowed_machine_ids` does not lock out users + empty username falls back to title.
    let now = Utc::now().fixed_offset();
    runtime
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                marquee_db::entities::settings::ActiveModel {
                    key: Set("auth.plex_client_id".to_string()),
                    schema_version: Set(1),
                    value_text: Set("   ".to_string()),
                    encrypted: Set(false),
                    updated_at: Set(now),
                }
                .insert(tx)
                .await?;
                Ok::<(), marquee_core::CoreError>(())
            })
        })
        .await
        .expect("seed blank plex_client_id");

    Mock::given(method("POST"))
        .and(path("/api/v2/pins"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": 4242,
            "code": "ZXCV"
        })))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/pins/4242"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "authToken": "plex-tok-ok"
        })))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/user"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 77701,
            "username": "",
            "title": "HomeKid",
            "email": ""
        })))
        .mount(&mock)
        .await;

    let ext_auth = marquee_core::ExternalAuthService::new(
        runtime.db.clone(),
        runtime.secret_key.clone(),
        runtime.auth.clone(),
        runtime.settings.clone(),
        runtime.http_factory.clone(),
    )
    .with_plex_api_base(mock.uri());

    let pin = ext_auth.plex_start().await.expect("plex_start heals empty client_id row");
    let (r_a, r_b) = tokio::join!(
        ext_auth.plex_poll(pin.pin_id, marquee_core::AuditContext::default()),
        ext_auth.plex_poll(pin.pin_id, marquee_core::AuditContext::default()),
    );
    let successes: Vec<_> = [r_a, r_b].into_iter().filter_map(Result::ok).collect();
    assert_eq!(
        successes.len(),
        1,
        "concurrent plex_poll on the same authorized PIN must succeed exactly once"
    );
    assert_eq!(
        successes[0].0.principal.as_ref().unwrap().username,
        "HomeKid"
    );

    // 5. Explicit grants hardening: create rejects already-linked identity, link rejects disabled user,
    //    link update preserves original created_at, and >254 char email fails validation.
    let created_grant = runtime
        .external_auth
        .grant_external_user_access(
            "plex",
            marquee_core::GrantExternalUserInput {
                external_id: "plex-sub-guard-1".to_string(),
                external_username: "guard_user".to_string(),
                external_email: Some("guard@example.com".to_string()),
                mode: "create".to_string(),
                marquee_user_id: None,
                role: Some("Viewer".to_string()),
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("initial create grant");

    let dup_create_err = runtime
        .external_auth
        .grant_external_user_access(
            "plex",
            marquee_core::GrantExternalUserInput {
                external_id: "plex-sub-guard-1".to_string(),
                external_username: "guard_user_2".to_string(),
                external_email: None,
                mode: "create".to_string(),
                marquee_user_id: None,
                role: Some("Viewer".to_string()),
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("create mode must reject already-linked identity");
    assert!(matches!(dup_create_err, marquee_core::CoreError::Conflict(_)));

    let updated_grant = runtime
        .external_auth
        .grant_external_user_access(
            "plex",
            marquee_core::GrantExternalUserInput {
                external_id: "plex-sub-guard-1".to_string(),
                external_username: "guard_user_renamed".to_string(),
                external_email: Some("guard@example.com".to_string()),
                mode: "link".to_string(),
                marquee_user_id: Some(created_grant.user_id.clone()),
                role: None,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("re-link grant preserves created_at");
    assert_eq!(updated_grant.created_at, created_grant.created_at);

    let disabled_user = runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "disabled_target".to_string(),
                email: None,
                password: None,
                role_ids: vec![],
                disabled: true,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create disabled user");
    let disabled_link_err = runtime
        .external_auth
        .grant_external_user_access(
            "plex",
            marquee_core::GrantExternalUserInput {
                external_id: "plex-sub-disabled".to_string(),
                external_username: "disabled_ext".to_string(),
                external_email: None,
                mode: "link".to_string(),
                marquee_user_id: Some(disabled_user.id.to_string()),
                role: None,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("linking external identity to disabled user must fail validation");
    assert!(matches!(
        disabled_link_err,
        marquee_core::CoreError::Validation { .. }
    ));

    // 6. Failed Jellyfin login writes `auth.login_failed` audit entry.
    Mock::given(method("POST"))
        .and(path("/Users/AuthenticateByName"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&mock)
        .await;
    let jf_err = runtime
        .external_auth
        .jellyfin_login(
            "baduser",
            "badpass",
            marquee_core::AuditContext::new(Some("203.0.113.9".to_string()), None),
        )
        .await
        .expect_err("401 from jellyfin must fail");
    assert!(matches!(jf_err, marquee_core::CoreError::Unauthorized(_)));
    let failed_logs = runtime
        .iam
        .list_audit_logs(AuditLogFilter {
            event_type: Some("auth.login_failed".to_string()),
            ..Default::default()
        })
        .await
        .expect("list login_failed audits");
    assert!(
        failed_logs
            .items
            .iter()
            .any(|l| l.provider.as_deref() == Some("jellyfin")
                && l.ip_address.as_deref() == Some("203.0.113.9")),
        "failed Jellyfin login must record auth.login_failed audit event"
    );
}

#[tokio::test]
async fn auth_and_iam_stage1a_hardening() {
    let (runtime, _dir) = boot_runtime().await;

    // 1. Setup admin & verify fast-fail on empty tokens/keys and prune_audit_logs bounds.
    let (admin, admin_token) = runtime
        .auth
        .initial_setup(
            SetupRequest {
                username: "admin".to_string(),
                email: Some("admin@example.com".to_string()),
                password: "StrongPassword123!".to_string(),
            },
            Some("127.0.0.1".to_string()),
            Some("TestAgent/1.0".to_string()),
        )
        .await
        .expect("initial setup");

    assert!(runtime.auth.authenticate_session("   ").await.is_err());
    assert!(runtime.auth.authenticate_api_key("   ").await.is_err());
    assert!(matches!(
        runtime.auth.prune_audit_logs(0).await,
        Err(marquee_core::CoreError::Validation { .. })
    ));

    // 2. Wrong current password logs `auth.password_change_failed`.
    let bad_pw_err = runtime
        .auth
        .change_password(
            admin.user_id,
            Some("WrongPassword!"),
            "BrandNewPassword123!",
            Some(&admin_token),
            marquee_core::AuditContext::new(Some("10.1.2.3".to_string()), None),
        )
        .await
        .expect_err("wrong current password must fail");
    assert!(matches!(bad_pw_err, marquee_core::CoreError::Unauthorized(_)));
    let pw_fail_logs = runtime
        .iam
        .list_audit_logs(AuditLogFilter {
            event_type: Some("auth.password_change_failed".to_string()),
            ..Default::default()
        })
        .await
        .expect("list password_change_failed logs");
    assert_eq!(pw_fail_logs.items.len(), 1);
    assert_eq!(pw_fail_logs.items[0].ip_address.as_deref(), Some("10.1.2.3"));

    // 3. Logout records `auth.logout` audit event and revokes session.
    runtime
        .auth
        .logout_with_audit(
            &admin_token,
            marquee_core::AuditContext::new(Some("10.1.2.4".to_string()), None),
        )
        .await
        .expect("logout_with_audit");
    assert!(runtime.auth.authenticate_session(&admin_token).await.is_err());
    let logout_logs = runtime
        .iam
        .list_audit_logs(AuditLogFilter {
            event_type: Some("auth.logout".to_string()),
            ..Default::default()
        })
        .await
        .expect("list logout logs");
    assert_eq!(logout_logs.items.len(), 1);
    assert_eq!(logout_logs.items[0].ip_address.as_deref(), Some("10.1.2.4"));

    // 4. Disabled user cannot create API keys or change password; API key name rejects control chars.
    let disabled_user = runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "disabled_acct".to_string(),
                email: None,
                password: Some("ValidPass123!".to_string()),
                role_ids: vec![],
                disabled: true,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create disabled user");
    assert!(matches!(
        runtime
            .auth
            .create_api_key(disabled_user.id, "key1", None)
            .await,
        Err(marquee_core::CoreError::Forbidden(_))
    ));
    assert!(matches!(
        runtime
            .auth
            .create_api_key(admin.user_id, "bad\nkey", None)
            .await,
        Err(marquee_core::CoreError::Validation { .. })
    ));
    assert!(matches!(
        runtime
            .auth
            .change_password(
                disabled_user.id,
                Some("ValidPass123!"),
                "NewValidPass456!",
                None,
                marquee_core::AuditContext::default(),
            )
            .await,
        Err(marquee_core::CoreError::Forbidden(_))
    ));

    // 5. Prefix filter escaping: create an API key (event_type = "api_key.created") and verify
    //    `api_key.` matches it while `api%key.` / `api_X.` do not match via unescaped wildcards.
    let (_k, _) = runtime
        .auth
        .create_api_key(admin.user_id, "Ops Key", None)
        .await
        .expect("create api key");
    let api_key_logs = runtime
        .iam
        .list_audit_logs(AuditLogFilter {
            event_type: Some("api_key.".to_string()),
            ..Default::default()
        })
        .await
        .expect("filter api_key. prefix");
    assert_eq!(api_key_logs.items.len(), 1);
    assert_eq!(api_key_logs.items[0].event_type, "api_key.created");

    let wildcard_logs = runtime
        .iam
        .list_audit_logs(AuditLogFilter {
            event_type: Some("%.".to_string()),
            ..Default::default()
        })
        .await
        .expect("wildcard prefix must be escaped");
    assert_eq!(wildcard_logs.items.len(), 0);

    // 6. Case-insensitive built-in role collision rejected in IAM roles CRUD.
    let builtin_collide = runtime
        .iam
        .create_role(
            SaveRoleInput {
                name: "admin".to_string(),
                description: None,
                permissions: vec!["library.view".to_string()],
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("lowercase 'admin' must conflict with built-in Admin");
    assert!(matches!(builtin_collide, marquee_core::CoreError::Conflict(_)));

    // 7. Oversized preferences JSON rejected at core IamService boundary.
    let huge_prefs = json!({ "blob": "x".repeat(marquee_core::MAX_PREFERENCES_JSON_BYTES + 64) });
    let pref_err = runtime
        .iam
        .update_user_preferences(admin.user_id, huge_prefs)
        .await
        .expect_err("oversized preferences must fail validation");
    assert!(matches!(pref_err, marquee_core::CoreError::Validation { .. }));

    // 8. Control chars in username rejected & `iam.user_updated` records forensic change flags.
    let ctrl_err = runtime
        .iam
        .update_user(
            disabled_user.id,
            UpdateUserInput {
                username: Some("bad\nuser".to_string()),
                email: None,
                password: None,
                role_ids: None,
                disabled: None,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("control chars in username must fail");
    assert!(matches!(ctrl_err, marquee_core::CoreError::Validation { .. }));

    runtime
        .iam
        .update_user(
            disabled_user.id,
            UpdateUserInput {
                username: None,
                email: None,
                password: Some("RotatedPass789!".to_string()),
                role_ids: None,
                disabled: Some(false),
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("re-enable and rotate password");
    let update_logs = runtime
        .iam
        .list_audit_logs(AuditLogFilter {
            event_type: Some("iam.user_updated".to_string()),
            ..Default::default()
        })
        .await
        .expect("list user_updated logs");
    let details = update_logs.items[0].details.as_ref().expect("details");
    assert_eq!(details.get("password_changed"), Some(&json!(true)));
    assert_eq!(details.get("disabled"), Some(&json!(false)));
    assert!(!details.to_string().contains("RotatedPass789!"));
}

#[tokio::test]
async fn system_and_settings_stage1c_hardening() {
    let (runtime, _dir) = boot_runtime().await;

    // 1. GeneralSettings rejects embedded credentials in public_url and control chars in instance_name.
    let bad_pub = runtime
        .settings
        .update_general(GeneralSettings {
            public_url: "https://user:pass@marquee.example.com".to_string(),
            ..Default::default()
        })
        .await
        .expect_err("embedded credentials in public_url must fail");
    assert!(matches!(bad_pub, marquee_core::CoreError::Validation { .. }));

    let bad_name = runtime
        .settings
        .update_general(GeneralSettings {
            instance_name: "Marquee\nEvil".to_string(),
            ..Default::default()
        })
        .await
        .expect_err("control chars in instance_name must fail");
    assert!(matches!(bad_name, marquee_core::CoreError::Validation { .. }));

    // Save valid general + encrypted auth secret so backup includes both plaintext and encrypted rows.
    runtime
        .settings
        .update_general(GeneralSettings {
            instance_name: "Good Instance".to_string(),
            ..Default::default()
        })
        .await
        .expect("save general");
    let mut auth = runtime.settings.get_auth().await.unwrap().settings;
    auth.plex.allowed_machine_ids = vec!["  ".to_string(), " mach-1 ".to_string()];
    let saved_auth = runtime
        .settings
        .update_auth(UpdateAuthSettingsInput {
            settings: auth.clone(),
            oidc_client_secret: Some("top-secret-oidc".to_string()),
        })
        .await
        .expect("save auth");
    assert_eq!(saved_auth.settings.plex.allowed_machine_ids, vec!["mach-1"]);

    // Custom forward_auth with empty user_header rejected when enabled.
    let mut bad_fa = auth.clone();
    bad_fa.forward_auth.enabled = true;
    bad_fa.forward_auth.preset = "custom".to_string();
    bad_fa.forward_auth.user_header = "   ".to_string();
    assert!(matches!(
        runtime
            .settings
            .update_auth(UpdateAuthSettingsInput {
                settings: bad_fa,
                oidc_client_secret: None,
            })
            .await,
        Err(marquee_core::CoreError::Validation { .. })
    ));

    // 2. Automation & Metadata validation hardening.
    assert!(matches!(
        runtime
            .settings
            .update_automation(AutomationSettings {
                max_stalled_mins: -5,
                ..Default::default()
            })
            .await,
        Err(marquee_core::CoreError::Validation { .. })
    ));
    assert!(matches!(
        runtime
            .settings
            .update_automation(AutomationSettings {
                protocol_preference: "invalid_proto".to_string(),
                ..Default::default()
            })
            .await,
        Err(marquee_core::CoreError::Validation { .. })
    ));
    assert!(matches!(
        runtime
            .settings
            .update_metadata(UpdateMetadataSettingsInput {
                settings: marquee_core::MetadataSettings {
                    default_episode_ordering: "bogus_order".to_string(),
                    ..Default::default()
                },
                tmdb_api_key: None,
                tvdb_api_key: None,
                tvdb_pin: None,
                mdblist_api_key: None,
            })
            .await,
        Err(marquee_core::CoreError::Validation { .. })
    ));

    // 3. Concurrent `create_backup` calls within the same second produce distinct files.
    let (b1, b2) = tokio::join!(
        runtime.system.create_backup(Some("same")),
        runtime.system.create_backup(Some("same")),
    );
    let b1 = b1.expect("backup 1");
    let b2 = b2.expect("backup 2");
    assert_ne!(b1.filename, b2.filename);
    assert_eq!(runtime.system.list_backups().await.unwrap().len(), 2);

    // 4. Hardened `restore_backup_bytes` rejects unsupported schema_version, plaintext secret overwrite,
    //    and corrupt JSON for known settings keys without modifying the DB.
    let bad_schema = serde_json::to_vec(&json!({
        "schema_version": 999,
        "created_at": Utc::now(),
        "marquee_version": "2.0.0",
        "settings": []
    }))
    .unwrap();
    assert!(matches!(
        runtime
            .system
            .restore_backup_bytes("bad-schema.json", &bad_schema)
            .await,
        Err(marquee_core::CoreError::Validation { .. })
    ));

    let plaintext_secret = serde_json::to_vec(&json!({
        "schema_version": 1,
        "created_at": Utc::now(),
        "marquee_version": "2.0.0",
        "settings": [{
            "key": "settings.auth.secrets",
            "schema_version": 1,
            "value_text": "{\"oidc_client_secret\":\"leaked\"}",
            "encrypted": false
        }]
    }))
    .unwrap();
    assert!(matches!(
        runtime
            .system
            .restore_backup_bytes("plaintext-secret.json", &plaintext_secret)
            .await,
        Err(marquee_core::CoreError::Validation { .. })
    ));

    let corrupt_general = serde_json::to_vec(&json!({
        "schema_version": 1,
        "created_at": Utc::now(),
        "marquee_version": "2.0.0",
        "settings": [{
            "key": "settings.general",
            "schema_version": 1,
            "value_text": "{not valid json",
            "encrypted": false
        }]
    }))
    .unwrap();
    assert!(matches!(
        runtime
            .system
            .restore_backup_bytes("corrupt-general.json", &corrupt_general)
            .await,
        Err(marquee_core::CoreError::Validation { .. })
    ));
    // Live settings must remain untouched after rejected restores.
    assert_eq!(
        runtime.settings.get_general().await.unwrap().instance_name,
        "Good Instance"
    );

    // 5. Valid restore round-trip works for both plaintext and encrypted settings.
    runtime
        .settings
        .update_general(GeneralSettings {
            instance_name: "Modified".to_string(),
            ..Default::default()
        })
        .await
        .expect("modify general");
    let restored = runtime
        .system
        .restore_backup(&b1.filename)
        .await
        .expect("restore valid backup");
    assert!(restored.settings_restored >= 2);
    assert_eq!(
        runtime.settings.get_general().await.unwrap().instance_name,
        "Good Instance"
    );
}

#[tokio::test]
async fn read_models_audit_vl_validation_calendar_wanted_and_local_alias_lookup() {
    let (runtime, _dir) = boot_runtime().await;

    // 1. Virtual library validation: reject control chars & inverted year_min/year_max; allow CJK.
    let bad_ctrl = runtime
        .read_models
        .create_virtual_library(SaveVirtualLibraryInput {
            name: "Bad\nVL".to_string(),
            media_type: VirtualMediaType::Any,
            rules: VirtualLibraryRules::default(),
            enabled: true,
        })
        .await;
    assert!(matches!(
        bad_ctrl,
        Err(marquee_core::CoreError::Validation { .. })
    ));

    let bad_years = runtime
        .read_models
        .create_virtual_library(SaveVirtualLibraryInput {
            name: "Inverted Years".to_string(),
            media_type: VirtualMediaType::Movie,
            rules: VirtualLibraryRules {
                year_min: Some(2025),
                year_max: Some(2020),
                ..Default::default()
            },
            enabled: true,
        })
        .await;
    assert!(matches!(
        bad_years,
        Err(marquee_core::CoreError::Validation { .. })
    ));

    let cjk_vl = runtime
        .read_models
        .create_virtual_library(SaveVirtualLibraryInput {
            name: "進".repeat(100),
            media_type: VirtualMediaType::Anime,
            rules: VirtualLibraryRules::default(),
            enabled: true,
        })
        .await
        .expect("100-char CJK virtual library name must succeed");
    assert_eq!(cjk_vl.name.chars().count(), 100);

    // 2. Local SQL lookup matches via media_aliases and handles LIKE wildcards + NUL bytes safely.
    let movie = runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Spirited Away".to_string(),
            year: Some(2001),
            overview: Some("Chihiro enters a spirit world.".to_string()),
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(125),
            content_rating: None,
            original_language: Some("ja".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "129".to_string())],
            aliases: vec![marquee_core::UpsertAliasInput {
                alias: "Sen to Chihiro no Kamikakushi".to_string(),
                language: Some("ja".to_string()),
                source: "manual".to_string(),
            }],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();

    let by_alias = runtime
        .read_models
        .lookup_movies(Some("Kamikakushi"), None, None)
        .await
        .unwrap();
    assert_eq!(by_alias.len(), 1);
    assert_eq!(by_alias[0].local_media_item_id, Some(movie.id));

    // Wildcard "%" must not match Spirited Away; NUL byte must not crash SQL.
    let wildcard = runtime
        .read_models
        .lookup_movies(Some("%\0"), None, None)
        .await
        .unwrap();
    assert!(wildcard.is_empty());

    // 3. Calendar returns empty when start > end, and browse/wanted handle extreme page numbers.
    let today = Utc::now().date_naive();
    let inverted_cal = runtime
        .read_models
        .calendar(today + Duration::days(5), today, true)
        .await
        .unwrap();
    assert!(inverted_cal.is_empty());

    let extreme_browse = runtime
        .read_models
        .browse(LibraryBrowseQuery {
            page: Some(u64::MAX),
            search: Some("test\0nul".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(extreme_browse.page, 10_000);
    assert!(extreme_browse.items.is_empty());

    let extreme_wanted = runtime
        .read_models
        .wanted_missing(WantedFilter {
            page: Some(u64::MAX),
            page_size: Some(200),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(extreme_wanted.page, 10_000);
    assert!(extreme_wanted.items.is_empty());
}

#[tokio::test]
async fn read_models_audit_discover_and_lookup_respect_custom_tmdb_base_url_and_movie_imdb() {
    use marquee_core::MetadataSettings;
    let (runtime, _dir) = boot_runtime().await;
    let mock = MockServer::start().await;

    runtime
        .settings
        .update_metadata(UpdateMetadataSettingsInput {
            settings: MetadataSettings {
                tmdb_base_url: mock.uri(),
                ..MetadataSettings::default()
            },
            tmdb_api_key: Some("test-tmdb-key".to_string()),
            tvdb_api_key: None,
            tvdb_pin: None,
            mdblist_api_key: None,
        })
        .await
        .unwrap();

    // Seed a local movie so discover cross-reference marks it `in_library: true`.
    let local_matrix = runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "The Matrix".to_string(),
            year: Some(1999),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(136),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "603".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();

    // 1. discover_shelf respects custom tmdb_base_url and cross-references local library.
    Mock::given(method("GET"))
        .and(path("/trending/all/week"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results": [
                {
                    "id": 603,
                    "media_type": "movie",
                    "title": "The Matrix",
                    "release_date": "1999-03-30",
                    "overview": "Red pill or blue pill."
                },
                {
                    "id": 604,
                    "media_type": "movie",
                    "title": "The Matrix Reloaded",
                    "release_date": "2003-05-15",
                    "overview": "Sequel."
                }
            ]
        })))
        .mount(&mock)
        .await;

    let shelf = runtime
        .read_models
        .discover_shelf("trending", 1)
        .await
        .expect("discover_shelf must use custom tmdb_base_url");
    assert_eq!(shelf.len(), 2);
    assert!(shelf[0].in_library);
    assert_eq!(shelf[0].media_item_id, Some(local_matrix.id));
    assert!(!shelf[1].in_library);

    // Invalid shelf name rejected before hitting TMDB.
    let bad_shelf = runtime.read_models.discover_shelf("bad\nshelf", 1).await;
    assert!(matches!(
        bad_shelf,
        Err(marquee_core::CoreError::Validation { .. })
    ));

    // 2. lookup_movies resolves IMDb ID via TMDB /find/{imdb_id} when not in local catalog.
    Mock::given(method("GET"))
        .and(path("/find/tt0137523"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "movie_results": [{
                "id": 550,
                "title": "Fight Club",
                "release_date": "1999-10-15",
                "overview": "First rule."
            }],
            "tv_results": []
        })))
        .mount(&mock)
        .await;

    let found_by_imdb = runtime
        .read_models
        .lookup_movies(None, None, Some("tt0137523"))
        .await
        .unwrap();
    assert_eq!(found_by_imdb.len(), 1);
    assert_eq!(found_by_imdb[0].title, "Fight Club");
    assert_eq!(found_by_imdb[0].tmdb_id, Some(550));
    assert_eq!(found_by_imdb[0].imdb_id.as_deref(), Some("tt0137523"));
    assert_eq!(found_by_imdb[0].local_media_item_id, None);
}

#[tokio::test]
async fn part_3b_media_server_notification_library_and_outbox_hardening() {
    let (runtime, _dir) = boot_runtime().await;

    // 1. Media server origin-change secret guard, embedded creds rejection, and Plex token type guard.
    let bad_creds = runtime
        .media_servers
        .create(
            SaveMediaServerInput {
                name: "Bad Creds".to_string(),
                server_type: MediaServerType::Jellyfin,
                base_url: "http://user:pass@127.0.0.1:8096".to_string(),
                api_token: Some("tok".to_string()),
                plex_discovery_token: None,
                plex_machine_id: None,
                allow_insecure_tls: false,
                enabled: true,
                notify_on_import: true,
                notify_on_upgrade: true,
                notify_on_rename: true,
                notify_on_delete: true,
                path_mappings: vec![],
            },
            None,
        )
        .await;
    assert!(matches!(
        bad_creds,
        Err(marquee_core::CoreError::Validation { field: Some(ref f), .. }) if f == "base_url"
    ));

    let bad_plex_tok = runtime
        .media_servers
        .create(
            SaveMediaServerInput {
                name: "Bad Plex Token".to_string(),
                server_type: MediaServerType::Jellyfin,
                base_url: "http://127.0.0.1:8096".to_string(),
                api_token: None,
                plex_discovery_token: Some("disc-tok".to_string()),
                plex_machine_id: Some("machine-1".to_string()),
                allow_insecure_tls: false,
                enabled: true,
                notify_on_import: true,
                notify_on_upgrade: true,
                notify_on_rename: true,
                notify_on_delete: true,
                path_mappings: vec![],
            },
            Some("user-1"),
        )
        .await;
    assert!(matches!(
        bad_plex_tok,
        Err(marquee_core::CoreError::Validation { field: Some(ref f), .. }) if f == "plex_discovery_token"
    ));

    let srv = runtime
        .media_servers
        .create(
            SaveMediaServerInput {
                name: "Local Jellyfin".to_string(),
                server_type: MediaServerType::Jellyfin,
                base_url: "http://127.0.0.1:18096".to_string(),
                api_token: Some("jf-secret-token".to_string()),
                plex_discovery_token: None,
                plex_machine_id: None,
                allow_insecure_tls: false,
                enabled: false,
                notify_on_import: true,
                notify_on_upgrade: true,
                notify_on_rename: true,
                notify_on_delete: true,
                path_mappings: vec![],
            },
            None,
        )
        .await
        .unwrap();

    // Changing origin while preserving api_token (None) must fail.
    let err_origin = runtime
        .media_servers
        .update(
            srv.id,
            SaveMediaServerInput {
                name: "Local Jellyfin".to_string(),
                server_type: MediaServerType::Jellyfin,
                base_url: "http://127.0.0.1:28096".to_string(),
                api_token: None,
                plex_discovery_token: None,
                plex_machine_id: None,
                allow_insecure_tls: false,
                enabled: false,
                notify_on_import: true,
                notify_on_upgrade: true,
                notify_on_rename: true,
                notify_on_delete: true,
                path_mappings: vec![],
            },
            None,
        )
        .await;
    assert!(matches!(
        err_origin,
        Err(marquee_core::CoreError::Validation { field: Some(ref f), .. }) if f == "api_token"
    ));

    // 2. Notification channel origin-change secret guard & public URL embedded-creds rejection.
    let bad_notif_url = runtime
        .notifications
        .create(SaveNotificationChannelInput {
            name: "Bad URL".to_string(),
            channel_type: NotificationChannelType::Webhook,
            enabled: true,
            allow_insecure_tls: false,
            on_grab: true,
            on_import: true,
            on_upgrade: true,
            on_rename: false,
            on_delete: false,
            on_download_failed: true,
            on_health_issue: true,
            config: ChannelPublicConfig {
                url: Some("https://user:pass@hooks.example.com/hook".to_string()),
                ..Default::default()
            },
            secrets: None,
        })
        .await;
    assert!(matches!(
        bad_notif_url,
        Err(marquee_core::CoreError::Validation { field: Some(ref f), .. }) if f == "config.url"
    ));

    let chan = runtime
        .notifications
        .create(SaveNotificationChannelInput {
            name: "Origin Guard Webhook".to_string(),
            channel_type: NotificationChannelType::Webhook,
            enabled: false,
            allow_insecure_tls: false,
            on_grab: true,
            on_import: true,
            on_upgrade: true,
            on_rename: false,
            on_delete: false,
            on_download_failed: true,
            on_health_issue: true,
            config: ChannelPublicConfig {
                url: Some("http://127.0.0.1:19001/hook".to_string()),
                ..Default::default()
            },
            secrets: Some(ChannelSecretConfig {
                signing_secret: Some("hmac-secret-xyz".to_string()),
                ..Default::default()
            }),
        })
        .await
        .unwrap();

    // Changing origin while preserving signing_secret (secrets: None) must fail.
    let err_notif_origin = runtime
        .notifications
        .update(
            chan.id,
            SaveNotificationChannelInput {
                name: "Origin Guard Webhook".to_string(),
                channel_type: NotificationChannelType::Webhook,
                enabled: false,
                allow_insecure_tls: false,
                on_grab: true,
                on_import: true,
                on_upgrade: true,
                on_rename: false,
                on_delete: false,
                on_download_failed: true,
                on_health_issue: true,
                config: ChannelPublicConfig {
                    url: Some("http://127.0.0.1:29001/hook".to_string()),
                    ..Default::default()
                },
                secrets: None,
            },
        )
        .await;
    assert!(matches!(
        err_notif_origin,
        Err(marquee_core::CoreError::Validation { field: Some(ref f), .. }) if f == "secrets"
    ));

    // Explicitly clearing signing_secret via Some("") allows the origin change.
    let cleared_chan = runtime
        .notifications
        .update(
            chan.id,
            SaveNotificationChannelInput {
                name: "Origin Guard Webhook".to_string(),
                channel_type: NotificationChannelType::Webhook,
                enabled: false,
                allow_insecure_tls: false,
                on_grab: true,
                on_import: true,
                on_upgrade: true,
                on_rename: false,
                on_delete: false,
                on_download_failed: true,
                on_health_issue: true,
                config: ChannelPublicConfig {
                    url: Some("http://127.0.0.1:29001/hook".to_string()),
                    ..Default::default()
                },
                secrets: Some(ChannelSecretConfig {
                    signing_secret: Some(String::new()),
                    ..Default::default()
                }),
            },
        )
        .await
        .unwrap();
    assert!(!cleared_chan.has_signing_secret);

    // 3. Targeted outbox retries for deleted/disabled media server & disabled notification channel succeed as no-ops.
    let srv_id_raw = srv.id.as_i64();
    let chan_id_raw = chan.id.as_i64();
    runtime
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                OutboxDispatcher::enqueue_in_tx(
                    tx,
                    OutboxEventInput {
                        topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                        dedup_key: None,
                        payload: json!({ "server_id": 999999, "event": "import", "path": "/data/x" }),
                    },
                )
                .await?;
                OutboxDispatcher::enqueue_in_tx(
                    tx,
                    OutboxEventInput {
                        topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                        dedup_key: None,
                        payload: json!({ "server_id": srv_id_raw, "event": "import", "path": "/data/x" }),
                    },
                )
                .await?;
                OutboxDispatcher::enqueue_in_tx(
                    tx,
                    OutboxEventInput {
                        topic: OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string(),
                        dedup_key: None,
                        payload: json!({ "channel_id": chan_id_raw, "event": "on_grab", "title": "Test" }),
                    },
                )
                .await?;
                Ok::<(), marquee_core::CoreError>(())
            })
        })
        .await
        .unwrap();

    let handler = runtime.default_outbox_handler();
    let batch = runtime.outbox.process_batch(&*handler).await.unwrap();
    assert_eq!(batch.sent, 3);
    assert_eq!(batch.retried, 0);

    // 4. LibraryService attributes invalid scan_quality_profile_id accurately.
    let bad_lib = runtime
        .libraries
        .create(marquee_core::CreateLibraryInput {
            name: "Bad Scan QP".to_string(),
            media_type: marquee_domain::MediaType::Movie,
            default_quality_profile_id: None,
            scan_quality_profile_mode: marquee_domain::ScanProfileMode::Explicit,
            scan_quality_profile_id: Some(marquee_domain::QualityProfileId::new(999999)),
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: marquee_domain::MonitorPreset::All,
            default_minimum_availability: marquee_domain::MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: false,
            enabled: true,
            is_default: false,
            root_folders: vec![],
            default_tag_ids: vec![],
        })
        .await;
    assert!(matches!(
        bad_lib,
        Err(marquee_core::CoreError::Validation { field: Some(ref f), .. }) if f == "scan_quality_profile_id"
    ));
}

#[tokio::test]
async fn backup_restore_semantic_validation_and_library_root_boundaries() {
    let (runtime, data_dir) = boot_runtime().await;
    let media_dir = tempfile::tempdir().unwrap();
    let movies_root = media_dir.path().join("movies");
    std::fs::create_dir_all(&movies_root).unwrap();

    // 1. LibraryService with data_dir configured rejects root, system dirs, symlinks, and data_dir overlaps.
    let lib_svc = runtime
        .libraries
        .clone()
        .with_data_dir(data_dir.path().to_path_buf());
    let valid_lib = lib_svc
        .create(CreateLibraryInput {
            name: "Bounded Movies".to_string(),
            media_type: MediaType::Movie,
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
            root_folders: vec![movies_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .expect("sibling media dir outside data_dir must succeed");

    for bad_root in [
        "/".to_string(),
        "/etc".to_string(),
        "/proc/self".to_string(),
        data_dir.path().to_string_lossy().to_string(),
        data_dir.path().join("backups").to_string_lossy().to_string(),
        data_dir
            .path()
            .parent()
            .unwrap()
            .to_string_lossy()
            .to_string(),
    ] {
        assert!(
            matches!(
                lib_svc.add_root_folder(valid_lib.id, &bad_root, false).await,
                Err(marquee_core::CoreError::Validation { .. })
            ),
            "expected root folder '{bad_root}' to be rejected"
        );
    }

    #[cfg(unix)]
    {
        let symlink_root = media_dir.path().join("sym_movies");
        std::os::unix::fs::symlink(&movies_root, &symlink_root).unwrap();
        assert!(matches!(
            lib_svc
                .add_root_folder(valid_lib.id, symlink_root.to_str().unwrap(), false)
                .await,
            Err(marquee_core::CoreError::Validation { .. })
        ));
    }

    // 2. Backup restore rejects unknown keys, plaintext prowlarr.api_key, >64 settings,
    //    lockout auth settings, unknown roles, wildcard CIDRs, bad chmod, and conflicting recycle_bin_path.
    let make_snapshot = |rows: serde_json::Value| {
        serde_json::to_vec(&json!({
            "schema_version": 1,
            "created_at": Utc::now(),
            "marquee_version": "2.0.0",
            "settings": rows
        }))
        .unwrap()
    };

    let cases: Vec<(&str, serde_json::Value)> = vec![
        (
            "unknown-key.json",
            json!([{ "key": "arbitrary.injected", "schema_version": 1, "value_text": "x", "encrypted": false }]),
        ),
        (
            "plaintext-prowlarr.json",
            json!([{ "key": "prowlarr.api_key", "schema_version": 1, "value_text": "plain-secret", "encrypted": false }]),
        ),
        (
            "auth-lockout.json",
            json!([{ "key": "settings.auth", "schema_version": 1, "value_text": "{\"local_auth_enabled\":false,\"session_lifetime_days\":30}", "encrypted": false }]),
        ),
        (
            "auth-unknown-role.json",
            json!([{ "key": "settings.auth", "schema_version": 1, "value_text": "{\"local_auth_enabled\":true,\"session_lifetime_days\":30,\"oidc\":{\"default_role\":\"NonExistentRole\"}}", "encrypted": false }]),
        ),
        (
            "general-wildcard-cidr.json",
            json!([{ "key": "settings.general", "schema_version": 1, "value_text": "{\"instance_name\":\"Bad\",\"trusted_proxies\":[\"0.0.0.0/0\"]}", "encrypted": false }]),
        ),
        (
            "mm-bad-chmod.json",
            json!([{ "key": "media_management", "schema_version": 1, "value_text": "{\"set_permissions\":true,\"chmod_folder\":\"4777\",\"chmod_file\":\"644\"}", "encrypted": false }]),
        ),
        (
            "mm-recycle-overlap-root.json",
            json!([{ "key": "media_management", "schema_version": 1, "value_text": serde_json::to_string(&json!({"recycle_bin_path": movies_root.to_string_lossy()})).unwrap(), "encrypted": false }]),
        ),
        (
            "mm-recycle-in-data-dir.json",
            json!([{ "key": "media_management", "schema_version": 1, "value_text": serde_json::to_string(&json!({"recycle_bin_path": data_dir.path().join("data").join("recycle").to_string_lossy()})).unwrap(), "encrypted": false }]),
        ),
    ];

    for (fname, rows) in cases {
        let payload = make_snapshot(rows);
        assert!(
            matches!(
                runtime.system.restore_backup_bytes(fname, &payload).await,
                Err(marquee_core::CoreError::Validation { .. })
            ),
            "expected backup '{fname}' to be rejected"
        );
    }

    // Over 64 settings rejected
    let too_many: Vec<serde_json::Value> = (0..65)
        .map(|i| json!({ "key": format!("settings.k{i}"), "schema_version": 1, "value_text": "{}", "encrypted": false }))
        .collect();
    let too_many_payload = make_snapshot(serde_json::Value::Array(too_many));
    assert!(matches!(
        runtime
            .system
            .restore_backup_bytes("too-many.json", &too_many_payload)
            .await,
        Err(marquee_core::CoreError::Validation { .. })
    ));
}

#[tokio::test]
async fn wave_1b_security_secrets_encryption_data_dir_and_iam_anti_escalation() {
    use marquee_core::{
        AuditContext, AutomationSettings, CreateUserInput, PermissionOverrideInput,
        SaveDownloadClientInput, SaveIndexerInput, SaveMediaServerInput,
        SaveNotificationChannelInput, SaveRemotePathMappingInput, SaveRoleInput, SetupRequest,
        UpdateAuthSettingsInput, UpdateAutomationSettingsInput, UpdateUserInput,
    };
    use marquee_db::entities::{indexers, notification_channels};
    use marquee_domain::{
        DownloadClientType, FreeleechMode, IndexerProtocol, MediaServerType,
        NotificationChannelType, PermissionEffect,
    };
    use sea_orm::EntityTrait;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let (runtime, data_dir) = boot_runtime().await;
    let (admin, _) = runtime
        .auth
        .initial_setup(
            SetupRequest {
                username: "admin".to_string(),
                email: Some("admin@example.com".to_string()),
                password: "StrongPassword123!".to_string(),
            },
            None,
            None,
        )
        .await
        .unwrap();

    // 1. Audit 01 #3: AcquisitionService::with_data_dir rejects root, system dirs, symlinks, and data_dir overlaps.
    let acq = runtime
        .acquisition
        .clone()
        .with_data_dir(data_dir.path().to_path_buf());
    let outside_tmp = tempfile::tempdir().unwrap();
    let ok_watch = outside_tmp.path().join("watch");
    std::fs::create_dir_all(&ok_watch).unwrap();

    for bad_path in [
        "/".to_string(),
        "C:\\".to_string(),
        "/etc".to_string(),
        "/proc/self".to_string(),
        data_dir.path().to_string_lossy().to_string(),
        data_dir.path().join("sub").to_string_lossy().to_string(),
        data_dir
            .path()
            .parent()
            .unwrap()
            .to_string_lossy()
            .to_string(),
    ] {
        assert!(
            matches!(
                acq.create_download_client(SaveDownloadClientInput {
                    name: "Bad BH".to_string(),
                    client_type: DownloadClientType::TorrentBlackhole,
                    base_url: bad_path.clone(),
                    username: None,
                    secret: None,
                    category_movies: None,
                    category_tv: None,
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
                .await,
                Err(marquee_core::CoreError::Validation { .. })
            ),
            "blackhole must reject {bad_path}"
        );
        assert!(
            matches!(
                acq.create_remote_path_mapping(SaveRemotePathMappingInput {
                    host: "seedbox".to_string(),
                    remote_path: "/downloads".to_string(),
                    local_path: bad_path.clone(),
                })
                .await,
                Err(marquee_core::CoreError::Validation { .. })
            ),
            "RPM local_path must reject {bad_path}"
        );
    }

    // 2. Audit 04 #1: Two-step same_url_origin secret exfiltration blocked in auth & automation settings.
    let mut auth_cfg = runtime.settings.get_auth().await.unwrap().settings;
    auth_cfg.oidc.issuer_url = "https://idp.trusted.example".to_string();
    auth_cfg.oidc.client_id = "marquee-client".to_string();
    let saved_auth = runtime
        .settings
        .update_auth(UpdateAuthSettingsInput {
            settings: auth_cfg.clone(),
            oidc_client_secret: Some("oidc-super-secret".to_string()),
        })
        .await
        .unwrap();
    assert!(saved_auth.has_oidc_client_secret);

    // Step 1: clearing issuer_url while omitting secret MUST clear the stored secret automatically.
    let mut cleared_issuer_cfg = auth_cfg.clone();
    cleared_issuer_cfg.oidc.issuer_url = String::new();
    let after_clear = runtime
        .settings
        .update_auth(UpdateAuthSettingsInput {
            settings: cleared_issuer_cfg,
            oidc_client_secret: None,
        })
        .await
        .unwrap();
    assert!(!after_clear.has_oidc_client_secret);
    assert!(
        runtime
            .settings
            .get_auth_secrets()
            .await
            .unwrap()
            .oidc_client_secret
            .is_none()
    );

    // Also setting a secret with empty issuer_url then setting issuer_url without secret MUST fail.
    let mut no_issuer = auth_cfg.clone();
    no_issuer.oidc.issuer_url = String::new();
    runtime
        .settings
        .update_auth(UpdateAuthSettingsInput {
            settings: no_issuer,
            oidc_client_secret: Some("orphan-secret".to_string()),
        })
        .await
        .unwrap();
    let mut evil_issuer = auth_cfg.clone();
    evil_issuer.oidc.issuer_url = "https://attacker.example".to_string();
    assert!(matches!(
        runtime
            .settings
            .update_auth(UpdateAuthSettingsInput {
                settings: evil_issuer,
                oidc_client_secret: None,
            })
            .await,
        Err(marquee_core::CoreError::Validation { field: Some(ref f), .. }) if f == "oidc_client_secret"
    ));

    // Automation cross_seed_webhook_url two-step check.
    let auto = AutomationSettings {
        cross_seed_webhook_url: Some("http://127.0.0.1:2468/api/webhook".to_string()),
        ..Default::default()
    };
    let saved_auto = runtime
        .settings
        .update_automation_with_secrets(UpdateAutomationSettingsInput {
            settings: auto.clone(),
            cross_seed_api_key: Some("cs-secret-1".to_string()),
        })
        .await
        .unwrap();
    assert!(saved_auto.has_cross_seed_api_key);

    let mut cleared_auto = auto.clone();
    cleared_auto.cross_seed_webhook_url = None;
    let after_clear_auto = runtime
        .settings
        .update_automation_with_secrets(UpdateAutomationSettingsInput {
            settings: cleared_auto,
            cross_seed_api_key: None,
        })
        .await
        .unwrap();
    assert!(!after_clear_auto.has_cross_seed_api_key);

    // 3. DELTA-2: Cross-type and TLS downgrade guards on MediaServerService & NotificationService.
    let ms = runtime
        .media_servers
        .create(
            SaveMediaServerInput {
                name: "Plex Guard".to_string(),
                server_type: MediaServerType::Plex,
                base_url: "https://plex.local:32400".to_string(),
                api_token: Some("plex-tok-secret".to_string()),
                plex_discovery_token: None,
                plex_machine_id: None,
                allow_insecure_tls: false,
                enabled: false,
                notify_on_import: true,
                notify_on_upgrade: true,
                notify_on_rename: true,
                notify_on_delete: true,
                path_mappings: vec![],
            },
            None,
        )
        .await
        .unwrap();

    // Cross-type update without re-entering token must fail.
    assert!(matches!(
        runtime
            .media_servers
            .update(
                ms.id,
                SaveMediaServerInput {
                    name: "Plex Guard".to_string(),
                    server_type: MediaServerType::Jellyfin,
                    base_url: "https://plex.local:32400".to_string(),
                    api_token: None,
                    plex_discovery_token: None,
                    plex_machine_id: None,
                    allow_insecure_tls: false,
                    enabled: false,
                    notify_on_import: true,
                    notify_on_upgrade: true,
                    notify_on_rename: true,
                    notify_on_delete: true,
                    path_mappings: vec![],
                },
                None,
            )
            .await,
        Err(marquee_core::CoreError::Validation { field: Some(ref f), .. }) if f == "api_token"
    ));

    // TLS downgrade in test_unsaved without re-entering token must fail.
    assert!(matches!(
        runtime
            .media_servers
            .test_unsaved(
                SaveMediaServerInput {
                    name: "Plex Guard".to_string(),
                    server_type: MediaServerType::Plex,
                    base_url: "https://plex.local:32400".to_string(),
                    api_token: None,
                    plex_discovery_token: None,
                    plex_machine_id: None,
                    allow_insecure_tls: true,
                    enabled: false,
                    notify_on_import: true,
                    notify_on_upgrade: true,
                    notify_on_rename: true,
                    notify_on_delete: true,
                    path_mappings: vec![],
                },
                Some(ms.id),
                None,
            )
            .await,
        Err(marquee_core::CoreError::Validation { field: Some(ref f), .. }) if f == "api_token"
    ));

    // 4. Audit 04 #2: Encrypt & redact TorrentRss base_url, additional_params, and Slack webhook config.url.
    let rss_srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/rss"))
        .and(query_param("passkey", "tracker-secret-999"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<rss><channel><item><title>Movie.2025.1080p</title><link>https://ex/1.torrent</link></item></channel></rss>"#,
        ))
        .expect(2)
        .mount(&rss_srv)
        .await;

    let rss_url_raw = format!("{}/rss?passkey=tracker-secret-999&freeleech=1", rss_srv.uri());
    let created_rss = acq
        .create_indexer(SaveIndexerInput {
            name: "Private RSS".to_string(),
            protocol: IndexerProtocol::TorrentRss,
            base_url: rss_url_raw.clone(),
            api_key: None,
            categories: vec![],
            enabled: true,
            enable_rss: true,
            enable_interactive_search: false,
            enable_automatic_search: false,
            priority: 10,
            rate_limit_per_min: 60,
            minimum_seeders: 0,
            use_proxy: false,
            download_client_id: None,
            api_path: None,
            additional_params: Some("passkey=param-secret-777&freeleech=1".to_string()),
            retention_days: None,
            allow_insecure_tls: false,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            season_pack_seed_time_mins: None,
            freeleech_mode: FreeleechMode::None,
            skip_stalled_strikes: false,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    // View redacts both base_url and additional_params.
    assert!(!created_rss.base_url.contains("tracker-secret-999"));
    assert!(created_rss.base_url.contains("passkey=REDACTED"));
    assert_eq!(
        created_rss.additional_params.as_deref(),
        Some("passkey=REDACTED&freeleech=1")
    );

    // Raw DB row stores both encrypted with `enc:` prefix.
    let raw_idx = indexers::Entity::find_by_id(created_rss.id.as_i64())
        .one(runtime.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert!(raw_idx.base_url.starts_with("enc:"));
    assert!(!raw_idx.base_url.contains("tracker-secret-999"));
    assert!(
        raw_idx
            .additional_params
            .as_deref()
            .is_some_and(|s| s.starts_with("enc:") && !s.contains("param-secret-777"))
    );

    // Updating with the redacted URL & additional_params on same origin preserves the real secrets!
    let updated_rss = acq
        .update_indexer(
            created_rss.id,
            SaveIndexerInput {
                name: "Private RSS Renamed".to_string(),
                protocol: IndexerProtocol::TorrentRss,
                base_url: created_rss.base_url.clone(),
                api_key: None,
                categories: vec![],
                enabled: true,
                enable_rss: true,
                enable_interactive_search: false,
                enable_automatic_search: false,
                priority: 5,
                rate_limit_per_min: 60,
                minimum_seeders: 0,
                use_proxy: false,
                download_client_id: None,
                api_path: None,
                additional_params: created_rss.additional_params.clone(),
                retention_days: None,
                allow_insecure_tls: false,
                seed_ratio_limit: None,
                seed_time_limit_mins: None,
                season_pack_seed_time_mins: None,
                freeleech_mode: FreeleechMode::None,
                skip_stalled_strikes: false,
                tag_ids: vec![],
            },
        )
        .await
        .unwrap();
    assert!(updated_rss.base_url.contains("passkey=REDACTED"));

    // Live test_indexer & test_indexer_config with redacted URL both send the real decrypted passkey.
    acq.test_indexer(created_rss.id).await.unwrap();
    acq.test_indexer_config(
        Some(created_rss.id),
        IndexerProtocol::TorrentRss,
        &updated_rss.base_url,
        None,
        None,
        false,
        updated_rss.additional_params.clone(),
        None,
    )
    .await
    .unwrap();

    // Notification channel with secret webhook URL is encrypted in DB, redacted in view, and guarded on type/TLS change.
    let hook_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/services/T11111/B22222/super-slack-secret"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&hook_srv)
        .await;
    let slack_url = format!("{}/services/T11111/B22222/super-slack-secret", hook_srv.uri());
    let notif = runtime
        .notifications
        .create(SaveNotificationChannelInput {
            name: "Slack Secret Hook".to_string(),
            channel_type: NotificationChannelType::Webhook,
            enabled: true,
            allow_insecure_tls: false,
            on_grab: true,
            on_import: true,
            on_upgrade: true,
            on_rename: false,
            on_delete: false,
            on_download_failed: true,
            on_health_issue: true,
            config: ChannelPublicConfig {
                url: Some(slack_url),
                ..Default::default()
            },
            secrets: None,
        })
        .await
        .unwrap();
    assert!(
        notif
            .config
            .url
            .as_deref()
            .is_some_and(|u| u.ends_with("/services/T11111/B22222/REDACTED"))
    );
    let raw_notif = notification_channels::Entity::find_by_id(notif.id.as_i64())
        .one(runtime.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert!(raw_notif.config_json.contains("\"enc:"));
    assert!(!raw_notif.config_json.contains("super-slack-secret"));

    // Cross-type change or TLS downgrade while submitting the redacted secret URL must be rejected.
    assert!(matches!(
        runtime
            .notifications
            .update(
                notif.id,
                SaveNotificationChannelInput {
                    name: "Slack Secret Hook".to_string(),
                    channel_type: NotificationChannelType::Ntfy,
                    enabled: true,
                    allow_insecure_tls: false,
                    on_grab: true,
                    on_import: true,
                    on_upgrade: true,
                    on_rename: false,
                    on_delete: false,
                    on_download_failed: true,
                    on_health_issue: true,
                    config: notif.config.clone(),
                    secrets: None,
                },
            )
            .await,
        Err(marquee_core::CoreError::Validation { field: Some(ref f), .. }) if f == "secrets"
    ));
    assert!(matches!(
        runtime
            .notifications
            .test_unsaved(
                SaveNotificationChannelInput {
                    name: "Slack Secret Hook".to_string(),
                    channel_type: NotificationChannelType::Webhook,
                    enabled: true,
                    allow_insecure_tls: true,
                    on_grab: true,
                    on_import: true,
                    on_upgrade: true,
                    on_rename: false,
                    on_delete: false,
                    on_download_failed: true,
                    on_health_issue: true,
                    config: notif.config.clone(),
                    secrets: None,
                },
                Some(notif.id),
            )
            .await,
        Err(marquee_core::CoreError::Validation { field: Some(ref f), .. }) if f == "secrets"
    ));

    // Same-origin test_unsaved with the redacted URL preserves and delivers to the real URL.
    runtime
        .notifications
        .test_unsaved(
            SaveNotificationChannelInput {
                name: "Slack Secret Hook".to_string(),
                channel_type: NotificationChannelType::Webhook,
                enabled: true,
                allow_insecure_tls: false,
                on_grab: true,
                on_import: true,
                on_upgrade: true,
                on_rename: false,
                on_delete: false,
                on_download_failed: true,
                on_health_issue: true,
                config: notif.config.clone(),
                secrets: None,
            },
            Some(notif.id),
        )
        .await
        .unwrap();

    // 5. Audit 02 #3: Delegated system.users anti-escalation checks.
    let roles = runtime.iam.list_roles().await.unwrap();
    let admin_role_id = roles.iter().find(|r| r.name == "Admin").unwrap().id;
    let viewer_role_id = roles.iter().find(|r| r.name == "Viewer").unwrap().id;

    let user_mgr_role = runtime
        .iam
        .create_role(
            SaveRoleInput {
                name: "UserAdminDelegated".to_string(),
                description: Some("Delegated user manager".to_string()),
                permissions: vec!["system.users".to_string(), "library.view".to_string()],
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let delegated = runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "delegated_mgr".to_string(),
                email: None,
                password: Some("DelegatedPass123!".to_string()),
                role_ids: vec![user_mgr_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();

    // Delegated user CANNOT assign Admin role when creating a user.
    assert!(matches!(
        runtime
            .iam
            .create_user(
                CreateUserInput {
                    username: "escalated_admin".to_string(),
                    email: None,
                    password: Some("EscPass123!".to_string()),
                    role_ids: vec![admin_role_id],
                    disabled: false,
                },
                Some(delegated.id),
                AuditContext::default(),
            )
            .await,
        Err(marquee_core::CoreError::Forbidden(_))
    ));

    // Delegated user CANNOT create a role with system.settings.
    assert!(matches!(
        runtime
            .iam
            .create_role(
                SaveRoleInput {
                    name: "SneakyAdmin".to_string(),
                    description: None,
                    permissions: vec!["system.settings".to_string()],
                },
                Some(delegated.id),
                AuditContext::default(),
            )
            .await,
        Err(marquee_core::CoreError::Forbidden(_))
    ));

    // Delegated user CANNOT modify, reset password of, override, or delete the Admin user.
    assert!(matches!(
        runtime
            .iam
            .update_user(
                admin.user_id,
                UpdateUserInput {
                    username: None,
                    email: None,
                    password: Some("HijackedPass123!".to_string()),
                    role_ids: None,
                    disabled: None,
                },
                Some(delegated.id),
                AuditContext::default(),
            )
            .await,
        Err(marquee_core::CoreError::Forbidden(_))
    ));
    assert!(matches!(
        runtime
            .iam
            .delete_user(admin.user_id, Some(delegated.id), AuditContext::default())
            .await,
        Err(marquee_core::CoreError::Forbidden(_))
    ));
    assert!(matches!(
        runtime
            .iam
            .set_user_permission_overrides(
                admin.user_id,
                vec![],
                Some(delegated.id),
                AuditContext::default(),
            )
            .await,
        Err(marquee_core::CoreError::Forbidden(_))
    ));

    // Delegated user CAN create a Viewer user (subset of its permissions: wait — Viewer has calendar.view
    // which delegated does NOT hold! So Viewer must also be rejected, while a role with only library.view succeeds!).
    assert!(matches!(
        runtime
            .iam
            .create_user(
                CreateUserInput {
                    username: "viewer_attempt".to_string(),
                    email: None,
                    password: Some("ViewerPass123!".to_string()),
                    role_ids: vec![viewer_role_id],
                    disabled: false,
                },
                Some(delegated.id),
                AuditContext::default(),
            )
            .await,
        Err(marquee_core::CoreError::Forbidden(_))
    ));

    let lib_only_role = runtime
        .iam
        .create_role(
            SaveRoleInput {
                name: "LibViewerOnly".to_string(),
                description: None,
                permissions: vec!["library.view".to_string()],
            },
            Some(delegated.id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let lower_user = runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "lower_user".to_string(),
                email: None,
                password: Some("LowerPass123!".to_string()),
                role_ids: vec![lib_only_role.id],
                disabled: false,
            },
            Some(delegated.id),
            AuditContext::default(),
        )
        .await
        .unwrap();

    // Delegated user CANNOT grant system.settings override to lower_user.
    assert!(matches!(
        runtime
            .iam
            .set_user_permission_overrides(
                lower_user.id,
                vec![PermissionOverrideInput {
                    permission: "system.settings".to_string(),
                    effect: PermissionEffect::Grant,
                }],
                Some(delegated.id),
                AuditContext::default(),
            )
            .await,
        Err(marquee_core::CoreError::Forbidden(_))
    ));

    // Delegated user CAN delete lower_user and lib_only_role.
    runtime
        .iam
        .delete_user(lower_user.id, Some(delegated.id), AuditContext::default())
        .await
        .unwrap();
    runtime
        .iam
        .delete_role(
            lib_only_role.id,
            Some(delegated.id),
            AuditContext::default(),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn browse_has_versions_filter() {
    let (runtime, dir) = boot_runtime().await;
    let root_hd = dir.path().join("movies-hd");
    let root_4k = dir.path().join("movies-4k");
    std::fs::create_dir_all(&root_hd).unwrap();
    std::fs::create_dir_all(&root_4k).unwrap();

    let lib_hd = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "Movies HD".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            root_folders: vec![root_hd.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .expect("create HD library");

    let lib_4k = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "Movies 4K".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            root_folders: vec![root_4k.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .expect("create 4K library");

    // 1. Movie with 2 versions in the same library
    let dune = runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Dune".to_string(),
            year: Some(2021),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(155),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "438631".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .expect("upsert Dune");

    for (label, folder) in [("1080p", "Dune (2021) - 1080p"), ("4K", "Dune (2021) - 4K")] {
        runtime
            .targets
            .create_target(CreateVersionTargetInput {
                media_item_id: dune.id,
                library_id: lib_hd.id,
                root_folder_id: lib_hd.root_folders[0].id,
                label: label.to_string(),
                folder_path: folder.to_string(),
                quality_profile_id: None,
                monitored: true,
                monitor_preset: MonitorPreset::All,
                edition: None,
                preferred_language: None,
                minimum_availability: MinimumAvailability::Released,
                use_season_folders: false,
                source_kind: SourceKind::Manual,
                tag_ids: vec![],
                inherit_library_defaults: false,
            })
            .await
            .expect("create Dune version");
    }

    // 2. Movie with 2 versions across 2 different libraries
    let arrival = runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Arrival".to_string(),
            year: Some(2016),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(116),
            content_rating: Some("PG-13".to_string()),
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "329865".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .expect("upsert Arrival");

    runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: arrival.id,
            library_id: lib_hd.id,
            root_folder_id: lib_hd.root_folders[0].id,
            label: "Movies HD".to_string(),
            folder_path: "Arrival (2016)".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
        })
        .await
        .expect("create Arrival HD");

    runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: arrival.id,
            library_id: lib_4k.id,
            root_folder_id: lib_4k.root_folders[0].id,
            label: "Movies 4K".to_string(),
            folder_path: "Arrival (2016)".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
        })
        .await
        .expect("create Arrival 4K");

    // 3. Single-version movie
    let ex_machina = runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Ex Machina".to_string(),
            year: Some(2014),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(108),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "264660".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .expect("upsert Ex Machina");

    runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: ex_machina.id,
            library_id: lib_hd.id,
            root_folder_id: lib_hd.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Ex Machina (2014)".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
        })
        .await
        .expect("create Ex Machina");

    // Unfiltered returns all 5 version targets
    let all = runtime
        .read_models
        .browse(LibraryBrowseQuery::default())
        .await
        .expect("browse all");
    assert_eq!(all.total, 5);

    // has_versions = true returns only targets belonging to multi-version titles (Dune x2 + Arrival x2)
    let multi = runtime
        .read_models
        .browse(LibraryBrowseQuery {
            has_versions: Some(true),
            ..Default::default()
        })
        .await
        .expect("browse has_versions=true");
    assert_eq!(multi.total, 4);
    assert!(multi.items.iter().all(|c| c.title != "Ex Machina"));

    // has_versions = false returns only single-version titles (Ex Machina)
    let single = runtime
        .read_models
        .browse(LibraryBrowseQuery {
            has_versions: Some(false),
            ..Default::default()
        })
        .await
        .expect("browse has_versions=false");
    assert_eq!(single.total, 1);
    assert_eq!(single.items[0].title, "Ex Machina");

    // Scoped to HD library with has_versions = true still includes Arrival (its sibling lives in 4K)
    let hd_multi = runtime
        .read_models
        .browse(LibraryBrowseQuery {
            library_id: Some(lib_hd.id),
            has_versions: Some(true),
            ..Default::default()
        })
        .await
        .expect("browse HD has_versions=true");
    assert_eq!(hd_multi.total, 3);
    assert!(hd_multi.items.iter().any(|c| c.title == "Arrival"));
    assert!(hd_multi.items.iter().all(|c| c.title != "Ex Machina"));

    // Label filter (case-insensitive) + disjunctive labels facet
    let label_4k = runtime
        .read_models
        .browse(LibraryBrowseQuery {
            label: Some("4k".to_string()),
            include_facets: true,
            ..Default::default()
        })
        .await
        .expect("browse label=4k");
    assert_eq!(label_4k.total, 1);
    assert_eq!(label_4k.items[0].title, "Dune");
    assert_eq!(label_4k.items[0].label, "4K");
    let label_facets = &label_4k.facets.as_ref().unwrap().labels;
    assert!(label_facets.iter().any(|b| b.value == "4K" && b.count == 1));
    assert!(label_facets.iter().any(|b| b.value == "1080p" && b.count == 1));
    assert!(label_facets.iter().any(|b| b.value == "Default" && b.count == 1));

    // Bulk edit version label: succeeds for distinct titles, rejects duplicate (library, media_item, label)
    let ex_id = single.items[0].version_target_id;
    let arrival_hd_id = hd_multi
        .items
        .iter()
        .find(|c| c.title == "Arrival")
        .unwrap()
        .version_target_id;
    let dune_ids: Vec<_> = hd_multi
        .items
        .iter()
        .filter(|c| c.title == "Dune")
        .map(|c| c.version_target_id)
        .collect();
    assert_eq!(dune_ids.len(), 2);

    // Updating Ex Machina + Arrival HD to "1080p" succeeds
    let updated = runtime
        .targets
        .bulk_update_targets(marquee_core::BulkUpdateTargetsInput {
            target_ids: vec![ex_id, arrival_hd_id],
            label: Some("1080p".to_string()),
            ..Default::default()
        })
        .await
        .expect("bulk update version label");
    assert_eq!(updated.len(), 2);
    assert!(updated.iter().all(|t| t.label == "1080p"));

    // Updating both Dune versions in the same library to the same label returns Conflict
    let intra_err = runtime
        .targets
        .bulk_update_targets(marquee_core::BulkUpdateTargetsInput {
            target_ids: dune_ids.clone(),
            label: Some("IMAX".to_string()),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(matches!(intra_err, marquee_core::CoreError::Conflict(_)));

    // Updating one Dune version ("1080p") to match its sibling's label ("4K") returns Conflict
    let dune_1080_id = all
        .items
        .iter()
        .find(|c| c.title == "Dune" && c.label == "1080p")
        .unwrap()
        .version_target_id;
    let sibling_err = runtime
        .targets
        .bulk_update_targets(marquee_core::BulkUpdateTargetsInput {
            target_ids: vec![dune_1080_id],
            label: Some("4K".to_string()),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(matches!(sibling_err, marquee_core::CoreError::Conflict(_)));

    // Rating sync + sort_by = Rating (COALESCE(imdb_rating, tmdb_rating) with NULLS LAST)
    let mut imdb_map = std::collections::HashMap::new();
    imdb_map.insert("tt1160419".to_string(), (8.0_f64, 850_000_i32));
    imdb_map.insert("tt2543164".to_string(), (7.9_f64, 780_000_i32));
    // Link IMDb IDs to Dune and Arrival (leave Ex Machina unrated)
    use sea_orm::Set;
    runtime
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                use sea_orm::ActiveModelTrait;
                for (mid, imdb_id) in [(dune.id.as_i64(), "tt1160419"), (arrival.id.as_i64(), "tt2543164")] {
                    marquee_db::entities::media_external_ids::ActiveModel {
                        media_item_id: Set(mid),
                        provider: Set("imdb".to_string()),
                        external_id: Set(imdb_id.to_string()),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                }
                Ok::<_, marquee_core::CoreError>(())
            })
        })
        .await
        .expect("insert imdb external ids");

    let (imdb_targets, has_unrated) = runtime
        .catalog
        .list_imdb_rating_targets()
        .await
        .expect("list imdb targets");
    assert!(has_unrated);
    assert!(imdb_targets.contains("tt1160419"));
    assert!(imdb_targets.contains("tt2543164"));

    let updated_ratings = runtime
        .catalog
        .apply_imdb_ratings(&imdb_map)
        .await
        .expect("apply imdb ratings");
    assert_eq!(updated_ratings, 2);

    let (_, has_unrated_after) = runtime
        .catalog
        .list_imdb_rating_targets()
        .await
        .expect("list imdb targets after");
    assert!(!has_unrated_after);

    let rated_desc = runtime
        .read_models
        .browse(LibraryBrowseQuery {
            library_id: Some(lib_hd.id),
            sort_by: BrowseSortField::Rating,
            sort_dir: SortDirection::Desc,
            ..Default::default()
        })
        .await
        .expect("browse rating desc");
    // Dune (8.0) x2, Arrival (7.9), Ex Machina (None, NULLS LAST)
    assert_eq!(rated_desc.items[0].title, "Dune");
    assert_eq!(rated_desc.items[0].imdb_rating, Some(8.0));
    assert_eq!(rated_desc.items[2].title, "Arrival");
    assert_eq!(rated_desc.items[2].imdb_rating, Some(7.9));
    assert_eq!(rated_desc.items.last().unwrap().title, "Ex Machina");
    assert_eq!(rated_desc.items.last().unwrap().imdb_rating, None);

    let rated_asc = runtime
        .read_models
        .browse(LibraryBrowseQuery {
            library_id: Some(lib_hd.id),
            sort_by: BrowseSortField::Rating,
            sort_dir: SortDirection::Asc,
            ..Default::default()
        })
        .await
        .expect("browse rating asc");
    // Arrival (7.9) first, then Dune (8.0), Ex Machina still NULLS LAST
    assert_eq!(rated_asc.items[0].title, "Arrival");
    assert_eq!(rated_asc.items.last().unwrap().title, "Ex Machina");
}

#[tokio::test]
async fn default_library_per_media_type_lifecycle() {
    let (runtime, _dir) = boot_runtime().await;

    // 1. First movie library auto-becomes default even when is_default = false
    let movies = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: false,
            enabled: true,
            is_default: false,
            root_folders: vec![],
            default_tag_ids: vec![],
        })
        .await
        .expect("create Movies");
    assert!(movies.is_default);

    // 2. Second movie library (alphabetically earlier) does NOT hijack default
    let movies_4k = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "4K Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: false,
            enabled: true,
            is_default: false,
            root_folders: vec![],
            default_tag_ids: vec![],
        })
        .await
        .expect("create 4K Movies");
    assert!(!movies_4k.is_default);

    // 3. Series library has its own independent default
    let series = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "TV Series".to_string(),
            media_type: MediaType::Series,
            default_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: false,
            enabled: true,
            is_default: false,
            root_folders: vec![],
            default_tag_ids: vec![],
        })
        .await
        .expect("create TV Series");
    assert!(series.is_default);
    assert!(runtime.libraries.get(movies.id).await.unwrap().is_default);

    // 4. Promoting 4K Movies atomically demotes Movies
    let promoted = runtime
        .libraries
        .update(
            movies_4k.id,
            marquee_core::UpdateLibraryInput {
                is_default: Some(true),
                ..Default::default()
            },
        )
        .await
        .expect("promote 4K Movies");
    assert!(promoted.is_default);
    assert!(!runtime.libraries.get(movies.id).await.unwrap().is_default);

    // 5. Disabling the default library promotes the remaining enabled movie library
    let disabled = runtime
        .libraries
        .update(
            movies_4k.id,
            marquee_core::UpdateLibraryInput {
                enabled: Some(false),
                ..Default::default()
            },
        )
        .await
        .expect("disable 4K Movies");
    assert!(!disabled.is_default);
    assert!(runtime.libraries.get(movies.id).await.unwrap().is_default);

    // 6. Setting is_default = true on a disabled library is rejected
    let err = runtime
        .libraries
        .update(
            movies_4k.id,
            marquee_core::UpdateLibraryInput {
                is_default: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, marquee_core::CoreError::Validation { .. }));

    // 7. Re-enable 4K Movies, then delete Movies -> 4K Movies auto-promoted
    runtime
        .libraries
        .update(
            movies_4k.id,
            marquee_core::UpdateLibraryInput {
                enabled: Some(true),
                ..Default::default()
            },
        )
        .await
        .expect("re-enable 4K Movies");
    assert!(!runtime.libraries.get(movies_4k.id).await.unwrap().is_default);

    runtime.libraries.delete(movies.id).await.expect("delete Movies");
    assert!(runtime.libraries.get(movies_4k.id).await.unwrap().is_default);
}
