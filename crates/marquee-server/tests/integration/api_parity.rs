use axum::http::{Method, StatusCode};
use chrono::{Duration, Utc};
use marquee_core::{
    UpsertEpisodeInput, UpsertMediaFileInput, UpsertSeasonInput, UpsertSeriesInput,
};
use marquee_domain::{
    EpisodeOrdering, ExternalIdProvider, MediaType, SeriesType, VersionTargetId,
};
use serde_json::json;

use crate::common::{boot_admin_env, send_with_raw};

fn json_id(val: &serde_json::Value) -> i64 {
    val.as_i64()
        .or_else(|| val.as_str().and_then(|s| s.parse::<i64>().ok()))
        .unwrap_or_else(|| panic!("expected numeric or string ID, got {val}"))
}

#[tokio::test]
async fn native_v1_full_feature_api_endpoints_work_end_to_end() {
    let (dir, runtime, app, _admin, api_key) =
        boot_admin_env("v1_parity.db", Default::default()).await;
    let auth = [("X-Api-Key", api_key.as_str())];

    // Create a movie library + root folder via API
    let movie_root = dir.path().join("movies");
    std::fs::create_dir_all(&movie_root).unwrap();
    let (status, _, _, lib_json) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/libraries",
        &auth,
        Some(json!({
            "name": "Movies",
            "media_type": "movie",
            "enabled": true,
            "root_folders": [movie_root.to_string_lossy()]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create library failed: {lib_json}");
    let movie_lib_id = json_id(&lib_json["id"]);

    // 1. Atomic POST /api/v1/media/request (auto-picks movie library + default root folder)
    let (status, _, _, req_json) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/media/request",
        &auth,
        Some(json!({
            "media_type": "movie",
            "title": "Dune: Part Two",
            "year": 2024,
            "tmdb_id": 693134,
            "imdb_id": "tt15239678",
            "monitored": true,
            "search_on_add": false
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "request_media failed: {req_json}");
    let media_id = json_id(&req_json["media_item"]["id"]);
    let target_id = json_id(&req_json["target"]["summary"]["id"]);
    assert_eq!(
        json_id(&req_json["target"]["summary"]["library_id"]),
        movie_lib_id
    );

    // 2. Direct local lookup on GET /api/v1/media by tmdb_id, imdb_id, library_id, monitored, has_file
    let (status, _, _, list_json) = send_with_raw(
        &app,
        Method::GET,
        &format!(
            "/api/v1/media?tmdb_id=693134&imdb_id=tt15239678&library_id={movie_lib_id}&monitored=true&has_file=false"
        ),
        &auth,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list_json["total"].as_u64(), Some(1));
    assert_eq!(json_id(&list_json["items"][0]["id"]), media_id);

    // Non-matching external ID returns 0 results without hitting TMDB
    let (status, _, _, empty_json) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/media?tmdb_id=99999999",
        &auth,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(empty_json["total"].as_u64(), Some(0));

    // 3. Upsert a media file, then exercise GET /api/v1/files, GET /api/v1/files/{id}, PATCH /api/v1/files/{id}
    let file = runtime
        .targets
        .upsert_media_file(UpsertMediaFileInput {
            version_target_id: VersionTargetId::new(target_id),
            relative_path: "Dune Part Two (2024) 2160p Remux.mkv".to_string(),
            size_bytes: 50_000_000_000,
            part_number: None,
            resolution: Some("2160p".to_string()),
            video_codec: Some("HEVC".to_string()),
            hdr_format: Some("DV HDR10".to_string()),
            audio_codec: Some("TrueHD Atmos".to_string()),
            audio_channels: Some("7.1".to_string()),
            audio_languages: Some("en".to_string()),
            subtitle_languages: Some("en".to_string()),
            release_group: Some("FraMeSToR".to_string()),
            quality_source: Some("Bluray".to_string()),
            quality_tier: Some("Remux-2160p".to_string()),
            custom_format_score: Some(1500),
            edition: None,
            original_filename: None,
            indexer_flags: vec![],
            revision: None,
            media_info_json: None,
            episode_ids: Vec::new(),
        })
        .await
        .unwrap();

    let (status, _, _, files_json) = send_with_raw(
        &app,
        Method::GET,
        &format!("/api/v1/files?media_item_id={media_id}"),
        &auth,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(files_json["total"].as_u64(), Some(1));
    assert_eq!(json_id(&files_json["items"][0]["id"]), file.id.as_i64());

    let (status, _, _, updated_file) = send_with_raw(
        &app,
        Method::PATCH,
        &format!("/api/v1/files/{}", file.id.as_i64()),
        &auth,
        Some(json!({ "edition": "IMAX Enhanced" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(updated_file["edition"].as_str(), Some("IMAX Enhanced"));

    // 4. Episodes endpoints: create a series + sync episodes, then GET /api/v1/episodes & /api/v1/episodes/{id}
    let series = runtime
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Severance".to_string(),
            year: Some(2022),
            overview: None,
            status: None,
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(50),
            content_rating: None,
            original_language: Some("en".to_string()),
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: None,
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::TmdbTv, "95396".to_string())],
            aliases: Vec::new(),
            genres: Vec::new(),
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
                name: Some("Season 1".to_string()),
                overview: None,
                poster_url: None,
                air_date: Some("2022-02-18".to_string()),
                episodes: vec![UpsertEpisodeInput {
                    episode_number: 1,
                    tvdb_id: None,
                    absolute_number: Some(1),
                    scene_season_number: None,
                    scene_episode_number: None,
                    scene_absolute_number: None,
                    title: Some("Good News About Hell".to_string()),
                    overview: None,
                    air_date: Some("2022-02-18".to_string()),
                    air_timestamp: None,
                    runtime_mins: Some(57),
                }],
            }],
            None,
        )
        .await
        .unwrap();

    let (status, _, _, eps_json) = send_with_raw(
        &app,
        Method::GET,
        &format!("/api/v1/episodes?media_item_id={}&season_number=1", series.id.as_i64()),
        &auth,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(eps_json["total"].as_u64(), Some(1));
    let ep_id = json_id(&eps_json["items"][0]["id"]);

    let (status, _, _, ep_detail) = send_with_raw(
        &app,
        Method::GET,
        &format!("/api/v1/episodes/{ep_id}"),
        &auth,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ep_detail["title"].as_str(), Some("Good News About Hell"));

    // 5. POST /api/v1/releases/parse
    let (status, _, _, parsed) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/releases/parse",
        &auth,
        Some(json!({ "title": "Dune.Part.Two.2024.2160p.UHD.BluRay.REMUX.HEVC.TrueHD.7.1.Atmos-FraMeSToR" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(parsed["year"].as_i64(), Some(2024));
    assert_eq!(parsed["resolution"].as_str(), Some("2160p"));

    // 6. POST /api/v1/media-management/import/scan
    let import_dir = dir.path().join("incoming");
    std::fs::create_dir_all(&import_dir).unwrap();
    let sample_mkv = import_dir.join("Dune.Part.Two.2024.1080p.BluRay.x264-GROUP.mkv");
    std::fs::write(&sample_mkv, b"fake video bytes").unwrap();

    let (status, _, _, scan_json) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/media-management/import/scan",
        &auth,
        Some(json!({ "folder": import_dir.to_string_lossy() })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let arr = scan_json.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(json_id(&arr[0]["media_item_id"]), media_id);
    assert_eq!(json_id(&arr[0]["version_target_id"]), target_id);

    // 7. GET /api/v1/downloads/queue/status
    let (status, _, _, q_status) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/downloads/queue/status",
        &auth,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(q_status["total_count"].as_u64(), Some(0));

    // 8. Interactive API docs at /api/docs and /api/docs/app.js
    let (docs_status, _, docs_raw, _) =
        send_with_raw(&app, Method::GET, "/api/docs", &[], None).await;
    assert_eq!(docs_status, StatusCode::OK);
    assert!(docs_raw.contains("Marquee v2 API Explorer"));

    let (js_status, _, js_raw, _) =
        send_with_raw(&app, Method::GET, "/api/docs/app.js", &[], None).await;
    assert_eq!(js_status, StatusCode::OK);
    assert!(js_raw.contains("v1/openapi.json"));
}

#[tokio::test]
async fn api_key_expiration_and_arr_v3_parity_endpoints_work() {
    let (dir, runtime, app, admin, api_key) =
        boot_admin_env("arr_v3_parity.db", Default::default()).await;
    let auth = [("X-Api-Key", api_key.as_str())];

    // 1. Verify API key expiration enforcement in AuthService
    let (exp_summary, exp_raw) = runtime
        .auth
        .create_api_key_with_options(
            admin.user_id,
            "Short Lived",
            None,
            Some(Utc::now() + Duration::hours(1)),
            Default::default(),
        )
        .await
        .unwrap();
    assert!(exp_summary.expires_at.is_some());
    assert!(runtime.auth.authenticate_api_key(&exp_raw).await.is_ok());

    let updated = runtime
        .auth
        .update_api_key_with_audit(
            admin.user_id,
            exp_summary.id,
            Some("Renamed Key"),
            None,
            Some(None),
            Default::default(),
        )
        .await
        .unwrap();
    assert_eq!(updated.name, "Renamed Key");
    assert!(updated.expires_at.is_none());

    // 2. Arr v3 /indexer CRUD (Prowlarr Torznab wire format)
    let (status, _, _, schema) = send_with_raw(
        &app,
        Method::GET,
        "/api/v3/indexer/schema",
        &auth,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(schema.as_array().unwrap().len() >= 2);

    let (status, _, _, created_idx) = send_with_raw(
        &app,
        Method::POST,
        "/api/v3/indexer",
        &auth,
        Some(json!({
            "name": "Prowlarr Test Indexer",
            "implementation": "Torznab",
            "protocol": "torrent",
            "enableRss": true,
            "enableAutomaticSearch": true,
            "enableInteractiveSearch": true,
            "priority": 25,
            "fields": [
                { "name": "baseUrl", "value": "https://prowlarr.example.com/1/" },
                { "name": "apiPath", "value": "/api" },
                { "name": "apiKey", "value": "secret-indexer-key" },
                { "name": "categories", "value": [2000, 5000] },
                { "name": "minimumSeeders", "value": 2 }
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "indexer create failed: {created_idx}");
    let idx_id = created_idx["id"].as_i64().unwrap();

    let (status, _, _, list_idx) =
        send_with_raw(&app, Method::GET, "/api/v3/indexer", &auth, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list_idx.as_array().unwrap().len(), 1);

    let (status, _, _, _) = send_with_raw(
        &app,
        Method::DELETE,
        &format!("/api/v3/indexer/{idx_id}"),
        &auth,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // 3. Arr v3 /downloadclient CRUD + /remotepathmapping CRUD
    let (status, _, _, created_dc) = send_with_raw(
        &app,
        Method::POST,
        "/api/v3/downloadclient",
        &auth,
        Some(json!({
            "name": "qBittorrent Main",
            "implementation": "QBittorrent",
            "enable": true,
            "priority": 1,
            "fields": [
                { "name": "host", "value": "qbittorrent.local" },
                { "name": "port", "value": 8080 },
                { "name": "useSsl", "value": false },
                { "name": "username", "value": "admin" },
                { "name": "password", "value": "secretpass" },
                { "name": "movieCategory", "value": "movies" }
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "dc create failed: {created_dc}");
    let dc_id = created_dc["id"].as_i64().unwrap();

    let (status, _, _, _) = send_with_raw(
        &app,
        Method::DELETE,
        &format!("/api/v3/downloadclient/{dc_id}"),
        &auth,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, _, created_rpm) = send_with_raw(
        &app,
        Method::POST,
        "/api/v3/remotepathmapping",
        &auth,
        Some(json!({
            "host": "qbittorrent.local",
            "remotePath": "/downloads/",
            "localPath": "/mnt/downloads/"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let rpm_id = created_rpm["id"].as_i64().unwrap();
    let (status, _, _, _) = send_with_raw(
        &app,
        Method::DELETE,
        &format!("/api/v3/remotepathmapping/{rpm_id}"),
        &auth,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // 4. Arr v3 /notification CRUD
    let (status, _, _, created_notif) = send_with_raw(
        &app,
        Method::POST,
        "/api/v3/notification",
        &auth,
        Some(json!({
            "name": "Cross-Seed Webhook",
            "implementation": "Webhook",
            "onGrab": true,
            "onDownload": true,
            "fields": [
                { "name": "url", "value": "https://hooks.example.com/marquee" }
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "notif create failed: {created_notif}");
    let notif_id = created_notif["id"].as_i64().unwrap();
    let (status, _, _, _) = send_with_raw(
        &app,
        Method::DELETE,
        &format!("/api/v3/notification/{notif_id}"),
        &auth,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // 5. Arr v3 /manualimport GET scan + /collection GET + ClearBlocklist command
    let scan_dir = dir.path().join("arr_incoming");
    std::fs::create_dir_all(&scan_dir).unwrap();
    std::fs::write(scan_dir.join("Example.Movie.2024.1080p.WEB-DL.mkv"), b"video").unwrap();

    let encoded_dir = url::form_urlencoded::byte_serialize(
        scan_dir.to_string_lossy().as_bytes(),
    )
    .collect::<String>();
    let (status, _, _, mi_json) = send_with_raw(
        &app,
        Method::GET,
        &format!("/api/v3/manualimport?folder={encoded_dir}"),
        &auth,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(mi_json.as_array().unwrap().len(), 1);

    let (status, _, _, col_json) =
        send_with_raw(&app, Method::GET, "/radarr/api/v3/collection", &auth, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(col_json.is_array());

    let (status, _, _, cmd_json) = send_with_raw(
        &app,
        Method::POST,
        "/api/v3/command",
        &auth,
        Some(json!({ "name": "ClearBlocklist" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(cmd_json["name"].as_str(), Some("ClearBlocklist"));
}
