//! Regression tests for Slice 4 (`arr-v3:nzb360-and-ecosystem`) hardening waves (4A–4D).
//!
//! Covers command scope isolation, dedup collision safety, session-only guards, strict 4-case
//! ID validation, `RenameFiles.files`, `target_search` queue visibility, and `calendar.view`
//! library-scoped mount access.

use super::*;
use marquee_core::{
    CreateVersionTargetInput, EnqueueJobRequest, JOB_LIBRARY_RESCAN, JOB_TARGET_SEARCH,
    UpsertMovieInput, UpsertSeriesInput,
};
use marquee_domain::{
    EpisodeOrdering, ExternalIdProvider, QueueClass, SeriesType, SourceKind,
};

async fn make_lib(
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
async fn wave4a_command_scope_isolation_session_guards_and_strict_ids() {
    let (dir, runtime, app, admin, admin_key) =
        boot_admin_env("slice4_wave4a.sqlite", ProxyConfig::default()).await;

    let movie_lib_1 = make_lib(&dir, &runtime, "Movies 1", "movies_1", MediaType::Movie).await;
    let movie_lib_2 = make_lib(&dir, &runtime, "Movies 2", "movies_2", MediaType::Movie).await;
    let tv_lib = make_lib(&dir, &runtime, "TV", "tv_1", MediaType::Series).await;

    let (_, lib_mgr_key) = runtime
        .auth
        .create_api_key(
            admin.user_id,
            "LibMgrDel",
            Some(vec![
                "library.view".into(),
                "library.manage".into(),
                "library.delete".into(),
            ]),
        )
        .await
        .unwrap();
    let (_, queue_mgr_key) = runtime
        .auth
        .create_api_key(
            admin.user_id,
            "QueueMgr",
            Some(vec!["queue.view".into(), "queue.manage".into()]),
        )
        .await
        .unwrap();
    let (_, cal_key) = runtime
        .auth
        .create_api_key(admin.user_id, "CalOnly", Some(vec!["calendar.view".into()]))
        .await
        .unwrap();

    // 1. calendar.view-only API key passes path_library_scope_middleware on /arr/library/{id}/api/v3/calendar.
    let (st, _) = arr_req(
        &app,
        Method::GET,
        &format!("/arr/library/{}/api/v3/calendar", movie_lib_1.id.as_i64()),
        Some(&cal_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 2. Cross-library root confinement: lib1 cannot DownloadedMoviesScan or ManualImport from lib2's root.
    let lib2_root = movie_lib_2.root_folders[0].path.clone();
    let (st, _) = arr_req(
        &app,
        Method::POST,
        &format!("/arr/library/{}/api/v3/command", movie_lib_1.id.as_i64()),
        Some(&lib_mgr_key),
        Some(json!({ "name": "DownloadedMoviesScan", "path": lib2_root })),
    )
    .await;
    assert!(
        st == StatusCode::FORBIDDEN,
        "expected 403 for cross-library DownloadedMoviesScan, got {st}"
    );
    let (st, _) = arr_req(
        &app,
        Method::GET,
        &format!(
            "/arr/library/{}/api/v3/manualimport?folder={}",
            movie_lib_1.id.as_i64(),
            lib2_root
        ),
        Some(&lib_mgr_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 3. Server-wide commands rejected on library-scoped mounts; non-Movie RefreshCollections rejected.
    for cmd_name in [
        "Backup",
        "Housekeeping",
        "RefreshCollections",
        "RefreshMonitoredDownloads",
        "RssSync",
        "DownloadedMoviesScan",
    ] {
        let (st, _) = arr_req(
            &app,
            Method::POST,
            &format!("/arr/library/{}/api/v3/command", movie_lib_1.id.as_i64()),
            Some(&admin_key),
            Some(json!({ "name": cmd_name })),
        )
        .await;
        assert_eq!(
            st,
            StatusCode::BAD_REQUEST,
            "expected 400 for server-wide {cmd_name} on library mount"
        );
    }
    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/sonarr/api/v3/command",
        Some(&admin_key),
        Some(json!({ "name": "RefreshCollections" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Untargeted RefreshMovie on Series library & MissingMoviesSearch on Series library rejected.
    for body in [
        json!({ "name": "RefreshMovie" }),
        json!({ "name": "RescanMovie" }),
        json!({ "name": "MissingMoviesSearch" }),
        json!({ "name": "CutoffUnmetMoviesSearch" }),
    ] {
        let (st, _) = arr_req(
            &app,
            Method::POST,
            &format!("/arr/library/{}/api/v3/command", tv_lib.id.as_i64()),
            Some(&admin_key),
            Some(body.clone()),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "expected 400 for {body} on TV library");
    }

    // Radarr and Sonarr RescanFolders use distinct dedup keys and never collide/leak.
    let (st1, r_scan) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/command",
        Some(&admin_key),
        Some(json!({ "name": "RescanFolders" })),
    )
    .await;
    let (st2, s_scan) = arr_req(
        &app,
        Method::POST,
        "/sonarr/api/v3/command",
        Some(&admin_key),
        Some(json!({ "name": "RescanFolders" })),
    )
    .await;
    assert_eq!(st1, StatusCode::CREATED);
    assert_eq!(st2, StatusCode::CREATED);
    assert_ne!(r_scan["id"], s_scan["id"]);

    // Dedup collision returning a job from another scope yields 409 Conflict instead of leaking.
    let _foreign_job = runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_LIBRARY_RESCAN.to_string(),
            queue_class: QueueClass::DiskIo,
            dedup_key: Some(marquee_core::jobs::library_scan_dedup_key(
                movie_lib_1.id.as_i64(),
            )),
            priority: 5,
            payload: json!({ "arr_scope": "radarr", "library_id": movie_lib_2.id.as_i64() }),
            max_attempts: 1,
            created_by_user_id: Some(admin.user_id),
        })
        .await
        .unwrap();
    let (st, _) = arr_req(
        &app,
        Method::POST,
        &format!("/arr/library/{}/api/v3/command", movie_lib_1.id.as_i64()),
        Some(&admin_key),
        Some(json!({ "name": "RescanFolders" })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    // 4. API keys rejected on CleanUpRecycleBin, PUT /config/mediamanagement{,/1}; colon len cap = 32.
    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/command",
        Some(&admin_key),
        Some(json!({ "name": "CleanUpRecycleBin" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    for path in [
        "/radarr/api/v3/config/mediamanagement",
        "/radarr/api/v3/config/mediamanagement/1",
    ] {
        let (st, _) = arr_req(
            &app,
            Method::PUT,
            path,
            Some(&admin_key),
            Some(json!({ "recycleBin": "/tmp" })),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "API key must be rejected on {path}");
    }
    let (st, _) = arr_req(
        &app,
        Method::PUT,
        "/radarr/api/v3/config/naming/1",
        Some(&admin_key),
        Some(json!({ "customColonReplacementFormat": "a".repeat(33) })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 5. Strict 4-case IDs on commands (never fall through to full library scan).
    for bad_body in [
        json!({ "name": "RefreshMovie", "movieIds": [] }),
        json!({ "name": "RescanMovie", "movieIds": [0, -1] }),
        json!({ "name": "RefreshMovie", "movieIds": [1, -1, "bad"] }),
        json!({ "name": "MoviesSearch", "movieIds": [1, 0] }),
        json!({ "name": "EpisodeSearch", "episodeIds": [1], "seriesId": -5 }),
        json!({ "name": "RenameFiles", "movieIds": [1], "files": [] }),
        json!({ "name": "RenameFiles", "movieIds": [1], "files": [1, -2] }),
    ] {
        let (st, _) = arr_req(
            &app,
            Method::POST,
            "/radarr/api/v3/command",
            Some(&admin_key),
            Some(bad_body.clone()),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "expected 400 for {bad_body}");
    }

    // 6. RenameFiles with explicit `files` validates ownership (404 foreign) and filters job payload.
    let m1 = runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Rename One".into(),
            year: Some(2024),
            overview: None,
            status: None,
            poster_url: None,
            backdrop_url: None,
            runtime_mins: None,
            content_rating: None,
            original_language: None,
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "991001".into())],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();
    let t1 = runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: m1.id,
            library_id: movie_lib_1.id,
            root_folder_id: movie_lib_1.root_folders[0].id,
            label: "Default".into(),
            folder_path: "Rename One (2024)".into(),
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
            inherit_library_defaults: true,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();
    let src_m1 = dir.path().join("Rename.One.2024.1080p.WEB-DL.mkv");
    std::fs::write(&src_m1, vec![0u8; 256]).unwrap();
    let imp = runtime
        .importer
        .import_file(ImportFileRequest {
            source_path: src_m1,
            version_target_id: t1.summary.id,
            episode_ids: vec![],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: Some("Rename.One.2024.1080p.WEB-DL".into()),
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();
    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/command",
        Some(&admin_key),
        Some(json!({
            "name": "RenameFiles",
            "movieId": t1.summary.id.as_i64(),
            "files": [999_999_999]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, ren_cmd) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/command",
        Some(&admin_key),
        Some(json!({
            "name": "RenameFiles",
            "movieId": t1.summary.id.as_i64(),
            "files": [imp.media_file.id.as_i64(), imp.media_file.id.as_i64()]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let ren_job = runtime
        .jobs
        .get(JobId::new(ren_cmd["id"].as_i64().unwrap()))
        .await
        .unwrap();
    assert_eq!(
        ren_job.payload["file_ids"],
        json!([imp.media_file.id.as_i64()])
    );

    // 7. target_search has JobVisibility::Queue: queue.manage creator sees & cancels it;
    //    library.manage-only caller gets 404 (no tier oracle); cancellation emits jobs.cancelled audit.
    let s1 = runtime
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Search Visibility Show".into(),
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
            external_ids: vec![(ExternalIdProvider::Tvdb, "881001".into())],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();
    let ts1 = runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: s1.id,
            library_id: tv_lib.id,
            root_folder_id: tv_lib.root_folders[0].id,
            label: "Default".into(),
            folder_path: "Search Visibility Show (2024)".into(),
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
    let (st, search_cmd) = arr_req(
        &app,
        Method::POST,
        "/sonarr/api/v3/command",
        Some(&queue_mgr_key),
        Some(json!({ "name": "SeriesSearch", "seriesId": ts1.summary.id.as_i64() })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let search_job_id = search_cmd["id"].as_i64().unwrap();
    let search_job = runtime.jobs.get(JobId::new(search_job_id)).await.unwrap();
    assert_eq!(search_job.kind, JOB_TARGET_SEARCH);

    let (st, _) = arr_req(
        &app,
        Method::GET,
        &format!("/sonarr/api/v3/command/{search_job_id}"),
        Some(&queue_mgr_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        &format!("/sonarr/api/v3/command/{search_job_id}"),
        Some(&lib_mgr_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    // Unified sweep with mismatched libraryId is rejected.
    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/api/v3/command",
        Some(&admin_key),
        Some(json!({ "name": "MissingMoviesSearch", "libraryId": tv_lib.id.as_i64() })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // /api/v1/jobs/{id} recognizes JobVisibility::Queue so queue.view/manage sees target_search
    // while library.manage-only receives 403.
    let (st, _) = arr_req(
        &app,
        Method::GET,
        &format!("/api/v1/jobs/{search_job_id}"),
        Some(&queue_mgr_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = arr_req(
        &app,
        Method::GET,
        &format!("/api/v1/jobs/{search_job_id}"),
        Some(&lib_mgr_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        &format!("/sonarr/api/v3/command/{search_job_id}"),
        Some(&queue_mgr_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    use marquee_db::migration::sea_orm::EntityTrait;
    let audits = marquee_db::entities::audit_logs::Entity::find()
        .all(runtime.db.read().conn())
        .await
        .unwrap();
    assert!(
        audits.iter().any(|a| a.event_type == "jobs.cancelled"),
        "expected jobs.cancelled audit entry"
    );
}

#[tokio::test]
async fn wave4b_calendar_rbac_fs_type_confinement_and_pre_arr_id_rbac() {
    let (dir, runtime, app, admin, admin_key) =
        boot_admin_env("slice4_wave4b.sqlite", ProxyConfig::default()).await;

    let movie_lib = make_lib(&dir, &runtime, "Movies", "m_4b", MediaType::Movie).await;
    let tv_lib = make_lib(&dir, &runtime, "TV", "tv_4b", MediaType::Series).await;

    let today = chrono::Utc::now().date_naive();
    let release_s = today.format("%Y-%m-%d").to_string();
    let movie = runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Calendar Leak Movie".into(),
            year: Some(2026),
            overview: None,
            status: None,
            poster_url: None,
            backdrop_url: None,
            runtime_mins: None,
            content_rating: None,
            original_language: None,
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: Some(release_s.clone()),
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "992001".into())],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();
    let _mt = runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie.id,
            library_id: movie_lib.id,
            root_folder_id: movie_lib.root_folders[0].id,
            label: "Default".into(),
            folder_path: "Calendar Leak Movie (2026)".into(),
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
            inherit_library_defaults: true,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();

    let series = runtime
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Calendar Leak Show".into(),
            year: Some(2026),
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
            external_ids: vec![(ExternalIdProvider::Tvdb, "882001".into())],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();
    runtime
        .catalog
        .sync_seasons_and_episodes(
            series.id,
            vec![UpsertSeasonInput {
                season_number: 1,
                name: Some("Season 1".into()),
                overview: None,
                poster_url: None,
                air_date: Some(release_s.clone()),
                episodes: vec![UpsertEpisodeInput {
                    tvdb_id: None,
                    episode_number: 1,
                    title: Some("Pilot".into()),
                    overview: None,
                    air_date: Some(release_s.clone()),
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
    let _st = runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: series.id,
            library_id: tv_lib.id,
            root_folder_id: tv_lib.root_folders[0].id,
            label: "Default".into(),
            folder_path: "Calendar Leak Show (2026)".into(),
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

    let (_, cal_only_key) = runtime
        .auth
        .create_api_key(admin.user_id, "CalOnly4B", Some(vec!["calendar.view".into()]))
        .await
        .unwrap();
    let (_, cal_lib_key) = runtime
        .auth
        .create_api_key(
            admin.user_id,
            "CalLib4B",
            Some(vec!["calendar.view".into(), "library.view".into()]),
        )
        .await
        .unwrap();
    let (_, no_lib_key) = runtime
        .auth
        .create_api_key(admin.user_id, "NoLib4B", Some(vec!["calendar.view".into()]))
        .await
        .unwrap();
    let (_, view_only_key) = runtime
        .auth
        .create_api_key(admin.user_id, "ViewOnly4B", Some(vec!["library.view".into()]))
        .await
        .unwrap();

    let end_s = (today + chrono::Duration::days(7))
        .format("%Y-%m-%d")
        .to_string();

    // 1. calendar.view-only receives minimal payloads with zero host paths/files/profiles.
    let (st, _) = arr_req(
        &app,
        Method::GET,
        &format!("/radarr/api/v3/calendar?start={release_s}&end={end_s}&tags=1"),
        Some(&cal_only_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    for uri in [
        format!("/radarr/api/v3/calendar?start={release_s}&end={end_s}"),
        format!("/arr/library/{}/api/v3/calendar?start={release_s}&end={end_s}", movie_lib.id.as_i64()),
    ] {
        let (st, body) = arr_req(&app, Method::GET, &uri, Some(&cal_only_key), None).await;
        assert_eq!(st, StatusCode::OK);
        let arr = body.as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert!(arr[0].get("path").is_none());
        assert!(arr[0].get("folderName").is_none());
        assert!(arr[0].get("rootFolderPath").is_none());
        assert!(arr[0].get("movieFile").is_none());
        assert!(arr[0].get("qualityProfileId").is_none());
        assert!(arr[0].get("sizeOnDisk").is_none());
        assert!(arr[0].get("statistics").is_none());
    }

    let (st, s_cal) = arr_req(
        &app,
        Method::GET,
        &format!("/sonarr/api/v3/calendar?start={release_s}&end={end_s}&includeEpisodeFile=true"),
        Some(&cal_only_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let s_arr = s_cal.as_array().unwrap();
    assert_eq!(s_arr.len(), 1);
    assert_eq!(s_arr[0]["grabbed"], false);
    assert!(s_arr[0].get("episodeFile").is_none());
    assert!(s_arr[0]["series"].get("path").is_none());
    assert!(s_arr[0]["series"].get("rootFolderPath").is_none());
    assert!(s_arr[0]["series"].get("qualityProfileId").is_none());
    assert!(s_arr[0]["series"].get("statistics").is_none());

    // calendar.view + library.view still receives full path/profile projection.
    let (st, full_cal) = arr_req(
        &app,
        Method::GET,
        &format!("/radarr/api/v3/calendar?start={release_s}&end={end_s}"),
        Some(&cal_lib_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(full_cal[0].get("path").is_some());
    assert!(full_cal[0].get("rootFolderPath").is_some());

    // 2. GET /filesystem/type confines symlinks, hidden data_dir files, UNC, backslash '..'.
    let regular_file = dir.path().join("sample.txt");
    std::fs::write(&regular_file, b"ok").unwrap();
    let link_path = dir.path().join("sample_link.txt");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&regular_file, &link_path).unwrap();
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let secret_path = data_dir.join("secret.key");
    std::fs::write(&secret_path, b"hidden").unwrap();
    let sqlite_path = data_dir.join("marquee.sqlite");
    if !sqlite_path.exists() {
        std::fs::write(&sqlite_path, b"hidden").unwrap();
    }
    let meta_path = data_dir.join(".marquee-db-restore-meta.json");
    std::fs::write(&meta_path, b"{}").unwrap();

    let (st, res) = arr_req(
        &app,
        Method::GET,
        &format!("/api/v3/filesystem/type?path={}", regular_file.display()),
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(res["type"], "file");

    let (st, res) = arr_req(
        &app,
        Method::GET,
        &format!("/api/v3/filesystem/type?path={}", dir.path().display()),
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(res["type"], "folder");

    #[cfg(unix)]
    {
        let (st, _) = arr_req(
            &app,
            Method::GET,
            &format!("/api/v3/filesystem/type?path={}", link_path.display()),
            Some(&admin_key),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND);
    }

    for hidden in [&secret_path, &sqlite_path, &meta_path] {
        let (st, _) = arr_req(
            &app,
            Method::GET,
            &format!("/api/v3/filesystem/type?path={}", hidden.display()),
            Some(&admin_key),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND, "hidden data_dir file must return 404: {}", hidden.display());
    }
    // Trailing slash on hidden file must not leak existence via ENOTDIR/400.
    let (st, _) = arr_req(
        &app,
        Method::GET,
        &format!("/api/v3/filesystem/type?path={}/", secret_path.display()),
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    for bad_path in ["//server/share/x", "/tmp\\..\\etc\\passwd", "relative/path"] {
        let encoded = bad_path.replace('\\', "%5C");
        let (st, _) = arr_req(
            &app,
            Method::GET,
            &format!("/api/v3/filesystem/type?path={encoded}"),
            Some(&admin_key),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "expected 400 for {bad_path}");
    }

    // 3. Pre-ArrId RBAC: unauthorized callers receive 403 BEFORE ArrId returns 400 on 'notanid'.
    for path in [
        "/radarr/api/v3/movie/notanid",
        "/sonarr/api/v3/series/notanid",
        "/sonarr/api/v3/episode/notanid",
        "/radarr/api/v3/moviefile/notanid",
        "/sonarr/api/v3/episodefile/notanid",
        "/radarr/api/v3/collection/notanid",
        "/radarr/api/v3/tag/notanid",
        "/radarr/api/v3/rootfolder/notanid",
        "/radarr/api/v3/language/notanid",
        "/sonarr/api/v3/languageprofile/notanid",
    ] {
        let (st, _) = arr_req(&app, Method::GET, path, Some(&no_lib_key), None).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "expected 403 before ArrId on GET {path}");
    }
    for path in [
        "/radarr/api/v3/config/naming/notanid",
        "/radarr/api/v3/config/mediamanagement/notanid",
        "/radarr/api/v3/exclusions/notanid",
    ] {
        let (st, _) = arr_req(&app, Method::GET, path, Some(&view_only_key), None).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "expected 403 before ArrId on GET {path}");
    }
    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        "/radarr/api/v3/rootfolder/notanid",
        Some(&view_only_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Non-`library.view` API key must receive 403 (not 404 library oracle) on scoped mediacover routes.
    for path in [
        "/arr/library/999999/api/v3/mediacover/1/poster.jpg",
        "/arr/library/999999/api/v3/mediacoverproxy/deadbeef/poster.jpg",
        "/arr/library/notanid/api/v3/mediacover/1/poster.jpg",
    ] {
        let (st, _) = arr_req(&app, Method::GET, path, Some(&no_lib_key), None).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "expected 403 before library lookup on {path}");
    }
}
