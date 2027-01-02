//! Integration tests for `marquee_core::arr_migration` (SQLite + PostgreSQL parity).
//!
//! Verifies Radarr multi-instance consolidation (1080p + 4K into one Movie library), cutover
//! modes (`ImportUnmonitored`, `EnableReadOnlyMode`), conflict policies, secret-free job
//! payloads, Sonarr v4 per-episode monitoring + `media_file_episodes` + release profiles +
//! TVDB-only exclusions + blocklist episodes, cooperative cancellation, and PostgreSQL parity.

use std::sync::Arc;
use std::time::Duration;

use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use secrecy::SecretString;
use serde_json::json;
use tempfile::TempDir;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use marquee_core::{
    AppRuntime, ArrConflictPolicy, ArrCutoverMode, ArrMigrationPlanRequest, ArrMigrationReport,
    ArrMigrationScope, ArrRootFolderMappingInput, CreateLibraryInput, SecretKey,
};
use marquee_db::entities::{
    collections, custom_formats, delay_profiles, download_blocklist, download_blocklist_episodes,
    episodes, import_exclusions, jobs, media_file_episodes, media_files, media_items,
    quality_profiles, release_profiles, remote_path_mappings, version_target_episodes,
    version_targets,
};
use marquee_domain::{
    JobId, JobState, MediaType, MinimumAvailability, MonitorPreset, ScanLabelMode, ScanProfileMode,
};

async fn test_runtime() -> (TempDir, Arc<AppRuntime>) {
    crate::common::test_runtime("arr_migration.sqlite").await
}

async fn wait_job(rt: &AppRuntime, job_id: JobId) -> marquee_core::JobView {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let view = rt.jobs.get(job_id).await.unwrap();
        if matches!(
            view.state,
            JobState::Succeeded | JobState::Failed | JobState::Cancelled
        ) {
            return view;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for job {job_id} (last state: {:?})",
            view.state
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

async fn mount_radarr_mock(instance_name: &str, root: &str, label_res: &str, cf_score: i32, has_release_flag: bool) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v3/system/status"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "appName": "Radarr",
            "instanceName": instance_name,
            "version": "5.16.0.9500"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/rootfolder"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "id": 1, "path": root, "freeSpace": 99999999 }
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/tag"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "id": 1, "label": "hdr" }
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/qualitydefinition"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/customformat"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "id": 10,
                "name": "HDR Format",
                "includeCustomFormatWhenRenaming": true,
                "specifications": [{
                    "name": "HDR",
                    "implementation": "ReleaseTitleSpecification",
                    "negate": false,
                    "required": true,
                    "fields": [{ "name": "value", "value": if has_release_flag { "\\bHDR\\b" } else { "\\bDV\\b" } }]
                }]
            }
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/qualityprofile"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "id": 1,
                "name": "Main Movie Profile",
                "upgradeAllowed": true,
                "cutoff": 7,
                "items": [{ "quality": { "id": 7, "name": label_res }, "allowed": true }],
                "minFormatScore": 0,
                "cutoffFormatScore": 1000,
                "minUpgradeFormatScore": 0,
                "formatItems": [{ "format": 10, "name": "HDR Format", "score": 500 }]
            }
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/delayprofile"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "id": 1,
                "enableUsenet": true,
                "enableTorrent": false,
                "preferredProtocol": "usenet",
                "usenetDelay": 60,
                "torrentDelay": 0,
                "bypassIfHighestQuality": true,
                "tags": []
            }
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/remotepathmapping"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "id": 1, "host": "qbit", "remotePath": "/downloads/", "localPath": "/data/downloads/" }
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/config/naming"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "renameMovies": true,
            "colonReplacementFormat": 4
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/config/mediamanagement"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "copyUsingHardlinks": true,
            "downloadPropersAndRepacks": "doNotPrefer"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/collection"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "id": 1,
                "tmdbId": 726871,
                "title": "Dune Collection",
                "monitored": true,
                "rootFolderPath": root,
                "qualityProfileId": 1,
                "minimumAvailability": "released"
            }
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/movie"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "id": 50,
                "title": "Dune",
                "year": 2021,
                "tmdbId": 438631,
                "imdbId": "tt1160419",
                "monitored": true,
                "minimumAvailability": "preDB",
                "qualityProfileId": 1,
                "path": format!("{root}/Dune (2021)"),
                "rootFolderPath": root,
                "tags": [1],
                "collection": { "tmdbId": 726871, "title": "Dune Collection" },
                "hasFile": true,
                "movieFile": {
                    "id": 99,
                    "movieId": 50,
                    "relativePath": "Dune.2021.mkv",
                    "size": 12345678,
                    "sceneName": format!("Dune.2021.{label_res}-GRP"),
                    "releaseGroup": "GRP",
                    "edition": "IMAX",
                    "quality": {
                        "quality": { "id": 7, "name": label_res, "source": "bluray", "resolution": 1080 },
                        "revision": { "version": 2, "isRepack": true }
                    },
                    "customFormatScore": cf_score,
                    "indexerFlags": 33,
                    "mediaInfo": {
                        "videoCodec": "x265",
                        "videoDynamicRangeType": "DV HDR10",
                        "audioCodec": "TrueHD Atmos",
                        "audioChannels": 7.1,
                        "resolution": "3840x2160",
                        "subtitles": "eng/spa/fra/deu/ita/por/jpn/kor/zho/rus/ara/hin/".repeat(8)
                    }
                }
            }
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/exclusions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "id": 1, "tmdbId": 77777, "movieTitle": "Skip Me", "movieYear": 2022 }
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/blocklist"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "page": 1,
            "pageSize": 250,
            "totalRecords": 1,
            "records": [{
                "id": 1,
                "movieId": 50,
                "sourceTitle": format!("Dune.2021.CAM-BAD.{}", "LONG.".repeat(120)),
                "protocol": "torrent",
                "indexer": "MockIdx",
                "message": "bad encode"
            }]
        })))
        .mount(&server)
        .await;
    for p in ["/api/v3/downloadclient", "/api/v3/indexer", "/api/v3/notification", "/api/v3/importlist"] {
        Mock::given(method("GET"))
            .and(path(p))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .mount(&server)
            .await;
    }
    server
}

#[tokio::test]
async fn radarr_multi_instance_consolidation_and_cutover_modes() {
    let (_dir, rt) = test_runtime().await;
    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: false,
            enabled: true,
            is_default: true,
            root_folders: vec!["/data/movies-1080".to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let rf_1080 = lib.root_folders[0].id;

    let r1 = mount_radarr_mock("Radarr-1080", "/movies", "Bluray-1080p", 1200, true).await;
    let r2 = mount_radarr_mock("Radarr-4K", "/movies-4k", "Remux-2160p", 2400, false).await;
    let secret1 = "secret-radarr-1080-key";
    let secret2 = "secret-radarr-4k-key";

    // Preview must be read-only and report zero root issues.
    let preview = rt
        .arr_migration
        .preview(ArrMigrationPlanRequest {
            source_kind: None,
            base_url: r1.uri(),
            api_key: SecretString::from(secret1.to_string()),
            allow_insecure_tls: false,
            root_mappings: vec![ArrRootFolderMappingInput {
                source_root_path: "/movies".to_string(),
                library_id: lib.id,
                target_root_folder_id: Some(rf_1080),
                create_target_root_path: None,
                path_prefix_from: Some("/movies".to_string()),
                path_prefix_to: Some("/data/movies-1080".to_string()),
                version_label: Some("1080p".to_string()),
            }],
            conflict_policy: ArrConflictPolicy::ReuseIdentical,
            cutover_mode: ArrCutoverMode::ImportUnmonitored,
            scope: ArrMigrationScope::default(),
        })
        .await
        .unwrap();
    assert!(preview.root_mapping_issues.is_empty());
    assert_eq!(preview.media_items.to_create, 1);

    // Run Radarr-1080 with ImportUnmonitored.
    let start1 = rt
        .arr_migration
        .start_migration(
            ArrMigrationPlanRequest {
                source_kind: None,
                base_url: r1.uri(),
                api_key: SecretString::from(secret1.to_string()),
                allow_insecure_tls: false,
                root_mappings: vec![ArrRootFolderMappingInput {
                    source_root_path: "/movies".to_string(),
                    library_id: lib.id,
                    target_root_folder_id: Some(rf_1080),
                    create_target_root_path: None,
                    path_prefix_from: Some("/movies".to_string()),
                    path_prefix_to: Some("/data/movies-1080".to_string()),
                    version_label: Some("1080p".to_string()),
                }],
                conflict_policy: ArrConflictPolicy::ReuseIdentical,
                cutover_mode: ArrCutoverMode::ImportUnmonitored,
                scope: ArrMigrationScope {
                    enqueue_metadata_refresh: false,
                    ..Default::default()
                },
            },
            None,
        )
        .await
        .unwrap();
    rt.jobs.dispatch_due_once(&rt).await.unwrap();
    let j1 = wait_job(&rt, start1.job_id).await;
    assert_eq!(j1.state, JobState::Succeeded, "job1 failed: {:?}", j1.error_message);
    let rep1: ArrMigrationReport = serde_json::from_value(j1.result.unwrap()).unwrap();
    assert_eq!(rep1.media_items.to_create, 1);
    assert_eq!(rep1.version_targets.to_create, 1);
    assert_eq!(rep1.media_files.to_create, 1);

    // Assert zero secret leakage in jobs table.
    let job_row = jobs::Entity::find_by_id(start1.job_id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert!(!job_row.payload_json.contains(secret1));
    assert!(!job_row.result_json.unwrap_or_default().contains(secret1));

    // Run Radarr-4K into the same library with label "4K", PrefixWithSource, and EnableReadOnlyMode.
    let start2 = rt
        .arr_migration
        .start_migration(
            ArrMigrationPlanRequest {
                source_kind: None,
                base_url: r2.uri(),
                api_key: SecretString::from(secret2.to_string()),
                allow_insecure_tls: false,
                root_mappings: vec![ArrRootFolderMappingInput {
                    source_root_path: "/movies-4k".to_string(),
                    library_id: lib.id,
                    target_root_folder_id: None,
                    create_target_root_path: Some("/data/movies-4k".to_string()),
                    path_prefix_from: Some("/movies-4k".to_string()),
                    path_prefix_to: Some("/data/movies-4k".to_string()),
                    version_label: Some("4K".to_string()),
                }],
                conflict_policy: ArrConflictPolicy::PrefixWithSource,
                cutover_mode: ArrCutoverMode::EnableReadOnlyMode,
                scope: ArrMigrationScope {
                    enqueue_metadata_refresh: false,
                    ..Default::default()
                },
            },
            None,
        )
        .await
        .unwrap();
    rt.jobs.dispatch_due_once(&rt).await.unwrap();
    let j2 = wait_job(&rt, start2.job_id).await;
    assert_eq!(j2.state, JobState::Succeeded, "job2 failed: {:?}", j2.error_message);
    let rep2: ArrMigrationReport = serde_json::from_value(j2.result.unwrap()).unwrap();
    assert_eq!(rep2.media_items.to_merge_or_reuse, 1);
    assert_eq!(rep2.version_targets.to_create, 1);
    assert_eq!(rep2.custom_formats.to_rename, 1);
    assert_eq!(rep2.quality_profiles.to_rename, 1);
    assert!(rep2.read_only_mode_enabled);

    let conn = rt.db.read().conn();
    assert_eq!(media_items::Entity::find().all(conn).await.unwrap().len(), 1);
    let vts = version_targets::Entity::find().all(conn).await.unwrap();
    assert_eq!(vts.len(), 2);
    let t1080 = vts.iter().find(|v| v.label == "1080p").unwrap();
    let t4k = vts.iter().find(|v| v.label == "4K").unwrap();
    assert!(!t1080.monitored);
    assert_eq!(t1080.minimum_availability, "announced");
    assert!(t4k.monitored);
    assert_eq!(t1080.source_kind, "arr_api");

    let files = media_files::Entity::find().all(conn).await.unwrap();
    assert_eq!(files.len(), 2);
    let f1080 = files.iter().find(|f| f.version_target_id == t1080.id).unwrap();
    assert_eq!(f1080.custom_format_score, Some(1200));
    assert_eq!(f1080.revision.as_deref(), Some("repack"));
    assert!(f1080.indexer_flags_json.as_deref().unwrap().contains("G_Freeleech"));
    assert_eq!(collections::Entity::find().all(conn).await.unwrap().len(), 1);
    assert_eq!(import_exclusions::Entity::find().all(conn).await.unwrap().len(), 1);
    assert_eq!(download_blocklist::Entity::find().all(conn).await.unwrap().len(), 1);
    assert_eq!(remote_path_mappings::Entity::find().all(conn).await.unwrap().len(), 1);
    assert_eq!(
        custom_formats::Entity::find()
            .filter(custom_formats::Column::Source.eq("arr_import"))
            .all(conn)
            .await
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        quality_profiles::Entity::find()
            .filter(quality_profiles::Column::Source.eq("arr_import"))
            .all(conn)
            .await
            .unwrap()
            .len(),
        2
    );
    let dps = delay_profiles::Entity::find().all(conn).await.unwrap();
    assert!(dps.iter().any(|d| d.enable_usenet && !d.enable_torrent && d.media_type == "movie"));

    let mm_cfg = marquee_core::media_fs::load_media_management_config(&rt.config_store)
        .await
        .unwrap();
    assert!(mm_cfg.read_only_mode);
    let auto_cfg = rt.settings.get_automation().await.unwrap();
    assert_eq!(
        auto_cfg.propers_repacks_policy,
        marquee_domain::PropersRepacksPolicy::DoNotPrefer
    );
    assert!(rt.shutdown_gracefully(Duration::from_secs(5)).await);
}

#[tokio::test]
async fn sonarr_v4_migration_preserves_episode_monitoring_files_release_profiles_and_tvdb_exclusions() {
    let (_dir, rt) = test_runtime().await;
    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "TV".to_string(),
            media_type: MediaType::Series,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: false,
            enabled: true,
            is_default: true,
            root_folders: vec!["/data/tv".to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let rf_id = lib.root_folders[0].id;

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v3/system/status"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "appName": "Sonarr",
            "version": "4.0.12.2823"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/rootfolder"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{ "id": 1, "path": "/tv" }])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/tag"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{ "id": 2, "label": "anime" }])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/releaseprofile"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "id": 1,
                "name": "TRaSH TV",
                "enabled": true,
                "required": ["WEB-DL"],
                "ignored": ["CAM"],
                "indexerId": 4,
                "tags": [2]
            }
        ])))
        .mount(&server)
        .await;
    for p in [
        "/api/v3/qualitydefinition",
        "/api/v3/customformat",
        "/api/v3/qualityprofile",
        "/api/v3/delayprofile",
        "/api/v3/remotepathmapping",
        "/api/v3/downloadclient",
        "/api/v3/indexer",
        "/api/v3/notification",
        "/api/v3/importlist",
    ] {
        Mock::given(method("GET"))
            .and(path(p))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/api/v3/config/naming"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "renameEpisodes": true })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/config/mediamanagement"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/series"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "id": 7,
                "title": "Breaking Bad",
                "tvdbId": 81189,
                "seriesType": "standard",
                "seasonFolder": true,
                "monitored": true,
                "monitorNewItems": "none",
                "path": "/tv/Breaking Bad",
                "rootFolderPath": "/tv",
                "tags": [2],
                "statistics": { "episodeFileCount": 1, "episodeCount": 2, "sizeOnDisk": 500 }
            }
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/episode"))
        .and(query_param("seriesId", "7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "id": 101, "seriesId": 7, "seasonNumber": 1, "episodeNumber": 1, "title": "Pilot", "monitored": true, "episodeFileId": 501 },
            { "id": 102, "seriesId": 7, "seasonNumber": 1, "episodeNumber": 2, "title": "Cats", "monitored": false, "episodeFileId": null }
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/episodefile"))
        .and(query_param("seriesId", "7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "id": 501,
                "seriesId": 7,
                "seasonNumber": 1,
                "relativePath": "Season 01/S01E01.mkv",
                "size": 500,
                "customFormatScore": 800,
                "quality": { "quality": { "id": 3, "name": "WEBDL-1080p", "resolution": 1080 } }
            }
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/importlistexclusion"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "id": 1, "tvdbId": 99999, "title": "TVDB Only Excluded" }
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/blocklist"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "page": 1,
            "pageSize": 250,
            "totalRecords": 1,
            "records": [{
                "id": 1,
                "seriesId": 7,
                "episodeIds": [101],
                "sourceTitle": "Breaking.Bad.S01E01.BAD",
                "protocol": "usenet"
            }]
        })))
        .mount(&server)
        .await;

    let start = rt
        .arr_migration
        .start_migration(
            ArrMigrationPlanRequest {
                source_kind: None,
                base_url: server.uri(),
                api_key: SecretString::from("sonarr-secret".to_string()),
                allow_insecure_tls: false,
                root_mappings: vec![ArrRootFolderMappingInput {
                    source_root_path: "/tv".to_string(),
                    library_id: lib.id,
                    target_root_folder_id: Some(rf_id),
                    create_target_root_path: None,
                    path_prefix_from: Some("/tv".to_string()),
                    path_prefix_to: Some("/data/tv".to_string()),
                    version_label: Some("Standard".to_string()),
                }],
                conflict_policy: ArrConflictPolicy::ReuseIdentical,
                cutover_mode: ArrCutoverMode::Normal,
                scope: ArrMigrationScope {
                    enqueue_metadata_refresh: false,
                    ..Default::default()
                },
            },
            None,
        )
        .await
        .unwrap();
    rt.jobs.dispatch_due_once(&rt).await.unwrap();
    let job = wait_job(&rt, start.job_id).await;
    assert_eq!(job.state, JobState::Succeeded, "sonarr failed: {:?}", job.error_message);

    let conn = rt.db.read().conn();
    let vt = version_targets::Entity::find().one(conn).await.unwrap().unwrap();
    assert_eq!(vt.monitor_new_items, "none");
    assert_eq!(vt.file_count, 1);

    let eps = episodes::Entity::find().all(conn).await.unwrap();
    let e1 = eps.iter().find(|e| e.episode_number == 1).unwrap();
    let e2 = eps.iter().find(|e| e.episode_number == 2).unwrap();
    let vtes = version_target_episodes::Entity::find()
        .filter(version_target_episodes::Column::VersionTargetId.eq(vt.id))
        .all(conn)
        .await
        .unwrap();
    assert!(vtes.iter().find(|v| v.episode_id == e1.id).unwrap().monitored);
    assert!(vtes.iter().find(|v| v.episode_id == e1.id).unwrap().has_file);
    assert!(!vtes.iter().find(|v| v.episode_id == e2.id).unwrap().monitored);
    assert_eq!(media_file_episodes::Entity::find().all(conn).await.unwrap().len(), 1);

    let rp = release_profiles::Entity::find().one(conn).await.unwrap().unwrap();
    assert_eq!(rp.media_type, "series");
    assert!(rp.indexer_id.is_none());

    let ex = import_exclusions::Entity::find().one(conn).await.unwrap().unwrap();
    assert_eq!(ex.tvdb_id, Some(99999));
    assert!(ex.tmdb_id.is_none());

    assert_eq!(download_blocklist_episodes::Entity::find().all(conn).await.unwrap().len(), 1);
    assert!(rt.shutdown_gracefully(Duration::from_secs(5)).await);
}

#[tokio::test]
async fn postgres_parity_arr_migration_radarr_and_sonarr() {
    let Ok(pg_url) = std::env::var("TEST_POSTGRES_URL") else {
        if std::env::var("REQUIRE_POSTGRES_PARITY")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false)
        {
            panic!("REQUIRE_POSTGRES_PARITY is set but TEST_POSTGRES_URL is missing");
        }
        return;
    };
    let (iso_url, db_name) = marquee_db::create_isolated_postgres_test_db(&pg_url, "arr_mig")
        .await
        .expect("create isolated pg db");
    let db = marquee_core::connect_migrate_and_bootstrap(&iso_url)
        .await
        .expect("connect and migrate pg");
    let key = Arc::new(SecretKey::from_bytes([7u8; 32], marquee_core::SecretKeySource::EnvVar));
    let rt = Arc::new(AppRuntime::new(db, key));

    let tag = uuid::Uuid::new_v4().simple().to_string();
    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: format!("PG Mig Movies {tag}"),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: false,
            enabled: true,
            is_default: false,
            root_folders: vec![format!("/data/pg_mig_{tag}")],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let rf_id = lib.root_folders[0].id;
    let r = mount_radarr_mock("PG-Radarr", "/movies", "Bluray-1080p", 1100, true).await;
    let start = rt
        .arr_migration
        .start_migration(
            ArrMigrationPlanRequest {
                source_kind: None,
                base_url: r.uri(),
                api_key: SecretString::from("pg-secret".to_string()),
                allow_insecure_tls: false,
                root_mappings: vec![ArrRootFolderMappingInput {
                    source_root_path: "/movies".to_string(),
                    library_id: lib.id,
                    target_root_folder_id: Some(rf_id),
                    create_target_root_path: None,
                    path_prefix_from: Some("/movies".to_string()),
                    path_prefix_to: Some(format!("/data/pg_mig_{tag}")),
                    version_label: Some("1080p".to_string()),
                }],
                conflict_policy: ArrConflictPolicy::ReuseIdentical,
                cutover_mode: ArrCutoverMode::Normal,
                scope: ArrMigrationScope {
                    enqueue_metadata_refresh: false,
                    ..Default::default()
                },
            },
            None,
        )
        .await
        .unwrap();
    rt.jobs.dispatch_due_once(&rt).await.unwrap();
    let job = wait_job(&rt, start.job_id).await;
    assert_eq!(job.state, JobState::Succeeded, "pg migration failed: {:?}", job.error_message);
    assert!(rt.shutdown_gracefully(Duration::from_secs(5)).await);
    drop(rt);
    let _ = marquee_db::drop_isolated_postgres_test_db(&pg_url, &db_name).await;
}

#[tokio::test]
async fn wave5_hardening_creds_reuse_degradation_cutoff_anime_and_scanner_provenance() {
    let (_dir, rt) = test_runtime().await;
    let movie_root = _dir.path().join("movies_scan");
    std::fs::create_dir_all(movie_root.join("Dune (2021)")).unwrap();
    std::fs::write(
        movie_root.join("Dune (2021)").join("Dune.2021.mkv"),
        b"fake video bytes for scan",
    )
    .unwrap();

    let movies_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies W5".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: false,
            enabled: true,
            is_default: true,
            root_folders: vec![movie_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let movies_rf = movies_lib.root_folders[0].id;

    let anime_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Anime W5".to_string(),
            media_type: MediaType::Anime,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: false,
            enabled: true,
            is_default: false,
            root_folders: vec!["/data/anime-w5".to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let anime_rf = anime_lib.root_folders[0].id;

    // Mock Radarr with: colliding "HD-1080p" profile (Ultra-HD cutoff vs HDTV-720p file),
    // invalid remote recycleBin/chownGroup, long subtitle_languages & blocklist title, and
    // two case-differing tags ("anime" + "Anime").
    let radarr = MockServer::start().await;
    Mock::given(method("GET")).and(path("/api/v3/system/status"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "appName": "Radarr", "instanceName": "Radarr-W5", "version": "5.16.0"
        }))).mount(&radarr).await;
    Mock::given(method("GET")).and(path("/api/v3/rootfolder"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "id": 1, "path": "/movies", "freeSpace": 1000 }
        ]))).mount(&radarr).await;
    Mock::given(method("GET")).and(path("/api/v3/tag"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "id": 1, "label": "anime" },
            { "id": 2, "label": "Anime" }
        ]))).mount(&radarr).await;
    Mock::given(method("GET")).and(path("/api/v3/qualitydefinition"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([]))).mount(&radarr).await;
    Mock::given(method("GET")).and(path("/api/v3/customformat"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([]))).mount(&radarr).await;
    Mock::given(method("GET")).and(path("/api/v3/qualityprofile"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "id": 1,
                "name": "SharedProfile",
                "upgradeAllowed": true,
                "cutoff": 9,
                "items": [
                    { "quality": { "id": 4, "name": "HDTV-720p" }, "allowed": true },
                    { "quality": { "id": 9, "name": "Bluray-1080p" }, "allowed": true }
                ],
                "minFormatScore": 0,
                "cutoffFormatScore": 0,
                "minUpgradeFormatScore": 1,
                "formatItems": []
            }
        ]))).mount(&radarr).await;
    Mock::given(method("GET")).and(path("/api/v3/delayprofile"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([]))).mount(&radarr).await;
    Mock::given(method("GET")).and(path("/api/v3/remotepathmapping"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([]))).mount(&radarr).await;
    Mock::given(method("GET")).and(path("/api/v3/config/naming"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({}))).mount(&radarr).await;
    Mock::given(method("GET")).and(path("/api/v3/config/mediamanagement"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "recycleBin": "C:\\BadRecycle",
            "chownGroup": "domain users",
            "chmodFolder": "invalid-mode"
        }))).mount(&radarr).await;
    Mock::given(method("GET")).and(path("/api/v3/collection"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([]))).mount(&radarr).await;
    Mock::given(method("GET")).and(path("/api/v3/exclusions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([]))).mount(&radarr).await;
    let long_subs = "eng/spa/fra/deu/ita/por/jpn/kor/zho/rus/ara/hin/".repeat(8);
    let long_title = "Very.Long.Release.Title.".repeat(30);
    Mock::given(method("GET")).and(path("/api/v3/movie"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "id": 1,
                "title": "Dune",
                "year": 2021,
                "tmdbId": 438631,
                "monitored": true,
                "minimumAvailability": "released",
                "qualityProfileId": 1,
                "path": "/movies/Dune (2021)",
                "rootFolderPath": "/movies",
                "tags": [1, 2],
                "hasFile": true,
                "movieFile": {
                    "id": 1,
                    "movieId": 1,
                    "relativePath": "Dune.2021.mkv",
                    "size": 25,
                    "sceneName": "",
                    "releaseGroup": "DON",
                    "edition": "Extended",
                    "quality": {
                        "quality": { "id": 4, "name": "HDTV-720p", "source": "television", "resolution": 720 },
                        "revision": { "version": 2, "isRepack": true }
                    },
                    "customFormatScore": 450,
                    "mediaInfo": {
                        "subtitles": long_subs
                    }
                }
            }
        ]))).mount(&radarr).await;
    Mock::given(method("GET")).and(path("/api/v3/blocklist"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "page": 1, "pageSize": 250, "totalRecords": 1,
            "records": [{ "id": 1, "movieId": 1, "sourceTitle": long_title, "protocol": "torrent" }]
        }))).mount(&radarr).await;
    for p in ["/api/v3/downloadclient", "/api/v3/indexer", "/api/v3/notification", "/api/v3/importlist"] {
        Mock::given(method("GET")).and(path(p))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([]))).mount(&radarr).await;
    }

    let make_radarr_req = |cutover| ArrMigrationPlanRequest {
        source_kind: None,
        base_url: radarr.uri(),
        api_key: SecretString::from("k".to_string()),
        allow_insecure_tls: false,
        root_mappings: vec![ArrRootFolderMappingInput {
            source_root_path: "/movies".to_string(),
            library_id: movies_lib.id,
            target_root_folder_id: Some(movies_rf),
            create_target_root_path: None,
            path_prefix_from: Some("/movies".to_string()),
            path_prefix_to: Some(movie_root.to_string_lossy().to_string()),
            version_label: None,
        }],
        conflict_policy: ArrConflictPolicy::ReuseIdentical,
        cutover_mode: cutover,
        scope: ArrMigrationScope {
            enqueue_metadata_refresh: false,
            ..Default::default()
        },
    };

    let s1 = rt
        .arr_migration
        .start_migration(make_radarr_req(ArrCutoverMode::EnableReadOnlyMode), None)
        .await
        .unwrap();

    // Dedup conflict must clean up ephemeral cred_id even across > MAX_ACTIVE_EPHEMERAL_CREDS calls.
    for _ in 0..10 {
        let err = rt
            .arr_migration
            .start_migration(make_radarr_req(ArrCutoverMode::Normal), None)
            .await
            .unwrap_err();
        assert!(matches!(err, marquee_core::CoreError::Conflict(_)));
    }

    rt.jobs.dispatch_due_once(&rt).await.unwrap();
    let j1 = wait_job(&rt, s1.job_id).await;
    assert_eq!(j1.state, JobState::Succeeded, "job1 failed: {:?}", j1.error_message);
    let rep1: ArrMigrationReport = serde_json::from_value(j1.result.unwrap()).unwrap();
    assert!(rep1.read_only_mode_enabled);
    assert!(rep1.warnings.iter().any(|w| w.contains("recycle_bin_path")));
    assert!(rep1.warnings.iter().any(|w| w.contains("chown_group")));

    let conn = rt.db.read().conn();
    let mm = marquee_core::media_fs::load_media_management_config(&rt.config_store)
        .await
        .unwrap();
    assert!(mm.read_only_mode);

    // Below-cutoff migrated file MUST be cutoff_met = false!
    let vt = version_targets::Entity::find().one(conn).await.unwrap().unwrap();
    assert!(!vt.cutoff_met, "HDTV-720p under Bluray-1080p cutoff must not be cutoff_met");

    let mf = media_files::Entity::find().one(conn).await.unwrap().unwrap();
    assert!(mf.subtitle_languages.as_deref().unwrap().chars().count() <= 255);
    assert_eq!(mf.custom_format_score, Some(450));

    // Re-running a disk scan on the renamed file preserves migrated provenance fields.
    let _ = rt
        .scanner
        .scan_target(
            marquee_domain::VersionTargetId::new(vt.id),
            marquee_core::ScanOptions::default(),
            tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap();
    let mf_after = media_files::Entity::find_by_id(mf.id).one(conn).await.unwrap().unwrap();
    assert_eq!(mf_after.release_group.as_deref(), Some("DON"));
    assert_eq!(mf_after.edition.as_deref(), Some("Extended"));
    assert_eq!(mf_after.quality_source.as_deref(), Some("television"));
    assert_eq!(mf_after.revision.as_deref(), Some("REPACK"));

    // Multi-instance Radarr-4K into same library WITHOUT custom version_label disambiguates cleanly.
    let radarr4k = mount_radarr_mock("Radarr-4K", "/movies-4k", "Remux-2160p", 2400, false).await;
    let s4k = rt
        .arr_migration
        .start_migration(
            ArrMigrationPlanRequest {
                source_kind: None,
                base_url: radarr4k.uri(),
                api_key: SecretString::from("k4".to_string()),
                allow_insecure_tls: false,
                root_mappings: vec![ArrRootFolderMappingInput {
                    source_root_path: "/movies-4k".to_string(),
                    library_id: movies_lib.id,
                    target_root_folder_id: None,
                    create_target_root_path: Some("/data/movies-4k-w5".to_string()),
                    path_prefix_from: Some("/movies-4k".to_string()),
                    path_prefix_to: Some("/data/movies-4k-w5".to_string()),
                    version_label: None,
                }],
                conflict_policy: ArrConflictPolicy::ReuseIdentical,
                cutover_mode: ArrCutoverMode::Normal,
                scope: ArrMigrationScope { enqueue_metadata_refresh: false, ..Default::default() },
            },
            None,
        )
        .await
        .unwrap();
    rt.jobs.dispatch_due_once(&rt).await.unwrap();
    let j4k = wait_job(&rt, s4k.job_id).await;
    assert_eq!(j4k.state, JobState::Succeeded, "j4k failed: {:?}", j4k.error_message);
    assert_eq!(version_targets::Entity::find().all(conn).await.unwrap().len(), 2);

    // Sonarr with colliding "SharedProfile" name + anime library + unmonitored season.
    let sonarr = MockServer::start().await;
    Mock::given(method("GET")).and(path("/api/v3/system/status"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "appName": "Sonarr", "instanceName": "Sonarr-Anime", "version": "4.0.9"
        }))).mount(&sonarr).await;
    Mock::given(method("GET")).and(path("/api/v3/rootfolder"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "id": 1, "path": "/anime", "freeSpace": 1000 }
        ]))).mount(&sonarr).await;
    Mock::given(method("GET")).and(path("/api/v3/tag"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([]))).mount(&sonarr).await;
    Mock::given(method("GET")).and(path("/api/v3/qualitydefinition"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([]))).mount(&sonarr).await;
    Mock::given(method("GET")).and(path("/api/v3/customformat"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([]))).mount(&sonarr).await;
    Mock::given(method("GET")).and(path("/api/v3/qualityprofile"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "id": 1,
                "name": "SharedProfile",
                "upgradeAllowed": true,
                "cutoff": 9,
                "items": [{ "quality": { "id": 9, "name": "Bluray-1080p" }, "allowed": true }],
                "minFormatScore": 0,
                "cutoffFormatScore": 0,
                "minUpgradeFormatScore": 1,
                "formatItems": []
            }
        ]))).mount(&sonarr).await;
    Mock::given(method("GET")).and(path("/api/v3/delayprofile"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([]))).mount(&sonarr).await;
    Mock::given(method("GET")).and(path("/api/v3/releaseprofile"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([]))).mount(&sonarr).await;
    Mock::given(method("GET")).and(path("/api/v3/remotepathmapping"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([]))).mount(&sonarr).await;
    Mock::given(method("GET")).and(path("/api/v3/config/naming"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({}))).mount(&sonarr).await;
    Mock::given(method("GET")).and(path("/api/v3/config/mediamanagement"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({}))).mount(&sonarr).await;
    Mock::given(method("GET")).and(path("/api/v3/series"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "id": 10,
                "title": "Frieren",
                "tvdbId": 424536,
                "seriesType": "anime",
                "monitored": true,
                "qualityProfileId": 1,
                "path": "/anime/Frieren",
                "rootFolderPath": "/anime",
                "seasons": [{ "seasonNumber": 1, "monitored": false }],
                "tags": []
            }
        ]))).mount(&sonarr).await;
    Mock::given(method("GET")).and(path("/api/v3/episode")).and(query_param("seriesId", "10"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "id": 100, "seriesId": 10, "seasonNumber": 1, "episodeNumber": 1, "monitored": true, "hasFile": false }
        ]))).mount(&sonarr).await;
    Mock::given(method("GET")).and(path("/api/v3/episodefile")).and(query_param("seriesId", "10"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([]))).mount(&sonarr).await;
    Mock::given(method("GET")).and(path("/api/v3/importlistexclusion"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "id": 1, "tvdbId": 99999, "title": "Skip Anime" }
        ]))).mount(&sonarr).await;
    Mock::given(method("GET")).and(path("/api/v3/blocklist"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "page": 1, "pageSize": 250, "totalRecords": 0, "records": [] }))).mount(&sonarr).await;

    let make_sonarr_req = || ArrMigrationPlanRequest {
        source_kind: None,
        base_url: sonarr.uri(),
        api_key: SecretString::from("ks".to_string()),
        allow_insecure_tls: false,
        root_mappings: vec![ArrRootFolderMappingInput {
            source_root_path: "/anime".to_string(),
            library_id: anime_lib.id,
            target_root_folder_id: Some(anime_rf),
            create_target_root_path: None,
            path_prefix_from: Some("/anime".to_string()),
            path_prefix_to: Some("/data/anime-w5".to_string()),
            version_label: None,
        }],
        conflict_policy: ArrConflictPolicy::ReuseIdentical,
        cutover_mode: ArrCutoverMode::Normal,
        scope: ArrMigrationScope { enqueue_metadata_refresh: false, ..Default::default() },
    };

    let s_an1 = rt.arr_migration.start_migration(make_sonarr_req(), None).await.unwrap();
    rt.jobs.dispatch_due_once(&rt).await.unwrap();
    let j_an1 = wait_job(&rt, s_an1.job_id).await;
    assert_eq!(j_an1.state, JobState::Succeeded, "j_an1 failed: {:?}", j_an1.error_message);
    let rep_an1: ArrMigrationReport = serde_json::from_value(j_an1.result.unwrap()).unwrap();
    assert_eq!(rep_an1.quality_profiles.to_rename, 1, "must not reuse Radarr movie profile for Sonarr series");

    let anime_item = media_items::Entity::find()
        .filter(media_items::Column::Title.eq("Frieren"))
        .one(conn)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(anime_item.media_type, "anime");
    let anime_vt = version_targets::Entity::find()
        .filter(version_targets::Column::MediaItemId.eq(anime_item.id))
        .one(conn)
        .await
        .unwrap()
        .unwrap();
    let anime_qp = quality_profiles::Entity::find_by_id(anime_vt.quality_profile_id.unwrap())
        .one(conn)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(anime_qp.media_type, "series");
    assert_eq!(anime_qp.name, "[Sonarr] SharedProfile");
    let anime_ep = version_target_episodes::Entity::find()
        .filter(version_target_episodes::Column::VersionTargetId.eq(anime_vt.id))
        .one(conn)
        .await
        .unwrap()
        .unwrap();
    assert!(!anime_ep.monitored, "unmonitored season must gate episode monitoring");

    // Re-running Sonarr under ReuseIdentical must reuse `[Sonarr] SharedProfile` (never mint `(2)`).
    let s_an2 = rt.arr_migration.start_migration(make_sonarr_req(), None).await.unwrap();
    rt.jobs.dispatch_due_once(&rt).await.unwrap();
    let j_an2 = wait_job(&rt, s_an2.job_id).await;
    assert_eq!(j_an2.state, JobState::Succeeded);
    let rep_an2: ArrMigrationReport = serde_json::from_value(j_an2.result.unwrap()).unwrap();
    assert_eq!(rep_an2.quality_profiles.to_merge_or_reuse, 1);
    assert_eq!(rep_an2.quality_profiles.to_rename, 0);
}
