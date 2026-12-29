//! Live PostgreSQL 17 HTTP, Arr v3, and scanner/importer parity integration tests.
//!
//! Each test provisions an isolated temporary database via
//! [`marquee_db::create_isolated_postgres_test_db`], runs full migrations + bootstrap, exercises
//! real Axum routes and `Core` services on PostgreSQL, and force-drops the database on cleanup.
//! Skips cleanly unless `TEST_POSTGRES_URL` is set; panics if `REQUIRE_POSTGRES_PARITY=true` and
//! `TEST_POSTGRES_URL` is missing.

use std::sync::Arc;

use axum::http::{Method, StatusCode};
use serde_json::json;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use marquee_core::{
    AppRuntime, CoreError, CreateVersionTargetInput, MoveCollisionAction, MoveTargetRequest,
    ScanOptions, SecretKey, SetupRequest, UpsertEpisodeInput, UpsertMovieInput, UpsertSeasonInput,
    UpsertSeriesInput, connect_migrate_and_bootstrap,
};
use marquee_db::{
    DbEngine, create_isolated_postgres_test_db, drop_isolated_postgres_test_db,
};
use marquee_domain::naming::MediaManagementConfig;
use marquee_domain::{
    EpisodeOrdering, ExternalIdProvider, LibraryId, MediaType, MinimumAvailability,
    MonitorNewItems, MonitorPreset, RootFolderId, SeriesType, SourceKind,
};
use marquee_integrations::HttpClientFactory;
use marquee_server::{ProxyConfig, build_router};

use crate::common::{send, send_json};

struct PgTestEnv {
    admin_url: String,
    db_name: String,
    _dir: TempDir,
    runtime: Arc<AppRuntime>,
    app: axum::Router,
    api_key: String,
}

impl PgTestEnv {
    async fn cleanup(self) {
        let admin_url = self.admin_url;
        let db_name = self.db_name;
        let db = self.runtime.db.clone();
        drop(self.app);
        drop(self.runtime);
        db.close_gracefully().await;
        drop_isolated_postgres_test_db(&admin_url, &db_name)
            .await
            .expect("drop isolated postgres test db");
    }
}

async fn boot_admin_env_on_postgres_when_configured(prefix: &str) -> Option<PgTestEnv> {
    let admin_url = match std::env::var("TEST_POSTGRES_URL") {
        Ok(u) if !u.trim().is_empty() => u,
        _ => {
            assert!(
                std::env::var("REQUIRE_POSTGRES_PARITY")
                    .ok()
                    .is_none_or(|v| v != "true" && v != "1"),
                "REQUIRE_POSTGRES_PARITY is set, but TEST_POSTGRES_URL is missing"
            );
            return None;
        }
    };

    let (isolated_url, db_name) = create_isolated_postgres_test_db(&admin_url, prefix)
        .await
        .expect("create isolated postgres test db");
    let db = match connect_migrate_and_bootstrap(&isolated_url).await {
        Ok(db) => db,
        Err(err) => {
            let _ = drop_isolated_postgres_test_db(&admin_url, &db_name).await;
            panic!("connect, migrate, and bootstrap postgres: {err}");
        }
    };
    assert_eq!(db.engine(), DbEngine::Postgres);

    let dir = TempDir::new().expect("temp dir");
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).expect("create test data_dir");

    let key = Arc::new(SecretKey::ephemeral_for_tests());
    let runtime = Arc::new(AppRuntime::with_options(
        db,
        key.clone(),
        key.source,
        HttpClientFactory::new_default(),
        data_dir,
    ));

    let mut cfg = MediaManagementConfig::preset_trash();
    cfg.use_ffprobe = false;
    cfg.use_hardlinks = false;
    runtime
        .importer
        .update_media_management_config(cfg)
        .await
        .expect("disable ffprobe");

    let (admin, _) = runtime
        .auth
        .initial_setup(
            SetupRequest {
                username: "admin".to_string(),
                email: Some("admin@example.com".to_string()),
                password: secrecy::SecretString::from("StrongPassword123!".to_string()),
            },
            None,
            None,
        )
        .await
        .expect("initial setup on postgres");
    let (_, api_key) = runtime
        .auth
        .create_api_key(admin.user_id, "PG Parity Key", None)
        .await
        .expect("create api key on postgres");

    let app = build_router(runtime.clone(), ProxyConfig::default());
    Some(PgTestEnv {
        admin_url,
        db_name,
        _dir: dir,
        runtime,
        app,
        api_key,
    })
}

async fn create_library_via_api(
    env: &PgTestEnv,
    name: &str,
    media_type: &str,
    root_path: &str,
) -> (LibraryId, RootFolderId) {
    let (status, lib_body) = send_json(
        &env.app,
        Method::POST,
        "/api/v1/libraries",
        Some(&env.api_key),
        Some(json!({
            "name": name,
            "media_type": media_type,
            "root_folders": [root_path],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create library body: {lib_body}");
    let lib_id = lib_body["id"]
        .as_str()
        .expect("library id str")
        .parse::<i64>()
        .expect("library id i64");
    let rf_id = lib_body["root_folders"][0]["id"]
        .as_str()
        .expect("root folder id str")
        .parse::<i64>()
        .expect("root folder id i64");
    (LibraryId::new(lib_id), RootFolderId::new(rf_id))
}

#[tokio::test]
async fn postgres_parity_api_v1_http_and_read_models() {
    let Some(env) = boot_admin_env_on_postgres_when_configured("api_v1").await else {
        return;
    };

    // CSRF guard rejects cookie-less / header-less mutating login.
    let (csrf_status, _, _) = send(
        &env.app,
        Method::POST,
        "/api/v1/auth/login",
        &[],
        Some(json!({ "username": "admin", "password": "StrongPassword123!" })),
    )
    .await;
    assert_eq!(csrf_status, StatusCode::FORBIDDEN);

    // Interactive login succeeds and sets HttpOnly session cookie.
    let (login_status, cookie, login_body) = send(
        &env.app,
        Method::POST,
        "/api/v1/auth/login",
        &[("X-Requested-With", "Marquee")],
        Some(json!({ "username": "admin", "password": "StrongPassword123!" })),
    )
    .await;
    assert_eq!(login_status, StatusCode::OK, "login body: {login_body}");
    let cookie = cookie.expect("session cookie");

    let (me_status, _, me_body) = send(
        &env.app,
        Method::GET,
        "/api/v1/auth/me",
        &[("Cookie", &cookie)],
        None,
    )
    .await;
    assert_eq!(me_status, StatusCode::OK);
    assert_eq!(me_body["username"], "admin");

    // Tag + movie library + catalog movie + target.
    let (tag_status, tag_body) = send_json(
        &env.app,
        Method::POST,
        "/api/v1/tags",
        Some(&env.api_key),
        Some(json!({ "name": "pg-parity" })),
    )
    .await;
    assert_eq!(tag_status, StatusCode::CREATED, "tag body: {tag_body}");

    let movies_root = env._dir.path().join("movies");
    std::fs::create_dir_all(&movies_root).unwrap();
    let (lib_id, rf_id) = create_library_via_api(
        &env,
        "PG Movies",
        "movie",
        &movies_root.to_string_lossy(),
    )
    .await;

    let movie = env
        .runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Dune".to_string(),
            year: Some(2021),
            overview: Some("Arrakis awaits.".to_string()),
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(155),
            content_rating: Some("PG-13".to_string()),
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: Some("2021-10-22".to_string()),
            digital_release_date: Some("2021-10-22".to_string()),
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "438631".to_string())],
            aliases: vec![],
            genres: vec!["Science Fiction".to_string()],
            synced_now: true,
        })
        .await
        .expect("upsert movie on postgres");
    env.runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie.id,
            library_id: lib_id,
            root_folder_id: rf_id,
            label: "1080p".to_string(),
            folder_path: "Dune (2021)".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: MonitorNewItems::All,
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
        .expect("create movie target on postgres");

    // ReadDb projection endpoints on PostgreSQL.
    for path in [
        "/api/v1/dashboard",
        "/api/v1/calendar",
        "/api/v1/wanted/cutoff",
    ] {
        let (st, body) = send_json(&env.app, Method::GET, path, Some(&env.api_key), None).await;
        assert_eq!(st, StatusCode::OK, "GET {path} failed: {body}");
    }

    let (missing_st, missing_body) = send_json(
        &env.app,
        Method::GET,
        "/api/v1/wanted/missing",
        Some(&env.api_key),
        None,
    )
    .await;
    assert_eq!(missing_st, StatusCode::OK, "wanted/missing body: {missing_body}");
    let missing_text = missing_body.to_string();
    assert!(
        missing_text.contains("Dune"),
        "expected PostgreSQL wanted/missing to return 'Dune', got: {missing_text}"
    );

    let (browse_status, browse_body) = send_json(
        &env.app,
        Method::GET,
        "/api/v1/libraries/browse?q=dune",
        Some(&env.api_key),
        None,
    )
    .await;
    assert_eq!(browse_status, StatusCode::OK, "browse body: {browse_body}");
    let browse_text = browse_body.to_string();
    assert!(
        browse_text.contains("Dune"),
        "expected case-insensitive PG browse match for 'dune', got: {browse_text}"
    );

    // Audit log requires interactive session cookie.
    let (audit_status, _, audit_body) = send(
        &env.app,
        Method::GET,
        "/api/v1/security/audit-logs",
        &[("Cookie", &cookie)],
        None,
    )
    .await;
    assert_eq!(audit_status, StatusCode::OK, "audit body: {audit_body}");

    // Import exclusion create + list round-trip.
    let (excl_create_st, excl_create_body) = send_json(
        &env.app,
        Method::POST,
        "/api/v1/media-management/exclusions",
        Some(&env.api_key),
        Some(json!({
            "media_type": "movie",
            "tmdb_id": 999001,
            "title": "Excluded Test Film",
            "year": 2024
        })),
    )
    .await;
    assert_eq!(
        excl_create_st,
        StatusCode::CREATED,
        "exclusion create body: {excl_create_body}"
    );
    let (excl_list_st, excl_list_body) = send_json(
        &env.app,
        Method::GET,
        "/api/v1/media-management/exclusions",
        Some(&env.api_key),
        None,
    )
    .await;
    assert_eq!(excl_list_st, StatusCode::OK);
    assert!(excl_list_body.to_string().contains("Excluded Test Film"));

    env.cleanup().await;
}

#[tokio::test]
async fn postgres_parity_arr_v3_radarr_and_sonarr_http() {
    let Some(env) = boot_admin_env_on_postgres_when_configured("arr_v3").await else {
        return;
    };

    let movies_root = env._dir.path().join("movies");
    let series_root = env._dir.path().join("series");
    std::fs::create_dir_all(&movies_root).unwrap();
    std::fs::create_dir_all(&series_root).unwrap();

    let (movie_lib_id, movie_rf_id) = create_library_via_api(
        &env,
        "Arr Movies",
        "movie",
        &movies_root.to_string_lossy(),
    )
    .await;
    let (series_lib_id, series_rf_id) = create_library_via_api(
        &env,
        "Arr Series",
        "series",
        &series_root.to_string_lossy(),
    )
    .await;

    let movie = env
        .runtime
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
            in_cinemas_date: Some("2016-11-11".to_string()),
            digital_release_date: Some("2017-01-31".to_string()),
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "329865".to_string())],
            aliases: vec![],
            genres: vec!["Drama".to_string()],
            synced_now: true,
        })
        .await
        .expect("upsert movie");
    env.runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie.id,
            library_id: movie_lib_id,
            root_folder_id: movie_rf_id,
            label: "1080p".to_string(),
            folder_path: "Arrival (2016)".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: MonitorNewItems::All,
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
        .expect("create movie target");

    let series = env
        .runtime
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
            external_ids: vec![
                (ExternalIdProvider::TmdbTv, "95396".to_string()),
                (ExternalIdProvider::Tvdb, "371980".to_string()),
            ],
            aliases: vec![],
            genres: vec!["Drama".to_string()],
            synced_now: true,
        })
        .await
        .expect("upsert series");
    env.runtime
        .catalog
        .sync_seasons_and_episodes(
            series.id,
            vec![UpsertSeasonInput {
                season_number: 1,
                name: Some("Season 1".to_string()),
                overview: None,
                poster_url: None,
                air_date: Some("2022-02-18".to_string()),
                episodes: vec![
                    UpsertEpisodeInput {
                        episode_number: 1,
                        tvdb_id: Some(800001),
                        absolute_number: Some(1),
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Good News About Hell".to_string()),
                        overview: None,
                        air_date: Some("2022-02-18".to_string()),
                        air_timestamp: None,
                        runtime_mins: Some(57),
                    },
                    UpsertEpisodeInput {
                        episode_number: 2,
                        tvdb_id: Some(800002),
                        absolute_number: Some(2),
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Half Loop".to_string()),
                        overview: None,
                        air_date: Some("2022-02-18".to_string()),
                        air_timestamp: None,
                        runtime_mins: Some(52),
                    },
                ],
            }],
            Some(&env.runtime.quality),
        )
        .await
        .expect("sync seasons and episodes");
    env.runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: series.id,
            library_id: series_lib_id,
            root_folder_id: series_rf_id,
            label: "1080p".to_string(),
            folder_path: "Severance".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: MonitorNewItems::All,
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
        .expect("create series target");

    for path in [
        "/radarr/api/v3/system/status",
        "/radarr/api/v3/rootfolder",
        "/radarr/api/v3/qualityprofile",
        "/radarr/api/v3/tag",
        "/radarr/api/v3/moviefile",
        "/radarr/api/v3/exclusions",
        "/radarr/api/v3/history?sortKey=date&sortDirection=descending",
        "/radarr/api/v3/blocklist?sortKey=date&sortDirection=descending",
        "/radarr/api/v3/queue",
        "/radarr/api/v3/queue/status",
        "/sonarr/api/v3/calendar",
    ] {
        let (st, body) = send_json(&env.app, Method::GET, path, Some(&env.api_key), None).await;
        assert_eq!(st, StatusCode::OK, "GET {path} failed: {body}");
    }

    let (movies_st, movies_body) = send_json(
        &env.app,
        Method::GET,
        "/radarr/api/v3/movie",
        Some(&env.api_key),
        None,
    )
    .await;
    assert_eq!(movies_st, StatusCode::OK);
    assert!(movies_body.to_string().contains("Arrival"));

    let (series_st, series_body) = send_json(
        &env.app,
        Method::GET,
        "/sonarr/api/v3/series",
        Some(&env.api_key),
        None,
    )
    .await;
    assert_eq!(series_st, StatusCode::OK);
    assert!(series_body.to_string().contains("Severance"));
    let sonarr_series_id = series_body[0]["id"].as_i64().expect("series id");

    let (ep_st, ep_body) = send_json(
        &env.app,
        Method::GET,
        &format!("/sonarr/api/v3/episode?seriesId={sonarr_series_id}"),
        Some(&env.api_key),
        None,
    )
    .await;
    assert_eq!(ep_st, StatusCode::OK, "episode body: {ep_body}");
    assert_eq!(ep_body.as_array().map(Vec::len), Some(2));

    env.cleanup().await;
}

#[tokio::test]
async fn postgres_parity_scanner_and_importer_http() {
    let Some(env) = boot_admin_env_on_postgres_when_configured("scan_imp").await else {
        return;
    };

    let movies_root = env._dir.path().join("movies");
    let movie_dir = movies_root.join("Amelie (2001)");
    std::fs::create_dir_all(&movie_dir).unwrap();
    let video_path = movie_dir.join("Amélie (2001) [1080p].mkv");
    std::fs::write(&video_path, b"dummy-mkv-bytes-for-pg-parity").unwrap();

    let (lib_id, rf_id) = create_library_via_api(
        &env,
        "PG Scan Movies",
        "movie",
        &movies_root.to_string_lossy(),
    )
    .await;

    let movie = env
        .runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Amélie".to_string(),
            year: Some(2001),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(122),
            content_rating: Some("R".to_string()),
            original_language: Some("fr".to_string()),
            collection_id: None,
            in_cinemas_date: Some("2001-04-25".to_string()),
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "194".to_string())],
            aliases: vec![],
            genres: vec!["Comedy".to_string()],
            synced_now: true,
        })
        .await
        .expect("upsert movie");
    let target = env
        .runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie.id,
            library_id: lib_id,
            root_folder_id: rf_id,
            label: "1080p".to_string(),
            folder_path: "Amelie (2001)".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: MonitorNewItems::All,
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
        .expect("create target");
    let target_id = target.summary.id;

    let report = env
        .runtime
        .scanner
        .scan_target(target_id, ScanOptions::default(), CancellationToken::new())
        .await
        .expect("scan_target on postgres");
    assert_eq!(report.files_added, 1, "expected 1 discovered file: {report:?}");

    let detail = env
        .runtime
        .targets
        .get_target(target_id)
        .await
        .expect("get target after scan");
    assert_eq!(detail.summary.file_count, 1);
    assert_eq!(detail.files.len(), 1);
    assert!(detail.files[0].relative_path.contains("Amélie"));

    let (preview_st, preview_body) = send_json(
        &env.app,
        Method::GET,
        &format!("/api/v1/media-management/organize/preview/{target_id}"),
        Some(&env.api_key),
        None,
    )
    .await;
    assert_eq!(preview_st, StatusCode::OK, "preview body: {preview_body}");
    assert_eq!(preview_body.as_array().map(Vec::len), Some(1));

    let (apply_st, apply_body) = send_json(
        &env.app,
        Method::POST,
        &format!("/api/v1/media-management/organize/apply/{target_id}"),
        Some(&env.api_key),
        None,
    )
    .await;
    assert_eq!(apply_st, StatusCode::ACCEPTED, "apply body: {apply_body}");
    assert!(apply_body["job_id"].as_str().is_some());

    env.cleanup().await;
}

#[tokio::test]
async fn postgres_parity_target_relocation_http_and_replace_existing() {
    let Some(env) = boot_admin_env_on_postgres_when_configured("reloc_http").await else {
        return;
    };

    let root_a = env._dir.path().join("movies_a");
    let root_b = env._dir.path().join("movies_b");
    std::fs::create_dir_all(&root_a).unwrap();
    std::fs::create_dir_all(&root_b).unwrap();
    let (lib_a, rf_a) = create_library_via_api(
        &env,
        "PG Reloc A",
        "movie",
        &root_a.to_string_lossy(),
    )
    .await;
    let (lib_b, rf_b) = create_library_via_api(
        &env,
        "PG Reloc B",
        "movie",
        &root_b.to_string_lossy(),
    )
    .await;

    let movie = env
        .runtime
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
            in_cinemas_date: Some("2017-10-06".to_string()),
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "335984".to_string())],
            aliases: vec![],
            genres: vec!["Science Fiction".to_string()],
            synced_now: true,
        })
        .await
        .expect("upsert movie");

    let t_a = env
        .runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie.id,
            library_id: lib_a,
            root_folder_id: rf_a,
            label: "1080p".to_string(),
            folder_path: "Blade Runner 2049 (2017)".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: MonitorNewItems::All,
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
        .expect("create target a");
    let t_b = env
        .runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie.id,
            library_id: lib_b,
            root_folder_id: rf_b,
            label: "1080p".to_string(),
            folder_path: "Blade Runner 2049 (2017)".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: MonitorNewItems::All,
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
        .expect("create target b");

    // Negative HTTP validation: invalid tags / colliding Fail move return 400 / 409.
    let (bad_st, _) = send_json(
        &env.app,
        Method::POST,
        &format!("/api/v1/targets/{}/move", t_a.summary.id),
        Some(&env.api_key),
        Some(json!({
            "dest_library_id": lib_b.to_string(),
            "dest_root_folder_id": rf_b.to_string(),
            "new_tag_ids": ["999999999"],
            "collision_action": { "action": "keep_both" }
        })),
    )
    .await;
    assert_eq!(bad_st, StatusCode::BAD_REQUEST);

    let (conflict_st, _) = send_json(
        &env.app,
        Method::POST,
        &format!("/api/v1/targets/{}/move", t_a.summary.id),
        Some(&env.api_key),
        Some(json!({
            "dest_library_id": lib_b.to_string(),
            "dest_root_folder_id": rf_b.to_string(),
            "collision_action": { "action": "fail" }
        })),
    )
    .await;
    assert_eq!(conflict_st, StatusCode::CONFLICT);

    // Valid ReplaceExisting move queues (202), and duplicate in-flight move rejects with 409.
    let (ok_st, ok_body) = send_json(
        &env.app,
        Method::POST,
        &format!("/api/v1/targets/{}/move", t_a.summary.id),
        Some(&env.api_key),
        Some(json!({
            "dest_library_id": lib_b.to_string(),
            "dest_root_folder_id": rf_b.to_string(),
            "collision_action": {
                "action": "replace_existing",
                "replace_target_id": t_b.summary.id.to_string()
            }
        })),
    )
    .await;
    assert_eq!(ok_st, StatusCode::ACCEPTED, "move body: {ok_body}");

    let (dup_st, _) = send_json(
        &env.app,
        Method::POST,
        &format!("/api/v1/targets/{}/move", t_a.summary.id),
        Some(&env.api_key),
        Some(json!({
            "dest_library_id": lib_b.to_string(),
            "dest_root_folder_id": rf_b.to_string(),
            "collision_action": { "action": "keep_both" }
        })),
    )
    .await;
    assert_eq!(dup_st, StatusCode::CONFLICT);

    // Execute ReplaceExisting end-to-end on live PostgreSQL.
    let moved = env
        .runtime
        .targets
        .move_target(
            MoveTargetRequest {
                version_target_id: t_a.summary.id,
                dest_library_id: lib_b,
                dest_root_folder_id: rf_b,
                dest_folder_path: None,
                new_label: None,
                new_edition: None,
                new_tag_ids: None,
                move_files: false,
                collision_action: MoveCollisionAction::ReplaceExisting {
                    replace_target_id: t_b.summary.id,
                },
                routing_mode: None,
                routed_by_rule_id: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect("ReplaceExisting move_target on postgres");
    assert_eq!(moved.new_library_id, lib_b);
    assert_eq!(moved.new_root_folder_id, rf_b);
    assert_eq!(moved.replaced_target_id, Some(t_b.summary.id));

    let replaced_err = env
        .runtime
        .targets
        .get_target(t_b.summary.id)
        .await
        .expect_err("replaced target must be deleted");
    assert!(
        matches!(replaced_err, CoreError::NotFound(_)),
        "expected NotFound for replaced target, got {replaced_err:?}"
    );

    env.cleanup().await;
}

#[tokio::test]
async fn postgres_parity_routing_rules_and_reconcile_http() {
    let Some(env) = boot_admin_env_on_postgres_when_configured("rout_http").await else {
        return;
    };

    let root_a = env._dir.path().join("rout_a");
    let root_b = env._dir.path().join("rout_b");
    std::fs::create_dir_all(&root_a).unwrap();
    std::fs::create_dir_all(&root_b).unwrap();
    let (lib_a, rf_a) =
        create_library_via_api(&env, "PG Rout A", "movie", &root_a.to_string_lossy()).await;
    let (lib_b, rf_b) =
        create_library_via_api(&env, "PG Rout B", "movie", &root_b.to_string_lossy()).await;

    let series = env
        .runtime
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "PG Routing Series".to_string(),
            year: Some(2024),
            overview: None,
            status: Some("continuing".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(45),
            content_rating: Some("TV-14".to_string()),
            original_language: Some("en".to_string()),
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: None,
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::TmdbTv, "991001".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .expect("upsert series");

    // 1. Empty and duplicate reorder rejected with 400.
    let (empty_st, _) = send_json(
        &env.app,
        Method::PUT,
        "/api/v1/routing/rules/reorder",
        Some(&env.api_key),
        Some(json!({ "rule_ids": [] })),
    )
    .await;
    assert_eq!(empty_st, StatusCode::BAD_REQUEST);

    // 2. Evaluate media_type mismatch rejected with 400.
    let (mismatch_st, _) = send_json(
        &env.app,
        Method::POST,
        "/api/v1/routing/evaluate",
        Some(&env.api_key),
        Some(json!({
            "stage": "reconcile",
            "media_type": "movie",
            "media_item_id": series.id.to_string()
        })),
    )
    .await;
    assert_eq!(mismatch_st, StatusCode::BAD_REQUEST);

    // 3. Preview unknown library returns 404.
    let (nf_st, _) = send_json(
        &env.app,
        Method::GET,
        "/api/v1/routing/reconcile/preview?library_id=999999999",
        Some(&env.api_key),
        None,
    )
    .await;
    assert_eq!(nf_st, StatusCode::NOT_FOUND);

    // 4. Conflicting replace chain in apply returns 400.
    let (chain_st, _) = send_json(
        &env.app,
        Method::POST,
        "/api/v1/routing/reconcile/apply",
        Some(&env.api_key),
        Some(json!({
            "items": [
                {
                    "version_target_id": "1",
                    "dest_library_id": lib_b.to_string(),
                    "dest_root_folder_id": rf_b.to_string(),
                    "collision_action": { "action": "replace_existing", "replace_target_id": "2" },
                    "move_files": false
                },
                {
                    "version_target_id": "2",
                    "dest_library_id": lib_a.to_string(),
                    "dest_root_folder_id": rf_a.to_string(),
                    "collision_action": { "action": "fail" },
                    "move_files": false
                }
            ]
        })),
    )
    .await;
    assert_eq!(chain_st, StatusCode::BAD_REQUEST);

    // 5. Valid apply queues 202 and duplicate active batch rejects 409.
    let (ok_st, _) = send_json(
        &env.app,
        Method::POST,
        "/api/v1/routing/reconcile/apply",
        Some(&env.api_key),
        Some(json!({
            "items": [{
                "version_target_id": "1",
                "dest_library_id": lib_b.to_string(),
                "dest_root_folder_id": rf_b.to_string(),
                "collision_action": { "action": "fail" },
                "move_files": false
            }]
        })),
    )
    .await;
    assert_eq!(ok_st, StatusCode::ACCEPTED);
    let (dup_st, _) = send_json(
        &env.app,
        Method::POST,
        "/api/v1/routing/reconcile/apply",
        Some(&env.api_key),
        Some(json!({
            "items": [{
                "version_target_id": "1",
                "dest_library_id": lib_a.to_string(),
                "dest_root_folder_id": rf_a.to_string(),
                "collision_action": { "action": "fail" },
                "move_files": false
            }]
        })),
    )
    .await;
    assert_eq!(dup_st, StatusCode::CONFLICT);

    env.cleanup().await;
}

#[tokio::test]
async fn postgres_parity_catalog_rematch_merge_and_validation_http() {
    let Some(env) = boot_admin_env_on_postgres_when_configured("cat_mrg").await else {
        return;
    };

    // Negative HTTP validation: non-positive IDs reject with 400.
    for (method, path, body) in [
        (Method::GET, "/api/v1/library/unmatched?library_id=0", None),
        (Method::GET, "/api/v1/library/unmatched/count?library_id=-1", None),
        (Method::POST, "/api/v1/media/0/refresh-metadata", None),
        (
            Method::POST,
            "/api/v1/media/0/rematch",
            Some(json!({ "tmdb_id": 603 })),
        ),
        (
            Method::POST,
            "/api/v1/files/0/assign-episodes",
            Some(json!({ "episode_ids": [] })),
        ),
    ] {
        let (st, _) = send_json(&env.app, method, path, Some(&env.api_key), body).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "expected 400 for {path}");
    }

    // Exercise rematch hook metadata sync & unlink on live PostgreSQL 17 with populated
    // `media_requests` and `import_list_managed_targets` rows (verifying real FOR UPDATE/UPDATE/DELETE).
    let rf_dir = env._dir.path().join("movies-pg-rematch");
    std::fs::create_dir_all(&rf_dir).expect("create rf_dir");
    let lib = env
        .runtime
        .libraries
        .create(marquee_core::CreateLibraryInput {
            name: "PG Rematch Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: marquee_domain::ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            root_folders: vec![rf_dir.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .expect("create library");
    let movie = env
        .runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "PG Rematch Film".to_string(),
            year: Some(2024),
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
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "991234".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .expect("upsert movie");
    let vt = env
        .runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie.id,
            library_id: lib.id,
            root_folder_id: lib.root_folders[0].id,
            label: "1080p".to_string(),
            folder_path: "PG Rematch Film (2024)".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: MonitorNewItems::All,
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
        .expect("create target");

    use marquee_core::TargetLifecycleHook;
    use marquee_core::import_lists::ImportListTargetLifecycleHook;
    use marquee_core::requests::RequestTargetLifecycleHook;
    use marquee_db::entities::{
        import_list_managed_targets, import_lists, media_requests, quality_profiles, users,
    };
    use marquee_db::migration::sea_orm::{ActiveModelTrait, EntityTrait, Set};

    let (req_id, list_id) = env
        .runtime
        .db
        .write_tx_retry(|tx| {
            let now = chrono::Utc::now().fixed_offset();
            let mid = movie.id.as_i64();
            let vt_i = vt.summary.id.as_i64();
            let lib_i = lib.id.as_i64();
            Box::pin(async move {
                let qp_id = quality_profiles::Entity::find()
                    .one(tx)
                    .await?
                    .expect("bootstrapped profile")
                    .id;
                let user = users::ActiveModel {
                    id: Set(uuid::Uuid::new_v4().to_string()),
                    username: Set("pg-hook-user".to_string()),
                    disabled: Set(false),
                    preferences_json: Set("{}".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let req = media_requests::ActiveModel {
                    user_id: Set(user.id),
                    media_type: Set("movie".to_string()),
                    tmdb_id: Set(991234),
                    title: Set("PG Rematch Film".to_string()),
                    quality_profile_id: Set(qp_id),
                    status: Set("processing".to_string()),
                    source: Set("manual".to_string()),
                    monitor_future_seasons: Set(false),
                    media_item_id: Set(Some(mid)),
                    version_target_id: Set(Some(vt_i)),
                    target_library_id: Set(Some(lib_i)),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let list = import_lists::ActiveModel {
                    name: Set("PG Hook List".to_string()),
                    provider: Set("tmdb".to_string()),
                    enabled: Set(true),
                    action: Set("add_to_library".to_string()),
                    media_filter: Set("movie".to_string()),
                    config_json: Set("{}".to_string()),
                    show_on_discover: Set(false),
                    discover_sort_order: Set(0),
                    monitored: Set(true),
                    search_on_add: Set(false),
                    max_items_per_sync: Set(100),
                    sync_interval_minutes: Set(60),
                    shared_with_users: Set(false),
                    sync_level: Set("remove_and_keep_files".to_string()),
                    last_item_count: Set(0),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                import_list_managed_targets::ActiveModel {
                    import_list_id: Set(list.id),
                    version_target_id: Set(vt_i),
                    media_type: Set("movie".to_string()),
                    tmdb_id: Set(991234),
                    added_at: Set(now),
                }
                .insert(tx)
                .await?;
                Ok::<_, CoreError>((req.id, list.id))
            })
        })
        .await
        .expect("seed request & provenance on postgres");

    env.runtime
        .db
        .write_tx_retry(|tx| {
            let mid = movie.id;
            Box::pin(async move {
                let req_evs = RequestTargetLifecycleHook
                    .on_media_rematched_tx(tx, mid, Some(995678), None)
                    .await?;
                assert_eq!(req_evs.len(), 1);
                let _ = ImportListTargetLifecycleHook
                    .on_media_rematched_tx(tx, mid, Some(995678), None)
                    .await?;
                Ok::<_, CoreError>(())
            })
        })
        .await
        .expect("rematch hooks on postgres");

    let req_after = media_requests::Entity::find_by_id(req_id)
        .one(env.runtime.db.read().conn())
        .await
        .expect("read request")
        .expect("request exists");
    assert_eq!(req_after.status, "failed");
    assert_eq!(req_after.media_item_id, None);
    assert_eq!(req_after.version_target_id, None);
    let prov_after =
        import_list_managed_targets::Entity::find_by_id((list_id, vt.summary.id.as_i64()))
            .one(env.runtime.db.read().conn())
            .await
            .expect("read provenance");
    assert!(prov_after.is_none(), "stale provenance must be deleted on PG");

    env.cleanup().await;
}

#[tokio::test]
async fn postgres_parity_http_metadata_cache_etag_and_prune() {
    use chrono::Duration;
    use marquee_core::http_cache::{load_cached_etag, prune_expired, store_cached_etag};
    use marquee_db::entities::http_metadata_cache;
    use marquee_db::migration::sea_orm::{EntityTrait, Set};

    let Some(env) = boot_admin_env_on_postgres_when_configured("http_cache").await else {
        return;
    };

    // Upsert & update ETag via PostgreSQL OnConflict.
    store_cached_etag(&env.runtime.db, "pg:etag:1", "\"v1\"", Duration::hours(1))
        .await
        .expect("store v1");
    assert_eq!(
        load_cached_etag(&env.runtime.db, "pg:etag:1")
            .await
            .expect("load v1")
            .as_deref(),
        Some("\"v1\"")
    );
    store_cached_etag(&env.runtime.db, "pg:etag:1", "\"v2\"", Duration::hours(1))
        .await
        .expect("update v2");
    assert_eq!(
        load_cached_etag(&env.runtime.db, "pg:etag:1")
            .await
            .expect("load v2")
            .as_deref(),
        Some("\"v2\"")
    );

    // Invalid or oversized (>255 bytes) ETag clears previously stored stale row on PostgreSQL.
    store_cached_etag(&env.runtime.db, "pg:etag:1", "bad\tvalue", Duration::hours(1))
        .await
        .expect("clear invalid");
    assert_eq!(
        load_cached_etag(&env.runtime.db, "pg:etag:1")
            .await
            .expect("load cleared"),
        None
    );
    let etag_256 = "a".repeat(256);
    store_cached_etag(&env.runtime.db, "pg:etag:256", "\"keep\"", Duration::hours(1))
        .await
        .expect("store live row");
    store_cached_etag(&env.runtime.db, "pg:etag:256", &etag_256, Duration::hours(1))
        .await
        .expect("clear oversized");
    assert_eq!(
        load_cached_etag(&env.runtime.db, "pg:etag:256")
            .await
            .expect("load oversized cleared"),
        None
    );

    // Keep one non-expired row alive while pruning an expired TIMESTAMPTZ row.
    store_cached_etag(&env.runtime.db, "pg:etag:live", "\"live\"", Duration::hours(1))
        .await
        .expect("store surviving row");
    let now = chrono::Utc::now().fixed_offset();
    env.runtime
        .db
        .write_tx_retry(|tx| {
            Box::pin(async move {
                http_metadata_cache::Entity::insert(http_metadata_cache::ActiveModel {
                    cache_key: Set("pg:etag:expired".to_string()),
                    etag: Set(Some("\"old\"".to_string())),
                    payload_json: Set("{}".to_string()),
                    expires_at: Set(now - Duration::minutes(5)),
                    updated_at: Set(now - Duration::minutes(10)),
                })
                .exec_without_returning(tx)
                .await?;
                Ok::<_, CoreError>(())
            })
        })
        .await
        .expect("seed expired row");
    let pruned = prune_expired(&env.runtime.db, &CancellationToken::new())
        .await
        .expect("prune expired");
    assert_eq!(pruned, 1);
    assert_eq!(
        load_cached_etag(&env.runtime.db, "pg:etag:live")
            .await
            .expect("load live row after prune")
            .as_deref(),
        Some("\"live\"")
    );

    env.cleanup().await;
}

#[tokio::test]
async fn postgres_parity_artwork_stats_clear_and_eviction() {
    use marquee_db::entities::media_artwork;
    use marquee_db::migration::sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};

    let Some(env) = boot_admin_env_on_postgres_when_configured("art_stats").await else {
        return;
    };

    let movie = env
        .runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "PG Artwork Stats Film".to_string(),
            year: Some(2025),
            overview: None,
            status: Some("released".to_string()),
            poster_url: Some("https://img.example/pg-poster.jpg".to_string()),
            backdrop_url: Some("https://img.example/pg-fanart.jpg".to_string()),
            runtime_mins: Some(110),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "998812".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .expect("upsert movie");

    let now = chrono::Utc::now().fixed_offset();
    env.runtime
        .db
        .write_tx_retry(|tx| {
            let mid = movie.id.as_i64();
            Box::pin(async move {
                let p = media_artwork::Entity::find()
                    .filter(media_artwork::Column::MediaItemId.eq(mid))
                    .filter(media_artwork::Column::Kind.eq("poster"))
                    .one(tx)
                    .await?
                    .expect("poster slot");
                let mut pa: media_artwork::ActiveModel = p.into();
                pa.state = Set("cached".to_string());
                pa.content_hash = Set(Some("deadbeef".to_string()));
                pa.byte_size = Set(2048);
                pa.cached_at = Set(Some(now));
                pa.update(tx).await?;
                Ok::<_, CoreError>(())
            })
        })
        .await
        .expect("seed cached artwork row");

    // C1 regression: SUM(BIGINT) on PostgreSQL returns NUMERIC unless cast to BIGINT.
    let stats = env.runtime.artwork.stats().await.expect("artwork stats on PG");
    assert_eq!(stats.cached_items, 1);
    assert_eq!(stats.pending_items, 1);
    assert_eq!(stats.total_bytes, 2048);

    // Verify DB-first enforce_soft_max_mb on live PostgreSQL 17.
    env.runtime
        .db
        .write_tx_retry(|tx| {
            let mid = movie.id.as_i64();
            Box::pin(async move {
                let p = media_artwork::Entity::find()
                    .filter(media_artwork::Column::MediaItemId.eq(mid))
                    .filter(media_artwork::Column::Kind.eq("poster"))
                    .one(tx)
                    .await?
                    .expect("poster slot");
                let mut pa: media_artwork::ActiveModel = p.into();
                pa.byte_size = Set(2 * 1024 * 1024);
                pa.update(tx).await?;
                Ok::<_, CoreError>(())
            })
        })
        .await
        .expect("inflate byte_size");
    let evicted = env
        .runtime
        .artwork
        .enforce_soft_max_mb(1, &CancellationToken::new())
        .await
        .expect("enforce_soft_max_mb on PG");
    assert_eq!(evicted, 1);

    // Chunked clear_cache resets rows cleanly on PG 17.
    let cleared = env
        .runtime
        .artwork
        .clear_cache()
        .await
        .expect("clear_cache on PG");
    assert_eq!(cleared, 2);
    let stats_after = env
        .runtime
        .artwork
        .stats()
        .await
        .expect("artwork stats after clear");
    assert_eq!(stats_after.cached_items, 0);
    assert_eq!(stats_after.pending_items, 2);
    assert_eq!(stats_after.total_bytes, 0);

    env.cleanup().await;
}
