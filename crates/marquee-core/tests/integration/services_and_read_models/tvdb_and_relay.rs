//! Integration tests for Marquee Metadata Relay resolution and TVDB-first TV/Anime workflows.
//!
//! Verifies keyless relay defaults, BYOK precedence, disable toggle, and end-to-end TVDB-only
//! scanning, lookup, refresh, unmatched detection, rematching, and `MetadataRefreshJobHandler`.

use std::sync::Arc;

use marquee_core::{
    AppRuntime, CreateLibraryInput, EnqueueJobRequest, JOB_METADATA_REFRESH, MetadataSettings,
    ScanOptions, SecretKey, UpdateMetadataSettingsInput, UpsertMovieInput, UpsertSeriesInput,
    connect_migrate_and_bootstrap,
};
use marquee_domain::naming::MediaManagementConfig;
use marquee_domain::{
    EpisodeOrdering, ExternalIdProvider, MediaType, MinimumAvailability, MonitorPreset, QueueClass,
    ScanLabelMode, ScanProfileMode, SeriesType,
};
use marquee_integrations::HttpClientFactory;
use serde_json::json;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn boot_runtime_with_relay(db_name: &str, relay_url: Option<String>) -> (Arc<AppRuntime>, TempDir) {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join(db_name);
    let url = format!("sqlite://{}?mode=rwc", db_path.display());
    let db = connect_migrate_and_bootstrap(&url)
        .await
        .expect("connect_migrate_and_bootstrap");
    let key = Arc::new(SecretKey::ephemeral_for_tests());
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).expect("create data dir");
    let runtime = Arc::new(AppRuntime::with_options_and_relay(
        db,
        key.clone(),
        key.source,
        HttpClientFactory::new_default(),
        data_dir,
        relay_url,
    ));
    let mut cfg = MediaManagementConfig::preset_trash();
    cfg.use_ffprobe = false;
    runtime
        .importer
        .update_media_management_config(cfg)
        .await
        .expect("disable ffprobe");
    (runtime, dir)
}

#[tokio::test]
async fn relay_mode_defaults_byok_precedence_and_disable_toggle() {
    let relay_server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/3/configuration"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "images": { "base_url": "https://image.tmdb.org/t/p/" }
        })))
        .mount(&relay_server)
        .await;

    Mock::given(method("GET"))
        .and(path("/v4/languages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "data": [{ "id": "eng", "name": "English" }]
        })))
        .mount(&relay_server)
        .await;

    let (runtime, _dir) =
        boot_runtime_with_relay("relay_defaults.db", Some(relay_server.uri())).await;

    // Fresh install with relay enabled defaults to relay mode and tvdb_aired ordering.
    let view = runtime.settings.get_metadata().await.expect("get_metadata");
    assert!(view.relay_available);
    assert!(view.settings.use_marquee_relay);
    assert_eq!(view.tmdb_mode, "relay");
    assert_eq!(view.tvdb_mode, "relay");
    assert_eq!(view.settings.default_episode_ordering, "tvdb_aired");
    assert_eq!(
        runtime.settings.default_episode_ordering().await,
        EpisodeOrdering::TvdbAired
    );

    // Keyless connectivity tests hit the relay without personal keys.
    let tmdb_test = runtime
        .settings
        .test_tmdb_with_url(None, None)
        .await
        .expect("relay tmdb test");
    assert_eq!(tmdb_test.token_type, "relay");

    let tvdb_test = runtime
        .settings
        .test_tvdb_with_url(None, None, None)
        .await
        .expect("relay tvdb test");
    assert_eq!(tvdb_test.mode, "relay");

    // BYOK takes precedence over built-in relay for TVDB while TMDB remains on relay.
    let updated = runtime
        .settings
        .update_metadata(UpdateMetadataSettingsInput {
            settings: view.settings.clone(),
            tmdb_api_key: None,
            tvdb_api_key: Some(secrecy::SecretString::from("personal-tvdb-key".to_string())),
            tvdb_pin: None,
            mdblist_api_key: None,
            trakt_client_secret: None,
        })
        .await
        .expect("save personal tvdb key");
    assert_eq!(updated.tvdb_mode, "api_key");
    assert_eq!(updated.tmdb_mode, "relay");
    assert!(updated.has_tvdb_api_key);

    // Disabling use_marquee_relay disables unkeyed TMDB while keeping keyed TVDB active.
    let mut disabled_relay = updated.settings.clone();
    disabled_relay.use_marquee_relay = false;
    let after_disable = runtime
        .settings
        .update_metadata(UpdateMetadataSettingsInput {
            settings: disabled_relay,
            tmdb_api_key: None,
            tvdb_api_key: None,
            tvdb_pin: None,
            mdblist_api_key: None,
            trakt_client_secret: None,
        })
        .await
        .expect("disable relay");
    assert_eq!(after_disable.tmdb_mode, "disabled");
    assert_eq!(after_disable.tvdb_mode, "api_key");
    assert!(runtime.settings.test_tmdb_with_url(None, None).await.is_err());
    // Stored personal TVDB key remains configured even with relay disabled.
    assert!(after_disable.has_tvdb_api_key);
}

#[tokio::test]
async fn tvdb_only_series_scan_lookup_refresh_unmatched_rematch_and_job() {
    let relay_server = MockServer::start().await;

    // TMDB is intentionally unavailable on this relay (503) to prove TVDB-only operation.
    Mock::given(method("GET"))
        .and(path("/3/configuration"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&relay_server)
        .await;

    // TVDB Breaking Bad (81189) extended + episodes
    Mock::given(method("GET"))
        .and(path("/v4/series/81189/extended"))
        .and(query_param("meta", "translations"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "data": {
                "id": 81189,
                "name": "Breaking Bad",
                "firstAired": "2008-01-20",
                "year": "2008",
                "averageRuntime": 47,
                "status": { "name": "Ended" },
                "originalNetwork": { "name": "AMC" },
                "genres": [{ "name": "Drama" }, { "name": "Crime" }],
                "contentRatings": [{ "name": "TV-MA", "country": "usa" }],
                "artworks": [
                    { "type": 2, "image": "/banners/posters/81189.jpg", "language": "eng", "score": 9000 },
                    { "type": 3, "image": "/banners/fanart/81189.jpg", "language": null, "score": 8000 }
                ],
                "remoteIds": [
                    { "id": "tt0903747", "sourceName": "IMDB" },
                    { "id": "1396", "sourceName": "TheMovieDB.com" }
                ],
                "seasons": [
                    { "number": 1, "name": "Season 1", "type": { "type": "official" } }
                ],
                "translations": {
                    "nameTranslations": [{ "language": "eng", "name": "Breaking Bad" }],
                    "overviewTranslations": [{ "language": "eng", "overview": "A high school chemistry teacher turns to cooking meth." }]
                }
            }
        })))
        .mount(&relay_server)
        .await;

    Mock::given(method("GET"))
        .and(path("/v4/series/81189/episodes/default"))
        .and(query_param("page", "0"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "data": {
                "episodes": [
                    {
                        "id": 349232,
                        "name": "Pilot",
                        "overview": "Walter White begins his new life.",
                        "aired": "2008-01-20",
                        "runtime": 58,
                        "seasonNumber": 1,
                        "number": 1,
                        "absoluteNumber": 1
                    },
                    {
                        "id": 349233,
                        "name": "Cat's in the Bag...",
                        "overview": "Walt and Jesse clean up.",
                        "aired": "2008-01-27",
                        "runtime": 48,
                        "seasonNumber": 1,
                        "number": 2,
                        "absoluteNumber": 2
                    }
                ]
            },
            "links": { "next": null }
        })))
        .mount(&relay_server)
        .await;

    // TVDB search for Breaking Bad
    Mock::given(method("GET"))
        .and(path("/v4/search"))
        .and(query_param("query", "breaking bad"))
        .and(query_param("type", "series"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "data": [{
                "tvdb_id": "81189",
                "name": "Breaking Bad",
                "year": "2008",
                "overview": "Chemistry teacher turns criminal.",
                "image_url": "/banners/posters/81189.jpg",
                "remote_ids": [
                    { "id": "tt0903747", "sourceName": "IMDB" },
                    { "id": "1396", "sourceName": "TheMovieDB.com" }
                ]
            }]
        })))
        .mount(&relay_server)
        .await;

    // TVDB Better Call Saul (273181) for rematch verification
    Mock::given(method("GET"))
        .and(path("/v4/series/273181/extended"))
        .and(query_param("meta", "translations"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "data": {
                "id": 273181,
                "name": "Better Call Saul",
                "firstAired": "2015-02-08",
                "year": "2015",
                "averageRuntime": 47,
                "status": { "name": "Ended" },
                "originalNetwork": { "name": "AMC" },
                "genres": [{ "name": "Drama" }],
                "remoteIds": [
                    { "id": "tt3032476", "sourceName": "IMDB" },
                    { "id": "60059", "sourceName": "TheMovieDB.com" }
                ],
                "seasons": [
                    { "number": 1, "name": "Season 1", "type": { "type": "official" } }
                ]
            }
        })))
        .mount(&relay_server)
        .await;

    Mock::given(method("GET"))
        .and(path("/v4/series/273181/episodes/default"))
        .and(query_param("page", "0"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "data": {
                "episodes": [{
                    "id": 500001,
                    "name": "Uno",
                    "aired": "2015-02-08",
                    "runtime": 53,
                    "seasonNumber": 1,
                    "number": 1,
                    "absoluteNumber": 1
                }]
            },
            "links": { "next": null }
        })))
        .mount(&relay_server)
        .await;

    Mock::given(method("GET"))
        .and(path("/v4/updates"))
        .and(query_param("type", "series"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "data": [{
                "entityType": "series",
                "method": "update",
                "recordId": 81189,
                "timeStamp": 1700000500
            }],
            "links": { "next": null }
        })))
        .mount(&relay_server)
        .await;

    // Boot WITHOUT global relay; configure ONLY custom keyless TVDB mirror URL (zero TMDB configured).
    let (runtime, dir) = boot_runtime_with_relay("tvdb_only.db", None).await;
    let settings = MetadataSettings {
        use_marquee_relay: false,
        tvmaze_enabled: false,
        tvdb_base_url: format!("{}/v4", relay_server.uri()),
        default_episode_ordering: "tvdb_aired".to_string(),
        ..Default::default()
    };
    let meta = runtime
        .settings
        .update_metadata(UpdateMetadataSettingsInput {
            settings,
            tmdb_api_key: None,
            tvdb_api_key: None,
            tvdb_pin: None,
            mdblist_api_key: None,
            trakt_client_secret: None,
        })
        .await
        .expect("configure tvdb-only mirror");
    assert_eq!(meta.tmdb_mode, "disabled");
    assert_eq!(meta.tvdb_mode, "custom_relay");

    // 1. Scan a TV library with embedded {tvdb-81189} folder.
    let tv_root = dir.path().join("tv");
    let show_dir = tv_root.join("Breaking Bad (2008) {tvdb-81189}").join("Season 01");
    std::fs::create_dir_all(&show_dir).unwrap();
    std::fs::write(show_dir.join("Breaking.Bad.S01E01.1080p.WEB-DL.mkv"), b"fake video").unwrap();

    let lib = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "TV Shows".to_string(),
            media_type: MediaType::Series,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: true,
            enabled: true,
            is_default: true,
            root_folders: vec![tv_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .expect("create tv library");

    let report = runtime
        .scanner
        .scan_library(lib.id, ScanOptions::default(), CancellationToken::new())
        .await
        .expect("scan tv library");
    assert_eq!(report.items_discovered, 1);

    // 2. Verify unmatched list is empty (TVDB external ID counts as matched for Series/Anime).
    let unmatched = runtime
        .catalog
        .list_unmatched(Some(lib.id))
        .await
        .expect("list unmatched");
    assert!(
        unmatched.unmatched_items.is_empty(),
        "TVDB-matched series should not appear as unmatched: {:?}",
        unmatched.unmatched_items
    );

    // 3. Lookup Breaking Bad via TVDB and confirm local_media_item_id is populated.
    let hits = runtime
        .read_models
        .lookup_series(Some("Breaking Bad"), None, None, None)
        .await
        .expect("lookup series");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].tvdb_id, Some(81189));
    assert_eq!(hits[0].tmdb_id, Some(1396));
    let bb_id = hits[0]
        .local_media_item_id
        .expect("local_media_item_id should be linked by tvdb_id");

    let detail = runtime.catalog.get_item(bb_id).await.expect("get breaking bad");
    assert_eq!(detail.title, "Breaking Bad");
    assert_eq!(detail.status, "ended");
    assert_eq!(
        detail.series_details.as_ref().map(|s| s.episode_ordering),
        Some(EpisodeOrdering::TvdbAired)
    );
    assert_eq!(
        detail.series_details.as_ref().and_then(|s| s.network_name.as_deref()),
        Some("AMC")
    );
    assert_eq!(detail.seasons.len(), 1);
    assert_eq!(detail.seasons[0].episodes.len(), 2);
    assert!(detail.external_ids.iter().any(|e| {
        e.provider == ExternalIdProvider::Tvdb && e.external_id == "81189"
    }));
    assert!(detail.external_ids.iter().any(|e| {
        e.provider == ExternalIdProvider::TmdbTv && e.external_id == "1396"
    }));
    assert!(detail.external_ids.iter().any(|e| {
        e.provider == ExternalIdProvider::Imdb && e.external_id == "tt0903747"
    }));

    // 4. Create an unmatched placeholder series and rematch it strictly by tvdb_id.
    let placeholder = runtime
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Unknown Lawyer Show".to_string(),
            year: Some(2015),
            overview: None,
            status: None,
            poster_url: None,
            backdrop_url: None,
            runtime_mins: None,
            content_rating: None,
            original_language: None,
            network_name: None,
            series_type: SeriesType::Standard,
            episode_ordering: EpisodeOrdering::TvdbAired,
            broadcast_type: None,
            tmdb_episode_group_id: None,
            external_ids: vec![],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .expect("create placeholder");

    let rematched = runtime
        .catalog
        .rematch_media_item_by_external_id(
            placeholder.id,
            None,
            Some(273181),
            false,
            Some(&runtime.quality),
            &runtime.settings,
            None,
        )
        .await
        .expect("rematch by tvdb_id");
    assert_eq!(rematched.title, "Better Call Saul");
    assert_eq!(rematched.seasons.len(), 1);
    assert_eq!(rematched.seasons[0].episodes.len(), 1);
    assert!(rematched.external_ids.iter().any(|e| {
        e.provider == ExternalIdProvider::Tvdb && e.external_id == "273181"
    }));

    // 5. Run MetadataRefreshJobHandler on a TVDB-only instance (should succeed, not skip).
    let enq = runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_METADATA_REFRESH.to_string(),
            queue_class: QueueClass::ExternalApi,
            payload: json!({ "limit": 10 }),
            dedup_key: None,
            priority: 5,
            max_attempts: 1,
            created_by_user_id: None,
        })
        .await
        .expect("enqueue metadata refresh");

    assert!(
        runtime
            .jobs
            .dispatch_due_once(&runtime)
            .await
            .expect("dispatch")
            >= 1
    );
    let mut job = runtime.jobs.get(enq.job_id).await.expect("get job");
    for _ in 0..100 {
        if matches!(
            job.state,
            marquee_domain::JobState::Succeeded | marquee_domain::JobState::Failed
        ) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        job = runtime.jobs.get(enq.job_id).await.expect("get job");
    }
    assert_eq!(job.state, marquee_domain::JobState::Succeeded);
    let result = job.result.expect("job result");
    assert!(result.get("skipped").is_none(), "TVDB-only job must not skip: {result}");
}

#[tokio::test]
async fn numeric_tmdb_remoteid_lookup_skips_colliding_first_candidate_and_resolves_verified_tvdb_match() {
    let relay_server = MockServer::start().await;

    // `/v4/search/remoteid/1396` returns a colliding TVMaze show first, then Breaking Bad (81189).
    Mock::given(method("GET"))
        .and(path("/v4/search/remoteid/1396"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "data": [
                { "series": { "id": 99999, "name": "Colliding TVMaze Show" } },
                { "series": { "id": 81189, "name": "Breaking Bad" } }
            ]
        })))
        .mount(&relay_server)
        .await;

    Mock::given(method("GET"))
        .and(path("/v4/series/99999/extended"))
        .and(query_param("meta", "translations"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "data": {
                "id": 99999,
                "name": "Colliding TVMaze Show",
                "remoteIds": [{ "id": "55555", "sourceName": "TheMovieDB.com" }]
            }
        })))
        .mount(&relay_server)
        .await;

    Mock::given(method("GET"))
        .and(path("/v4/series/81189/extended"))
        .and(query_param("meta", "translations"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "data": {
                "id": 81189,
                "name": "Breaking Bad",
                "year": "2008",
                "status": { "name": "Ended" },
                "remoteIds": [
                    { "id": "tt0903747", "sourceName": "IMDB" },
                    { "id": "1396", "sourceName": "TheMovieDB.com" }
                ]
            }
        })))
        .mount(&relay_server)
        .await;

    let (runtime, _dir) =
        boot_runtime_with_relay("remoteid_collision.db", Some(relay_server.uri())).await;

    let hits = runtime
        .read_models
        .lookup_series(None, None, Some(1396), None)
        .await
        .expect("lookup by tmdb_id");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].tvdb_id, Some(81189));
    assert_eq!(hits[0].tmdb_id, Some(1396));
    assert_eq!(hits[0].title, "Breaking Bad");
}

#[tokio::test]
async fn metadata_refresh_job_revalidates_etags_with_304_and_private_relay_bearer_token() {
    use secrecy::SecretString;
    use wiremock::matchers::header;

    let relay_server = MockServer::start().await;
    let rogue_server = MockServer::start().await;

    // 1. Connectivity probes require the configured private relay Bearer token.
    Mock::given(method("GET"))
        .and(path("/3/configuration"))
        .and(header("authorization", "Bearer relay-secret-xyz"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "images": { "secure_base_url": "https://image.tmdb.org/t/p/" }
        })))
        .mount(&relay_server)
        .await;

    Mock::given(method("GET"))
        .and(path("/v4/languages"))
        .and(header("authorization", "Bearer relay-secret-xyz"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "data": [{ "id": "eng", "name": "English" }]
        })))
        .mount(&relay_server)
        .await;

    // 2. Movie endpoint: returns 304 when If-None-Match matches, else 200 with weak ETag.
    Mock::given(method("GET"))
        .and(path("/3/movie/603"))
        .and(header("authorization", "Bearer relay-secret-xyz"))
        .and(header("if-none-match", "W/\"movie-v1\""))
        .respond_with(ResponseTemplate::new(304))
        .expect(1)
        .mount(&relay_server)
        .await;

    Mock::given(method("GET"))
        .and(path("/3/movie/603"))
        .and(header("authorization", "Bearer relay-secret-xyz"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("etag", "W/\"movie-v1\"")
                .set_body_json(json!({
                    "id": 603,
                    "title": "The Matrix",
                    "release_date": "1999-03-31",
                    "status": "Released",
                    "runtime": 136,
                    "overview": "A hacker discovers reality is a simulation."
                })),
        )
        .expect(1)
        .mount(&relay_server)
        .await;

    // 3. TVDB series extended + episodes endpoints: 304 on matching If-None-Match, else 200 + ETag.
    Mock::given(method("GET"))
        .and(path("/v4/series/81189/extended"))
        .and(query_param("meta", "translations"))
        .and(header("authorization", "Bearer relay-secret-xyz"))
        .and(header("if-none-match", "W/\"series-v1\""))
        .respond_with(ResponseTemplate::new(304))
        .expect(1)
        .mount(&relay_server)
        .await;

    Mock::given(method("GET"))
        .and(path("/v4/series/81189/extended"))
        .and(query_param("meta", "translations"))
        .and(header("authorization", "Bearer relay-secret-xyz"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("etag", "W/\"series-v1\"")
                .set_body_json(json!({
                    "status": "success",
                    "data": {
                        "id": 81189,
                        "name": "Breaking Bad",
                        "firstAired": "2008-01-20",
                        "year": "2008",
                        "averageRuntime": 47,
                        "status": { "name": "Ended" },
                        "originalNetwork": { "name": "AMC" },
                        "genres": [{ "name": "Drama" }],
                        "seasons": [{ "number": 1, "name": "Season 1", "type": { "type": "official" } }]
                    }
                })),
        )
        .expect(1)
        .mount(&relay_server)
        .await;

    Mock::given(method("GET"))
        .and(path("/v4/series/81189/episodes/default/eng"))
        .and(query_param("page", "0"))
        .and(header("authorization", "Bearer relay-secret-xyz"))
        .and(header("if-none-match", "W/\"eps-v1\""))
        .respond_with(ResponseTemplate::new(304))
        .expect(1)
        .mount(&relay_server)
        .await;

    Mock::given(method("GET"))
        .and(path("/v4/series/81189/episodes/default/eng"))
        .and(query_param("page", "0"))
        .and(header("authorization", "Bearer relay-secret-xyz"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("etag", "W/\"eps-v1\"")
                .set_body_json(json!({
                    "status": "success",
                    "data": {
                        "episodes": [{
                            "id": 349232,
                            "name": "Pilot",
                            "aired": "2008-01-20",
                            "runtime": 58,
                            "seasonNumber": 1,
                            "number": 1,
                            "absoluteNumber": 1
                        }]
                    },
                    "links": { "next": null }
                })),
        )
        .expect(1)
        .mount(&relay_server)
        .await;

    Mock::given(method("GET"))
        .and(path("/v4/updates"))
        .and(header("authorization", "Bearer relay-secret-xyz"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "data": [],
            "links": { "next": null }
        })))
        .mount(&relay_server)
        .await;

    // 4. Separate custom base URL must NEVER receive the built-in relay Bearer token.
    Mock::given(method("GET"))
        .and(path("/configuration"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "images": { "secure_base_url": "https://image.tmdb.org/t/p/" }
        })))
        .mount(&rogue_server)
        .await;

    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("etag_relay.db");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());
    let db = connect_migrate_and_bootstrap(&url).await.expect("db");
    let key = Arc::new(SecretKey::ephemeral_for_tests());
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let runtime = Arc::new(AppRuntime::with_options_and_relay_auth(
        db,
        key.clone(),
        key.source,
        HttpClientFactory::new_default(),
        data_dir,
        Some(relay_server.uri()),
        Some(SecretString::from("relay-secret-xyz".to_string())),
    ));
    assert!(runtime.settings.has_metadata_relay_token());

    // Disable TVMaze so the test stays 100% offline/hermetic.
    let mut meta_settings = runtime.settings.get_metadata().await.unwrap().settings;
    meta_settings.tvmaze_enabled = false;
    runtime
        .settings
        .update_metadata(UpdateMetadataSettingsInput {
            settings: meta_settings,
            tmdb_api_key: None,
            tvdb_api_key: None,
            tvdb_pin: None,
            mdblist_api_key: None,
            trakt_client_secret: None,
        })
        .await
        .unwrap();

    // Verify private relay connectivity tests succeed with Bearer token.
    let tmdb_test = runtime.settings.test_tmdb(None).await.expect("test_tmdb");
    assert_eq!(tmdb_test.token_type, "relay");
    let tvdb_test = runtime.settings.test_tvdb(None, None).await.expect("test_tvdb");
    assert_eq!(tvdb_test.mode, "relay");

    // Verify custom override URL does NOT receive MARQUEE_METADATA_RELAY_TOKEN.
    runtime
        .settings
        .test_tmdb_with_url(None, Some(&rogue_server.uri()))
        .await
        .expect("custom url test");
    let rogue_reqs = rogue_server.received_requests().await.unwrap();
    assert_eq!(rogue_reqs.len(), 1);
    assert!(
        !rogue_reqs[0].headers.contains_key("authorization"),
        "built-in relay bearer token must never be forwarded to a different custom URL"
    );

    // Seed 1 movie and 1 TVDB series.
    let movie = runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Matrix Placeholder".to_string(),
            year: Some(1999),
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
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "603".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .expect("upsert movie");

    let series = runtime
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "BB Placeholder".to_string(),
            year: Some(2008),
            overview: None,
            status: None,
            poster_url: None,
            backdrop_url: None,
            runtime_mins: None,
            content_rating: None,
            original_language: None,
            network_name: None,
            series_type: SeriesType::Standard,
            episode_ordering: EpisodeOrdering::TvdbAired,
            broadcast_type: None,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::Tvdb, "81189".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .expect("upsert series");

    async fn run_refresh_job(runtime: &Arc<AppRuntime>) -> serde_json::Value {
        let enq = runtime
            .jobs
            .enqueue(EnqueueJobRequest {
                kind: JOB_METADATA_REFRESH.to_string(),
                queue_class: QueueClass::ExternalApi,
                payload: json!({ "limit": 10 }),
                dedup_key: None,
                priority: 5,
                max_attempts: 1,
                created_by_user_id: None,
            })
            .await
            .expect("enqueue");
        runtime.jobs.dispatch_due_once(runtime).await.expect("dispatch");
        let mut job = runtime.jobs.get(enq.job_id).await.expect("get job");
        for _ in 0..100 {
            if matches!(
                job.state,
                marquee_domain::JobState::Succeeded | marquee_domain::JobState::Failed
            ) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            job = runtime.jobs.get(enq.job_id).await.expect("get job");
        }
        assert_eq!(job.state, marquee_domain::JobState::Succeeded);
        job.result.expect("job result")
    }

    // Run #1: full refresh populates metadata and stores ETags in http_metadata_cache.
    let res1 = run_refresh_job(&runtime).await;
    assert_eq!(res1["refreshed"], 2, "run 1 result: {res1}");
    assert_eq!(res1["not_modified"], 0, "run 1 result: {res1}");
    assert_eq!(res1["failed"], 0, "run 1 result: {res1}");

    let refreshed_movie = runtime.catalog.get_item(movie.id).await.unwrap();
    assert_eq!(refreshed_movie.title, "The Matrix");
    let refreshed_series = runtime.catalog.get_item(series.id).await.unwrap();
    assert_eq!(refreshed_series.title, "Breaking Bad");
    assert_eq!(refreshed_series.seasons.len(), 1);
    assert_eq!(refreshed_series.seasons[0].episodes.len(), 1);

    // Run #2: conditional If-None-Match receives 304 Not Modified for both movie and series.
    let res2 = run_refresh_job(&runtime).await;
    assert_eq!(res2["refreshed"], 0, "run 2 result: {res2}");
    assert_eq!(res2["not_modified"], 2, "run 2 result: {res2}");
    assert_eq!(res2["failed"], 0, "run 2 result: {res2}");
}
