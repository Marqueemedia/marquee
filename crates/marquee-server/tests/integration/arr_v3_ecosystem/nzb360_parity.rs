//! Integration and negative RBAC parity tests for nzb360 / Arr v3 compatibility improvements.

use super::*;
use chrono::{Duration, Utc};
use marquee_core::{
    CreateVersionTargetInput, UpsertAliasInput, UpsertCollectionInput, UpsertCollectionPartInput,
    UpsertMovieInput, UpsertSeriesInput,
};
use marquee_db::entities::{activity_history, pending_delayed_grabs};
use marquee_db::migration::sea_orm::{ActiveModelTrait, Set};
use marquee_domain::{EpisodeOrdering, ExternalIdProvider, SeriesType, SourceKind};

async fn create_lib(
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
async fn ping_probes_signalr_404_and_subpath_url_base() {
    let (dir, runtime, app, _admin, admin_key) =
        boot_admin_env("nzb360_ping_subpath.sqlite", ProxyConfig::default()).await;
    let movie_lib = create_lib(&dir, &runtime, "Movies", "movies_sp", MediaType::Movie).await;

    // 1. /ping probes across all Arr scopes return JSON {"status":"OK"} without auth.
    for path in [
        "/ping",
        "/radarr/ping",
        "/sonarr/ping",
        &format!("/arr/library/{}/ping", movie_lib.id.as_i64()),
    ] {
        let (st, body) = arr_req(&app, Method::GET, path, None, None).await;
        assert_eq!(st, StatusCode::OK, "expected 200 on {path}");
        assert_eq!(body["status"], "OK", "unexpected ping payload on {path}");
    }

    // 2. /signalr/* must NOT fall through to SPA 200 HTML.
    for path in ["/signalr/messages", "/radarr/signalr/messages"] {
        let (st, _) = arr_req(&app, Method::GET, path, None, None).await;
        assert_eq!(st, StatusCode::NOT_FOUND, "expected 404 on {path}");
    }

    // 3. Configure subpath PUBLIC_URL and verify urlBase + images[].url prefixing.
    let mut general = runtime.settings.get_general().await.unwrap();
    general.public_url = "https://example.com/marquee".to_string();
    runtime.settings.update_general(general).await.unwrap();

    let (st, status) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/system/status",
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(status["urlBase"], "/marquee/radarr");

    let movie_item = runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Subpath Movie".to_string(),
            year: Some(2024),
            overview: Some("Overview".to_string()),
            status: Some("Released".to_string()),
            poster_url: Some("https://image.tmdb.org/t/p/w500/subpath.jpg".to_string()),
            backdrop_url: None,
            runtime_mins: Some(120),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: Some("2024-01-10".to_string()),
            digital_release_date: Some("2024-01-20".to_string()),
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "991101".to_string())],
            aliases: vec![UpsertAliasInput {
                alias: "Subpath Alt".to_string(),
                language: Some("en".to_string()),
                source: "tmdb".to_string(),
            }],
            genres: vec!["Sci-Fi".to_string()],
            synced_now: true,
        })
        .await
        .unwrap();
    let target = runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie_item.id,
            library_id: movie_lib.id,
            root_folder_id: movie_lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Subpath Movie (2024)".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::ArrApi,
            tag_ids: vec![],
            inherit_library_defaults: true,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();

    let (st, m) = arr_req(
        &app,
        Method::GET,
        &format!("/radarr/api/v3/movie/{}", target.summary.id.as_i64()),
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let url = m["images"][0]["url"].as_str().unwrap_or("");
    assert!(
        url.starts_with("/marquee/radarr/MediaCover/") || url.starts_with("https://"),
        "unexpected movie image url: {url}"
    );
    assert_eq!(m["alternateTitles"][0]["title"], "Subpath Alt");
    assert_eq!(m["releaseDate"], "2024-01-20T00:00:00Z");
    assert!(m["ratings"].get("imdb").is_some() && m["ratings"].get("tmdb").is_some());
}

#[tokio::test]
async fn series_unaired_exclusion_series_type_episodes_and_calendar_dedup() {
    let (dir, runtime, app, _admin, admin_key) =
        boot_admin_env("nzb360_media_cal.sqlite", ProxyConfig::default()).await;
    let movie_lib = create_lib(&dir, &runtime, "Movies", "m_cal", MediaType::Movie).await;
    let tv_lib = create_lib(&dir, &runtime, "TV", "tv_cal", MediaType::Series).await;

    let today = Utc::now().date_naive();
    let past_day = (today - Duration::days(10)).format("%Y-%m-%d").to_string();
    let past_day_2 = (today - Duration::days(5)).format("%Y-%m-%d").to_string();
    let future_day = (today + Duration::days(20)).format("%Y-%m-%d").to_string();

    // Seed series with 1 aired file, 1 aired missing, 1 future unaired monitored.
    let series_item = runtime
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Unaired Test Show".to_string(),
            year: Some(2025),
            overview: None,
            status: Some("Returning Series".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(45),
            content_rating: None,
            original_language: Some("en".to_string()),
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: Some("TestNet".to_string()),
            episode_ordering: EpisodeOrdering::TvdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::Tvdb, "888111".to_string())],
            aliases: vec![UpsertAliasInput {
                alias: "UTS".to_string(),
                language: Some("en".to_string()),
                source: "tvdb".to_string(),
            }],
            genres: vec!["Drama".to_string()],
            synced_now: true,
        })
        .await
        .unwrap();
    runtime
        .catalog
        .sync_seasons_and_episodes(
            series_item.id,
            vec![UpsertSeasonInput {
                season_number: 1,
                name: Some("Season 1".to_string()),
                overview: None,
                poster_url: None,
                air_date: Some(past_day.clone()),
                episodes: vec![
                    UpsertEpisodeInput {
                        episode_number: 1,
                        tvdb_id: None,
                        absolute_number: Some(1),
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Ep 1".to_string()),
                        overview: None,
                        air_date: Some(past_day.clone()),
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
                        title: Some("Ep 2".to_string()),
                        overview: None,
                        air_date: Some(past_day_2.clone()),
                        air_timestamp: None,
                        runtime_mins: Some(44),
                    },
                    UpsertEpisodeInput {
                        episode_number: 3,
                        tvdb_id: None,
                        absolute_number: Some(3),
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Ep 3 Future".to_string()),
                        overview: None,
                        air_date: Some(future_day.clone()),
                        air_timestamp: None,
                        runtime_mins: Some(46),
                    },
                ],
            }],
            None,
        )
        .await
        .unwrap();
    let synced = runtime.catalog.get_item(series_item.id).await.unwrap();
    let ep1_id = synced.seasons[0].episodes[0].id;
    let target = runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: series_item.id,
            library_id: tv_lib.id,
            root_folder_id: tv_lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Unaired Test Show".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: true,
            source_kind: SourceKind::ArrApi,
            tag_ids: vec![],
            inherit_library_defaults: true,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();

    // Import one dummy file for episode 1.
    let src_dir = dir.path().join("src_ep");
    std::fs::create_dir_all(&src_dir).unwrap();
    let src_ep = src_dir.join("Unaired.Test.Show.S01E01.1080p.WEB-DL.mkv");
    std::fs::write(&src_ep, b"dummy video bytes").unwrap();
    runtime
        .importer
        .import_file(ImportFileRequest {
            source_path: src_ep,
            version_target_id: target.summary.id,
            episode_ids: vec![ep1_id],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: None,
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();

    let (st, s_json) = arr_req(
        &app,
        Method::GET,
        &format!("/sonarr/api/v3/series/{}", target.summary.id.as_i64()),
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(s_json["statistics"]["totalEpisodeCount"], 3);
    assert_eq!(s_json["statistics"]["episodeFileCount"], 1);
    assert_eq!(s_json["statistics"]["episodeCount"], 2);
    assert_eq!(s_json["statistics"]["percentOfEpisodes"], 50.0);
    assert_eq!(s_json["alternateTitles"][0]["title"], "UTS");
    assert!(s_json["previousAiring"].is_string());
    assert!(s_json["nextAiring"].is_string());

    // Update seriesType via PUT /series/{id}.
    let (st, updated_series) = arr_req(
        &app,
        Method::PUT,
        &format!("/sonarr/api/v3/series/{}", target.summary.id.as_i64()),
        Some(&admin_key),
        Some(json!({ "id": target.summary.id.as_i64(), "seriesType": "daily" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(updated_series["seriesType"], "daily");

    // GET /episode?seriesId=&includeSeries=true includes runtime/grabbed/series.
    let (st, eps) = arr_req(
        &app,
        Method::GET,
        &format!(
            "/sonarr/api/v3/episode?seriesId={}&includeSeries=true",
            target.summary.id.as_i64()
        ),
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let ep0 = &eps.as_array().unwrap()[0];
    assert_eq!(ep0["runtime"], 42);
    assert_eq!(ep0["grabbed"], false);
    assert_eq!(ep0["unverifiedSceneNumbering"], false);
    assert_eq!(ep0["series"]["id"], target.summary.id.as_i64());

    // Bulk delete episode files & GET /extrafile.
    let (st, ef_list) = arr_req(
        &app,
        Method::GET,
        &format!("/sonarr/api/v3/episodefile?seriesId={}", target.summary.id.as_i64()),
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let ef_id = ef_list.as_array().unwrap()[0]["id"].as_i64().unwrap();
    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        "/sonarr/api/v3/episodefile/bulk",
        Some(&admin_key),
        Some(json!({ "episodeFileIds": [ef_id] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, extra) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/extrafile",
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(extra.as_array().unwrap().len(), 0);

    // Calendar movie deduplication & ?tags= filter.
    let tag = runtime.tags.create("caltag").await.unwrap();
    let cal_movie = runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Multi Date Movie".to_string(),
            year: Some(2025),
            overview: None,
            status: Some("Released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(100),
            content_rating: None,
            original_language: None,
            collection_id: None,
            in_cinemas_date: Some(past_day.clone()),
            digital_release_date: Some(past_day_2.clone()),
            physical_release_date: Some(future_day.clone()),
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "555333".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    let cal_target = runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: cal_movie.id,
            library_id: movie_lib.id,
            root_folder_id: movie_lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Multi Date Movie (2025)".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::ArrApi,
            tag_ids: vec![tag.id],
            inherit_library_defaults: true,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();
    let start_q = (today - Duration::days(30)).format("%Y-%m-%d").to_string();
    let end_q = (today + Duration::days(30)).format("%Y-%m-%d").to_string();
    let (st, cal) = arr_req(
        &app,
        Method::GET,
        &format!("/radarr/api/v3/calendar?start={start_q}&end={end_q}"),
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let matches = cal
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["id"].as_i64() == Some(cal_target.summary.id.as_i64()))
        .count();
    assert_eq!(matches, 1, "movie must be deduplicated in calendar");

    let (st, cal_miss) = arr_req(
        &app,
        Method::GET,
        &format!("/radarr/api/v3/calendar?start={start_q}&end={end_q}&tags=999999"),
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(cal_miss.as_array().unwrap().is_empty());

    // Credits endpoint returns empty array cleanly when no credits present.
    let (st, credits) = arr_req(
        &app,
        Method::GET,
        &format!("/radarr/api/v3/credit?movieId={}", cal_target.summary.id.as_i64()),
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(credits.as_array().unwrap().is_empty());

    // Movie bulk file delete rejects empty list cleanly with 400.
    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        "/radarr/api/v3/moviefile/bulk",
        Some(&admin_key),
        Some(json!({ "movieFileIds": [] })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn history_queue_commands_collections_and_system_ops_parity() {
    let (dir, runtime, app, admin, admin_key) =
        boot_admin_env("nzb360_ops_parity.sqlite", ProxyConfig::default()).await;
    let movie_lib = create_lib(&dir, &runtime, "Movies", "m_ops", MediaType::Movie).await;

    let movie_item = runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Ops Movie".to_string(),
            year: Some(2024),
            overview: None,
            status: Some("Released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(110),
            content_rating: None,
            original_language: None,
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "444222".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    let target = runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie_item.id,
            library_id: movie_lib.id,
            root_folder_id: movie_lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Ops Movie (2024)".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::ArrApi,
            tag_ids: vec![],
            inherit_library_defaults: true,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();

    // Seed history row with external_id and delayed grab row.
    let now = Utc::now().fixed_offset();
    let delayed_id = runtime
        .db
        .write_tx(|tx| {
            let tid = target.summary.id.as_i64();
            let mid = movie_item.id.as_i64();
            Box::pin(async move {
                activity_history::ActiveModel {
                    event_type: Set("grabbed".to_string()),
                    media_item_id: Set(Some(mid)),
                    version_target_id: Set(Some(tid)),
                    episode_id: Set(None),
                    tracked_download_id: Set(None),
                    source_title: Set("Ops.Movie.2024.1080p.WEB-DL-FLUX".to_string()),
                    quality: Set(Some("WEBDL-1080p".to_string())),
                    custom_format_score: Set(Some(100)),
                    protocol: Set(Some("torrent".to_string())),
                    indexer_name: Set(Some("TestIdx".to_string())),
                    download_client_name: Set(Some("qBittorrent".to_string())),
                    details_json: Set(json!({ "external_id": "DEADHASH01", "size_bytes": 1024 }).to_string()),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await
                .unwrap();

                let inserted = pending_delayed_grabs::ActiveModel {
                    delay_profile_id: Set(None),
                    media_item_id: Set(mid),
                    version_target_id: Set(tid),
                    indexer_id: Set(None),
                    indexer_name: Set(Some("DelayIdx".to_string())),
                    protocol: Set("torrent".to_string()),
                    release_title: Set("Ops.Movie.2024.2160p.REMUX-FraMeSToR".to_string()),
                    download_url_enc: Set("enc:dummy".to_string()),
                    info_hash: Set(None),
                    quality: Set(Some("Remux-2160p".to_string())),
                    custom_format_score: Set(Some(500)),
                    size_bytes: Set(Some(2048)),
                    reason: Set("Waiting for delay".to_string()),
                    published_at: Set(now),
                    grab_after_at: Set((Utc::now() + Duration::hours(2)).fixed_offset()),
                    state: Set("pending".to_string()),
                    retry_count: Set(0),
                    fallback_triggered: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await
                .unwrap();
                Ok::<i64, marquee_core::CoreError>(inserted.id)
            })
        })
        .await
        .unwrap();

    // History enrichment + ?downloadId= filter.
    let (st, hist) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/history?downloadId=DEADHASH01&sortKey=sourceTitle&sortDirection=ascending",
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let h0 = &hist["records"][0];
    assert_eq!(h0["downloadId"], "DEADHASH01");
    assert_eq!(h0["data"]["indexer"], "TestIdx");
    assert_eq!(h0["data"]["downloadClient"], "qBittorrent");
    assert_eq!(h0["data"]["protocol"], "torrent");
    assert_eq!(h0["data"]["releaseGroup"], "FLUX");

    // Delayed grab appears in /queue & /queue/status, and DELETE /queue/{id} cancels it.
    let (st, qres) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/queue",
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let expected_qid = 1_000_000_000 + delayed_id;
    let rec = qres["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"].as_i64() == Some(expected_qid))
        .expect("delayed grab must appear in queue");
    assert_eq!(rec["status"], "delay");

    let (st, qstatus) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/queue/status",
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(qstatus["totalCount"].as_u64().unwrap() >= 1);

    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        &format!("/radarr/api/v3/queue/{expected_qid}"),
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // CleanUpRecycleBin requires an interactive session (API keys must receive 403).
    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/command",
        Some(&admin_key),
        Some(json!({ "name": "CleanUpRecycleBin" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Commands: CheckHealth, Housekeeping, RefreshCollections, RenameFiles + DELETE /command/{id}.
    for body in [
        json!({ "name": "CheckHealth" }),
        json!({ "name": "Housekeeping" }),
        json!({ "name": "RefreshCollections" }),
        json!({ "name": "RenameFiles", "movieIds": [target.summary.id.as_i64()] }),
    ] {
        let (st, cmd) = arr_req(
            &app,
            Method::POST,
            "/radarr/api/v3/command",
            Some(&admin_key),
            Some(body.clone()),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED, "command failed: {body}");
        let cid = cmd["id"].as_i64().unwrap();
        if cid == 0 {
            assert_eq!(cmd["status"], "completed", "sync command {body} must complete");
            continue;
        }
        let (dst, _) = arr_req(
            &app,
            Method::DELETE,
            &format!("/radarr/api/v3/command/{cid}"),
            Some(&admin_key),
            None,
        )
        .await;
        assert!(
            dst == StatusCode::OK || dst == StatusCode::NO_CONTENT,
            "DELETE /command/{cid} returned {dst}"
        );
    }

    // Collections: movies[], rootFolderPath resolution, and bulk PUT /collection.
    let col = runtime
        .catalog
        .upsert_collection(UpsertCollectionInput {
            tmdb_id: 777001,
            title: "Ops Trilogy".to_string(),
            overview: Some("Test collection".to_string()),
            poster_url: None,
            backdrop_url: None,
            parts: vec![UpsertCollectionPartInput {
                tmdb_movie_id: 444222,
                title: "Ops Movie".to_string(),
                year: Some(2024),
                poster_url: None,
                release_date: Some("2024-05-01".to_string()),
            }],
        })
        .await
        .unwrap();
    let root_path = movie_lib.root_folders[0].path.clone();
    let (st, updated_col) = arr_req(
        &app,
        Method::PUT,
        &format!("/radarr/api/v3/collection/{}", col.summary.id.as_i64()),
        Some(&admin_key),
        Some(json!({ "monitored": true, "rootFolderPath": root_path })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(updated_col["rootFolderPath"], root_path);
    assert_eq!(updated_col["movies"][0]["isExisting"], true);
    assert_eq!(updated_col["movies"][0]["releaseDate"], "2024-05-01T00:00:00Z");

    let (st, bulk_col) = arr_req(
        &app,
        Method::PUT,
        "/radarr/api/v3/collection",
        Some(&admin_key),
        Some(json!({ "collectionIds": [col.summary.id.as_i64()], "monitored": false })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(bulk_col[0]["monitored"], false);

    // Indexer status/flags + system ops endpoints.
    for path in [
        "/api/v3/indexer/status",
        "/api/v3/indexerflag",
        "/api/v3/system/task",
        "/api/v3/system/backup",
        "/api/v3/log",
        "/api/v3/log/file",
        "/api/v3/update",
        "/api/v3/filesystem",
    ] {
        let (st, _) = arr_req(&app, Method::GET, path, Some(&admin_key), None).await;
        assert_eq!(st, StatusCode::OK, "expected 200 on {path}");
    }
    let (st, _) = arr_req(
        &app,
        Method::GET,
        &format!("/api/v3/filesystem/type?path={root_path}"),
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Library-scoped /log/file/{filename} path traversal rejection works via ArrFilenamePath.
    let (st, _) = arr_req(
        &app,
        Method::GET,
        &format!(
            "/arr/library/{}/api/v3/log/file/..%2F..%2Fetc%2Fpasswd",
            movie_lib.id.as_i64()
        ),
        Some(&admin_key),
        None,
    )
    .await;
    assert!(
        st == StatusCode::BAD_REQUEST || st == StatusCode::NOT_FOUND,
        "traversal must be rejected, got {st}"
    );

    // Negative RBAC matrix: unauthenticated (401) and library.view-only key (403 before parsing).
    let (_, view_key) = runtime
        .auth
        .create_api_key(admin.user_id, "Nzb360ViewOnly", Some(vec!["library.view".into()]))
        .await
        .unwrap();
    for path in [
        "/api/v3/indexer/status",
        "/api/v3/system/task",
        "/api/v3/system/task/notanid",
        "/api/v3/system/backup",
        "/api/v3/log",
        "/api/v3/log/file",
        "/api/v3/log/file/marquee.log",
        "/api/v3/update",
        "/api/v3/filesystem",
        "/api/v3/filesystem/type?path=/tmp",
    ] {
        let (unauth, _) = arr_req(&app, Method::GET, path, None, None).await;
        assert_eq!(unauth, StatusCode::UNAUTHORIZED, "expected 401 on {path}");
        let (forbid, _) = arr_req(&app, Method::GET, path, Some(&view_key), None).await;
        assert_eq!(forbid, StatusCode::FORBIDDEN, "expected 403 on {path}");
    }
}

#[tokio::test]
async fn m0032_arr_v3_metadata_grabbed_cfs_and_episode_joins() {
    use marquee_core::SaveCustomFormatInput;
    use marquee_db::entities::{
        media_items, movie_details, series_details, tracked_download_episodes, tracked_downloads,
    };
    use marquee_db::migration::sea_orm::{EntityTrait, QueryFilter, ColumnTrait};
    use marquee_domain::quality::FormatCondition;

    let (dir, runtime, app, _admin, admin_key) =
        boot_admin_env("nzb360_m0032_parity.sqlite", ProxyConfig::default()).await;
    let movie_lib = create_lib(&dir, &runtime, "Movies M32", "movies_m32", MediaType::Movie).await;
    let series_lib = create_lib(&dir, &runtime, "Series M32", "series_m32", MediaType::Series).await;

    // Custom format matching "DV"
    let cf = runtime
        .quality
        .create_custom_format(SaveCustomFormatInput {
            name: "Dolby Vision Test".to_string(),
            description: None,
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "DV".to_string(),
                condition_type: "release_title".to_string(),
                pattern: r"\bDV\b".to_string(),
                negate: false,
                required: true,
            }],
        })
        .await
        .unwrap();

    // Seed movie + m0032 columns.
    let movie_item = runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Spirited Away".to_string(),
            year: Some(2001),
            overview: Some("Classic".to_string()),
            status: Some("Released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(125),
            content_rating: Some("PG".to_string()),
            original_language: Some("ja".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "129".to_string())],
            aliases: vec![],
            genres: vec!["Animation".to_string()],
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
            folder_path: "Spirited Away (2001)".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::ArrApi,
            tag_ids: vec![],
            inherit_library_defaults: true,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();

    // Seed series with scene numbering & TVDB episode IDs.
    let series_item = runtime
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Test Show M32".to_string(),
            year: Some(2025),
            overview: Some("Show".to_string()),
            status: Some("Continuing".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(45),
            content_rating: Some("TV-14".to_string()),
            original_language: Some("en".to_string()),
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: Some("HBO".to_string()),
            episode_ordering: EpisodeOrdering::TvdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::Tvdb, "99123".to_string())],
            aliases: vec![],
            genres: vec!["Drama".to_string()],
            synced_now: true,
        })
        .await
        .unwrap();
    runtime
        .catalog
        .sync_seasons_and_episodes(
            series_item.id,
            vec![UpsertSeasonInput {
                season_number: 1,
                name: Some("Season 1".to_string()),
                overview: None,
                poster_url: None,
                air_date: Some("2025-01-01".to_string()),
                episodes: vec![
                    UpsertEpisodeInput {
                        episode_number: 1,
                        tvdb_id: Some(770011),
                        absolute_number: Some(1),
                        scene_season_number: Some(1),
                        scene_episode_number: Some(101),
                        scene_absolute_number: None,
                        title: Some("Ep 1".to_string()),
                        overview: None,
                        air_date: Some("2025-01-01".to_string()),
                        air_timestamp: None,
                        runtime_mins: Some(45),
                    },
                    UpsertEpisodeInput {
                        episode_number: 2,
                        tvdb_id: Some(770022),
                        absolute_number: Some(2),
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Ep 2".to_string()),
                        overview: None,
                        air_date: Some("2025-01-08".to_string()),
                        air_timestamp: None,
                        runtime_mins: Some(45),
                    },
                ],
            }],
            None,
        )
        .await
        .unwrap();
    let series_target = runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: series_item.id,
            library_id: series_lib.id,
            root_folder_id: series_lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Test Show M32".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: true,
            source_kind: SourceKind::ArrApi,
            tag_ids: vec![],
            inherit_library_defaults: true,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();
    let ep_ids: Vec<i64> = series_target
        .episodes
        .iter()
        .map(|e| e.episode_id.as_i64())
        .collect();
    assert_eq!(ep_ids.len(), 2);

    // Populate m0032 fields and a multi-ep actively downloading tracked_download.
    let now = Utc::now().fixed_offset();
    let td_id = runtime
        .db
        .write_tx(|tx| {
            let mid = movie_item.id.as_i64();
            let sid = series_item.id.as_i64();
            let stid = series_target.summary.id.as_i64();
            let ep_ids = ep_ids.clone();
            Box::pin(async move {
                let mut m: media_items::ActiveModel = media_items::Entity::find_by_id(mid)
                    .one(tx)
                    .await
                    .unwrap()
                    .unwrap()
                    .into();
                m.original_title = Set(Some("千と千尋の神隠し".to_string()));
                m.update(tx).await.unwrap();

                let mut md: movie_details::ActiveModel = movie_details::Entity::find_by_id(mid)
                    .one(tx)
                    .await
                    .unwrap()
                    .unwrap()
                    .into();
                md.studio = Set(Some("Studio Ghibli".to_string()));
                md.popularity = Set(Some(88.5));
                md.youtube_trailer_id = Set(Some("ByXuk9QqQkk".to_string()));
                md.update(tx).await.unwrap();

                let mut sd: series_details::ActiveModel = series_details::Entity::find_by_id(sid)
                    .one(tx)
                    .await
                    .unwrap()
                    .unwrap()
                    .into();
                sd.air_time = Set(Some("21:00".to_string()));
                sd.update(tx).await.unwrap();

                let td = tracked_downloads::ActiveModel {
                    client_id: Set(None),
                    external_id: Set(Some("M32PACK01".to_string())),
                    media_item_id: Set(Some(sid)),
                    version_target_id: Set(Some(stid)),
                    indexer_id: Set(None),
                    indexer_name: Set(Some("PackIdx".to_string())),
                    protocol: Set("torrent".to_string()),
                    release_title: Set("Test.Show.M32.S01.2160p.DV.GERMAN.WEB-DL-GRP".to_string()),
                    category: Set(Some("tv".to_string())),
                    quality: Set(Some("WEBDL-2160p".to_string())),
                    custom_format_score: Set(Some(250)),
                    size_bytes: Set(Some(4096)),
                    state: Set("downloading".to_string()),
                    status_message: Set(None),
                    grabbed_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await
                .unwrap();
                for eid in ep_ids {
                    tracked_download_episodes::ActiveModel {
                        tracked_download_id: Set(td.id),
                        episode_id: Set(eid),
                    }
                    .insert(tx)
                    .await
                    .unwrap();
                }
                Ok::<i64, marquee_core::CoreError>(td.id)
            })
        })
        .await
        .unwrap();

    // 1. Movie m0032 fields.
    let (st, movie_json) = arr_req(
        &app,
        Method::GET,
        &format!("/radarr/api/v3/movie/{}", movie_target.summary.id.as_i64()),
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(movie_json["originalTitle"], "千と千尋の神隠し");
    assert_eq!(movie_json["studio"], "Studio Ghibli");
    assert_eq!(movie_json["youTubeTrailerId"], "ByXuk9QqQkk");
    assert_eq!(movie_json["popularity"], 88.5);

    // 2. Series m0032 fields + episode tvdbId + live grabbed == true.
    let (st, series_json) = arr_req(
        &app,
        Method::GET,
        &format!("/sonarr/api/v3/series/{}", series_target.summary.id.as_i64()),
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(series_json["airTime"], "21:00");
    assert_eq!(series_json["useSceneNumbering"], true);

    let (st, eps_json) = arr_req(
        &app,
        Method::GET,
        &format!(
            "/sonarr/api/v3/episode?seriesId={}",
            series_target.summary.id.as_i64()
        ),
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let eps = eps_json.as_array().unwrap();
    assert_eq!(eps[0]["tvdbId"], 770011);
    assert_eq!(eps[1]["tvdbId"], 770022);
    assert_eq!(eps[0]["grabbed"], true);
    assert_eq!(eps[1]["grabbed"], true);

    // Once transitioned to imported_seeding, grabbed becomes false.
    runtime
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                let mut td: tracked_downloads::ActiveModel =
                    tracked_downloads::Entity::find_by_id(td_id)
                        .one(tx)
                        .await
                        .unwrap()
                        .unwrap()
                        .into();
                td.state = Set("imported_seeding".to_string());
                td.update(tx).await.unwrap();
                Ok::<(), marquee_core::CoreError>(())
            })
        })
        .await
        .unwrap();
    let (st, eps_after) = arr_req(
        &app,
        Method::GET,
        &format!(
            "/sonarr/api/v3/episode?seriesId={}",
            series_target.summary.id.as_i64()
        ),
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(eps_after[0]["grabbed"], false);

    // 3. Wave 3A FSM: imported_seeding cannot be marked failed; reset to downloading to test
    //    episode join population on mark_tracked_download_failed.
    assert!(matches!(
        runtime
            .acquisition
            .mark_tracked_download_failed(marquee_domain::TrackedDownloadId::new(td_id), true)
            .await,
        Err(marquee_core::CoreError::Conflict(_))
    ));
    runtime
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                let mut td: tracked_downloads::ActiveModel =
                    tracked_downloads::Entity::find_by_id(td_id)
                        .one(tx)
                        .await
                        .unwrap()
                        .unwrap()
                        .into();
                td.state = Set("downloading".to_string());
                td.update(tx).await.unwrap();
                Ok::<(), marquee_core::CoreError>(())
            })
        })
        .await
        .unwrap();
    let _ = runtime
        .acquisition
        .mark_tracked_download_failed(marquee_domain::TrackedDownloadId::new(td_id), true)
        .await
        .unwrap();
    // Re-marking same blocklist entry must be idempotent (OnConflict do_nothing).
    let _ = runtime
        .acquisition
        .mark_tracked_download_failed(marquee_domain::TrackedDownloadId::new(td_id), true)
        .await
        .unwrap();

    let (st, bl_json) = arr_req(
        &app,
        Method::GET,
        "/sonarr/api/v3/blocklist",
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let bl0 = &bl_json["records"][0];
    let mut bl_eps: Vec<i64> = bl0["episodeIds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_i64().unwrap())
        .collect();
    bl_eps.sort_unstable();
    let mut want_eps = ep_ids.clone();
    want_eps.sort_unstable();
    assert_eq!(bl_eps, want_eps);
    assert_eq!(bl0["languages"][0]["name"], "German");
    assert_eq!(bl0["customFormats"][0]["id"].as_i64(), Some(cf.id.as_i64()));

    // /history?episodeId=<ep2> matches multi-episode history row via activity_history_episodes!
    let (st, hist_ep2) = arr_req(
        &app,
        Method::GET,
        &format!("/sonarr/api/v3/history?episodeId={}", ep_ids[1]),
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(hist_ep2["records"].as_array().unwrap().len(), 1);
    assert_eq!(hist_ep2["records"][0]["languages"][0]["name"], "German");
    assert_eq!(
        hist_ep2["records"][0]["customFormats"][0]["id"].as_i64(),
        Some(cf.id.as_i64())
    );

    // /parse returns real languages[].
    let (st, parsed_res) = arr_req(
        &app,
        Method::GET,
        "/sonarr/api/v3/parse?title=Show.S01E01.1080p.GERMAN.WEB-DL-GRP",
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        parsed_res["parsedEpisodeInfo"]["languages"][0]["name"],
        "German"
    );

    // Ensure unused QueryFilter/ColumnTrait import doesn't warn (verify via direct row check).
    let _ = runtime
        .db
        .read()
        .conn()
        .ping()
        .await;
    let _ = tracked_download_episodes::Entity::find()
        .filter(tracked_download_episodes::Column::TrackedDownloadId.eq(td_id))
        .all(runtime.db.read().conn())
        .await
        .unwrap();
}
