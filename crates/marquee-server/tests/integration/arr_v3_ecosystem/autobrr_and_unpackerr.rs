//! Integration tests for Workstream W4: Autobrr `POST /api/v3/release/push` and Unpackerr
//! path-scoped `DownloadedMoviesScan` / `DownloadedEpisodesScan` commands.

use std::time::Duration;

use marquee_core::{
    AddBlocklistInput, PageRequest, PreferredProtocol, SaveDelayProfileInput,
    SaveDownloadClientInput, SaveRemotePathMappingInput,
};
use marquee_domain::naming::MediaManagementConfig;
use marquee_domain::{DelayedGrabState, DownloadClientType, DownloadProtocol, JobState};

use super::*;

async fn run_job_to_completion(runtime: &Arc<AppRuntime>, job_id: JobId) -> marquee_core::JobView {
    runtime.jobs.dispatch_due_once(runtime).await.unwrap();
    for _ in 0..100 {
        let job = runtime.jobs.get(job_id).await.unwrap();
        if matches!(
            job.state,
            JobState::Succeeded | JobState::Failed | JobState::Cancelled
        ) {
            return job;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    runtime.jobs.get(job_id).await.unwrap()
}

#[tokio::test]
async fn autobrr_release_push_movie_series_delay_scope_rejections_and_security() {
    let (dir, runtime, app, admin, admin_key) =
        boot_admin_env("arr_v3_autobrr_push.sqlite", ProxyConfig::default()).await;

    let movies_root_a = dir.path().join("movies_a");
    let movies_root_b = dir.path().join("movies_b");
    let tv_root = dir.path().join("tv");
    let blackhole_dir = dir.path().join("blackhole");
    std::fs::create_dir_all(&movies_root_a).unwrap();
    std::fs::create_dir_all(&movies_root_b).unwrap();
    std::fs::create_dir_all(&tv_root).unwrap();
    std::fs::create_dir_all(&blackhole_dir).unwrap();

    let profiles = runtime.quality.list_profiles().await.unwrap();
    let default_profile_id = profiles[0].id;
    let default_tv_profile_id = profiles
        .iter()
        .find(|p| {
            matches!(
                p.media_type,
                marquee_domain::VirtualMediaType::Series | marquee_domain::VirtualMediaType::Any
            )
        })
        .unwrap()
        .id;

    let _movie_lib_a = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "Movies A".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: Some(default_profile_id),
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Announced,
            default_use_season_folders: true,
            monitor_on_scan: true,
            enabled: true,
            is_default: true,
            root_folders: vec![movies_root_a.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let movie_lib_b = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "Movies B".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: Some(default_profile_id),
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Announced,
            default_use_season_folders: true,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            root_folders: vec![movies_root_b.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let _tv_lib = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "TV".to_string(),
            media_type: MediaType::Series,
            default_quality_profile_id: Some(default_tv_profile_id),
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Announced,
            default_use_season_folders: true,
            monitor_on_scan: true,
            enabled: true,
            is_default: true,
            root_folders: vec![tv_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    // Configure an enabled Torrent Blackhole download client so grabs succeed without external HTTP.
    let _client = runtime
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            name: "Blackhole Torrent".to_string(),
            client_type: DownloadClientType::TorrentBlackhole,
            base_url: blackhole_dir.to_string_lossy().to_string(),
            username: None,
            secret: None,
            category_movies: Some("movies".to_string()),
            category_tv: Some("tv".to_string()),
            category_anime: Some("anime".to_string()),
            priority: 1,
            enabled: true,
            remove_completed: false,
            remove_failed: false,
            add_paused: false,
            ignore_tls_errors: false,
            options: Default::default(),
            seed_relocate_path: None,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    // Add monitored movie in Library A via Radarr v3.
    let (st, movie_json) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/movie",
        Some(&admin_key),
        Some(json!({
            "title": "Dune Part Two",
            "year": 2024,
            "tmdbId": 693134,
            "imdbId": "tt15239678",
            "qualityProfileId": default_profile_id.as_i64(),
            "rootFolderPath": movies_root_a.to_string_lossy(),
            "monitored": true,
            "minimumAvailability": "announced",
            "addOptions": { "searchForMovie": false }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "add movie failed: {movie_json}");
    let movie_target_id = movie_json["id"].as_i64().unwrap();

    // Add second monitored movie in Library A for delay profile test.
    let (st, delayed_movie_json) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/movie",
        Some(&admin_key),
        Some(json!({
            "title": "Arrival",
            "year": 2016,
            "tmdbId": 329865,
            "imdbId": "tt2543164",
            "qualityProfileId": default_profile_id.as_i64(),
            "rootFolderPath": movies_root_a.to_string_lossy(),
            "monitored": true,
            "minimumAvailability": "announced",
            "addOptions": { "searchForMovie": false }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let delayed_movie_target_id = delayed_movie_json["id"].as_i64().unwrap();

    // Add monitored series + S01E01 in TV library.
    let (st, series_json) = arr_req(
        &app,
        Method::POST,
        "/sonarr/api/v3/series",
        Some(&admin_key),
        Some(json!({
            "title": "Severance",
            "year": 2022,
            "tvdbId": 371980,
            "qualityProfileId": default_tv_profile_id.as_i64(),
            "rootFolderPath": tv_root.to_string_lossy(),
            "monitored": true,
            "addOptions": { "searchForMissingEpisodes": false }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "add series failed: {series_json}");
    let series_target_id = series_json["id"].as_i64().unwrap();
    let series_detail = runtime
        .targets
        .get_target(VersionTargetId::new(series_target_id))
        .await
        .unwrap();
    runtime
        .catalog
        .sync_seasons_and_episodes(
            series_detail.summary.media_item_id,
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
                    runtime_mins: Some(55),
                }],
            }],
            None,
        )
        .await
        .unwrap();
    let series_detail = runtime
        .targets
        .get_target(VersionTargetId::new(series_target_id))
        .await
        .unwrap();
    let ep1_id = series_detail.episodes[0].episode_id;

    let valid_magnet_1 =
        "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=Dune.Part.Two&tr=https://tracker.example/announce?passkey=SUPERSECRET123";
    let valid_magnet_2 =
        "magnet:?xt=urn:btih:fedcba9876543210fedcba9876543210fedcba98&dn=Severance.S01E01";
    let valid_magnet_3 =
        "magnet:?xt=urn:btih:1111111111111111111111111111111111111111&dn=Arrival.2016";

    // 1. RBAC: key without `queue.manage` -> 403 Forbidden.
    let (_, lib_only_key) = runtime
        .auth
        .create_api_key(
            admin.user_id,
            "LibOnlyPush",
            Some(vec!["library.view".to_string(), "library.manage".to_string()]),
        )
        .await
        .unwrap();
    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/release/push",
        Some(&lib_only_key),
        Some(json!({
            "title": "Dune.Part.Two.2024.1080p.WEB-DL.DDP5.1.H.264-FLUX",
            "downloadUrl": valid_magnet_1,
            "protocol": "torrent"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 2. Security validation: SSRF metadata URL, file:// scheme, missing fields, invalid protocol -> 400.
    for bad_payload in [
        json!({
            "title": "Dune.Part.Two.2024.1080p.WEB-DL-FLUX",
            "downloadUrl": "http://169.254.169.254/latest/meta-data",
            "protocol": "torrent"
        }),
        json!({
            "title": "Dune.Part.Two.2024.1080p.WEB-DL-FLUX",
            "downloadUrl": "file:///etc/passwd",
            "protocol": "torrent"
        }),
        json!({
            "downloadUrl": valid_magnet_1,
            "protocol": "torrent"
        }),
        json!({
            "title": "Dune.Part.Two.2024.1080p.WEB-DL-FLUX",
            "downloadUrl": valid_magnet_1,
            "protocol": "ftp"
        }),
    ] {
        let (st, _) = arr_req(
            &app,
            Method::POST,
            "/radarr/api/v3/release/push",
            Some(&admin_key),
            Some(bad_payload),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }

    // 3. Scope isolation: movie release pushed to /sonarr or wrong /arr/library/{lib_b} -> rejected, not grabbed.
    let (st, sonarr_wrong) = arr_req(
        &app,
        Method::POST,
        "/sonarr/api/v3/release/push",
        Some(&admin_key),
        Some(json!({
            "title": "Dune.Part.Two.2024.1080p.WEB-DL.H.264-FLUX",
            "downloadUrl": valid_magnet_1,
            "protocol": "torrent",
            "tmdbId": 693134
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let sw0 = &sonarr_wrong.as_array().unwrap()[0];
    assert_eq!(sw0["approved"], false);
    assert_eq!(sw0["rejected"], true);
    assert!(!sw0["rejections"].as_array().unwrap().is_empty());

    let (st, lib_b_wrong) = arr_req(
        &app,
        Method::POST,
        &format!("/arr/library/{}/api/v3/release/push", movie_lib_b.id.as_i64()),
        Some(&admin_key),
        Some(json!({
            "title": "Dune.Part.Two.2024.1080p.WEB-DL.H.264-FLUX",
            "downloadUrl": valid_magnet_1,
            "protocol": "torrent",
            "tmdbId": 693134
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let lb0 = &lib_b_wrong.as_array().unwrap()[0];
    assert_eq!(lb0["approved"], false);
    assert_eq!(lb0["rejected"], true);
    let (st, hist_before) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/history?page=1&pageSize=20",
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        hist_before["totalRecords"].as_i64(),
        Some(0),
        "out-of-scope pushes must not grab"
    );

    // 4. Rejection case: blocklisted release returns 200 OK with rejected=true and does not grab.
    let block_title = "Dune.Part.Two.2024.1080p.WEB-DL.DDP5.1.H.264-BADGRP";
    runtime
        .acquisition
        .add_blocklist_entry(AddBlocklistInput {
            media_item_id: None,
            episode_ids: Vec::new(),
            indexer_name: Some("AutobrrTest".to_string()),
            protocol: DownloadProtocol::Torrent,
            release_title: block_title.to_string(),
            download_id: None,
            reason: "Test blocklist".to_string(),
        })
        .await
        .unwrap();
    let (st, blocked_resp) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/release/push",
        Some(&admin_key),
        Some(json!({
            "title": block_title,
            "downloadUrl": valid_magnet_1,
            "protocol": "torrent",
            "tmdbId": 693134
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let br0 = &blocked_resp.as_array().unwrap()[0];
    assert_eq!(br0["approved"], false);
    assert_eq!(br0["rejected"], true);
    assert_eq!(br0["movieId"], movie_target_id);
    assert!(
        br0["rejections"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r.as_str().unwrap_or_default().contains("blocklist")),
        "expected blocklist rejection: {br0}"
    );
    let (st, hist_blocked) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/history?page=1&pageSize=20",
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(hist_blocked["totalRecords"].as_i64(), Some(0));

    // 5. Rejection case: disallowed quality (CAM) returns 200 OK with rejected=true and does not grab.
    let (st, cam_resp) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/release/push",
        Some(&admin_key),
        Some(json!({
            "title": "Dune.Part.Two.2024.CAM.x264-CAMGRP",
            "downloadUrl": valid_magnet_1,
            "protocol": "torrent",
            "tmdbId": 693134
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let cam0 = &cam_resp.as_array().unwrap()[0];
    assert_eq!(cam0["approved"], false);
    assert_eq!(cam0["rejected"], true);
    assert!(!cam0["rejections"].as_array().unwrap().is_empty());

    // 6. Approved movie push under /radarr/api/v3/release/push grabs and redacts passkey.
    let (st, movie_push) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/release/push",
        Some(&admin_key),
        Some(json!({
            "title": "Dune.Part.Two.2024.1080p.WEB-DL.DDP5.1.H.264-FLUX",
            "downloadUrl": valid_magnet_1,
            "protocol": "torrent",
            "indexer": "MyIRCTracker",
            "size": 8_500_000_000i64,
            "seeders": 42,
            "tmdbId": 693134,
            "publishDate": "2024-05-01T12:00:00Z"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "movie push failed: {movie_push}");
    let mp0 = &movie_push.as_array().unwrap()[0];
    assert_eq!(mp0["approved"], true, "expected approved movie push: {mp0}");
    assert_eq!(mp0["rejected"], false);
    assert_eq!(mp0["movieId"], movie_target_id);
    assert_eq!(mp0["indexer"], "MyIRCTracker");
    assert!(
        !mp0["downloadUrl"]
            .as_str()
            .unwrap_or_default()
            .contains("SUPERSECRET123"),
        "downloadUrl secret must be redacted: {mp0}"
    );
    let (st, hist_after_movie) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/history?page=1&pageSize=20",
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(hist_after_movie["totalRecords"].as_i64(), Some(1));
    assert_eq!(
        hist_after_movie["records"][0]["movieId"].as_i64(),
        Some(movie_target_id)
    );
    assert_eq!(hist_after_movie["records"][0]["eventType"], "grabbed");

    // 6b. Pushing the same movie again while an active download claim exists -> rejected, not double-grabbed.
    let (st, dup_push) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/release/push",
        Some(&admin_key),
        Some(json!({
            "title": "Dune.Part.Two.2024.1080p.WEB-DL.DDP5.1.H.264-FLUX",
            "downloadUrl": valid_magnet_1,
            "protocol": "torrent",
            "tmdbId": 693134
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let dp_dup = &dup_push.as_array().unwrap()[0];
    assert_eq!(dp_dup["approved"], false);
    assert_eq!(dp_dup["rejected"], true);
    assert!(
        dp_dup["rejections"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r.as_str().unwrap_or_default().contains("active download claim")),
        "expected active download claim rejection: {dp_dup}"
    );

    // 7. Approved series/episode push under /sonarr/api/v3/release/push matches S01E01 and grabs.
    let (st, series_push) = arr_req(
        &app,
        Method::POST,
        "/sonarr/api/v3/release/push",
        Some(&admin_key),
        Some(json!({
            "title": "Severance.S01E01.1080p.WEB-DL.DDP5.1.H.264-NTb",
            "downloadUrl": valid_magnet_2,
            "protocol": "torrent",
            "tvdbId": 371980,
            "indexer": "TVIRC",
            "publishDate": "2024-05-01T12:00:00Z"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "series push failed: {series_push}");
    let sp0 = &series_push.as_array().unwrap()[0];
    assert_eq!(sp0["approved"], true, "expected approved series push: {sp0}");
    assert_eq!(sp0["rejected"], false);
    assert_eq!(sp0["seriesId"], series_target_id);
    assert_eq!(sp0["episodeIds"], json!([ep1_id.as_i64()]));
    let (st, sonarr_hist) = arr_req(
        &app,
        Method::GET,
        "/sonarr/api/v3/history?page=1&pageSize=20",
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(sonarr_hist["totalRecords"].as_i64(), Some(1));
    assert_eq!(
        sonarr_hist["records"][0]["seriesId"].as_i64(),
        Some(series_target_id)
    );

    // 8. Delay profile test: configure a 60-minute torrent delay and push Arrival with publishDate=now.
    let delay_tag = runtime.tags.create("autobrr-delay").await.unwrap();
    runtime
        .targets
        .update_target(
            VersionTargetId::new(delayed_movie_target_id),
            marquee_core::UpdateVersionTargetInput {
                tag_ids: Some(vec![delay_tag.id]),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    runtime
        .quality
        .create_delay_profile(SaveDelayProfileInput {
            name: "Autobrr Delay".to_string(),
            priority: 1,
            enabled: true,
            is_default: false,
            media_type: marquee_domain::RuleMediaScope::Any,
            enable_usenet: true,
            enable_torrent: true,
            preferred_protocol: PreferredProtocol::Torrent,
            usenet_delay_mins: 0,
            torrent_delay_mins: 60,
            fallback_protocol_delay_mins: 0,
            min_usenet_age_mins: 0,
            bypass_if_highest_quality: false,
            bypass_if_above_cf_score: None,
            tag_ids: vec![delay_tag.id],
        })
        .await
        .unwrap();
    let (st, delayed_push) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/release/push",
        Some(&admin_key),
        Some(json!({
            "title": "Arrival.2016.1080p.WEB-DL.DDP5.1.H.264-NTb",
            "downloadUrl": valid_magnet_3,
            "protocol": "torrent",
            "tmdbId": 329865,
            "publishDate": chrono::Utc::now().to_rfc3339()
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let dp0 = &delayed_push.as_array().unwrap()[0];
    assert_eq!(dp0["approved"], true, "expected delayed push approved: {dp0}");
    let pending = runtime
        .acquisition
        .list_pending_delayed_grabs(Some(DelayedGrabState::Pending), None, PageRequest::default())
        .await
        .unwrap();
    assert_eq!(pending.items.len(), 1);
    assert_eq!(
        pending.items[0].version_target_id,
        VersionTargetId::new(delayed_movie_target_id)
    );

    // 9. Read-Only Safe Mode rejects release push cleanly with 403.
    let mut ro_cfg = MediaManagementConfig::preset_trash();
    ro_cfg.use_ffprobe = false;
    ro_cfg.read_only_mode = true;
    runtime
        .importer
        .update_media_management_config(ro_cfg)
        .await
        .unwrap();
    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/release/push",
        Some(&admin_key),
        Some(json!({
            "title": "Dune.Part.Two.2024.2160p.WEB-DL.H.265-FLUX",
            "downloadUrl": valid_magnet_1,
            "protocol": "torrent",
            "tmdbId": 693134
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn wave5c_push_release_fails_closed_on_invalid_or_disabled_client_id() {
    let (_dir, runtime, app, _admin, admin_key) =
        boot_admin_env("arr_v3_push_pin_5c.sqlite", ProxyConfig::default()).await;

    let disabled_dc = runtime
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "Disabled Torrent 5C".to_string(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: "http://127.0.0.1:18080".to_string(),
            username: None,
            secret: None,
            category_movies: Some("movies".to_string()),
            category_tv: None,
            category_anime: None,
            priority: 1,
            enabled: false,
            remove_completed: false,
            remove_failed: false,
            add_paused: false,
            ignore_tls_errors: false,
            seed_relocate_path: None,
            tag_ids: vec![],
        })
        .await
        .unwrap();
    let usenet_dc = runtime
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "Usenet 5C".to_string(),
            client_type: DownloadClientType::Sabnzbd,
            base_url: "http://127.0.0.1:18081".to_string(),
            username: None,
            secret: Some("sabkey".to_string()),
            category_movies: Some("movies".to_string()),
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
        .await
        .unwrap();

    let magnet = "magnet:?xt=urn:btih:6666666666666666666666666666666666666666";
    for (body, expected) in [
        (
            json!({ "title": "Movie.2024.1080p.WEB-DL", "downloadUrl": magnet, "protocol": "torrent", "downloadClientId": -1 }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({ "title": "Movie.2024.1080p.WEB-DL", "downloadUrl": magnet, "protocol": "torrent", "downloadClientId": "abc" }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({ "title": "Movie.2024.1080p.WEB-DL", "downloadUrl": magnet, "protocol": "torrent", "indexerId": -5 }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({ "title": "Movie.2024.1080p.WEB-DL", "downloadUrl": magnet, "protocol": "torrent", "downloadClientId": 999_999_999 }),
            StatusCode::NOT_FOUND,
        ),
        (
            json!({ "title": "Movie.2024.1080p.WEB-DL", "downloadUrl": magnet, "protocol": "torrent", "downloadClientId": disabled_dc.id.as_i64() }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({ "title": "Movie.2024.1080p.WEB-DL", "downloadUrl": magnet, "protocol": "torrent", "downloadClientId": usenet_dc.id.as_i64() }),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let (st, _) = arr_req(
            &app,
            Method::POST,
            "/radarr/api/v3/release/push",
            Some(&admin_key),
            Some(body.clone()),
        )
        .await;
        assert_eq!(st, expected, "unexpected status for {body}");
    }

    // Autobrr Go zero-value (0) stays allowed as None (no client pinned -> 200 rejected unknown target).
    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/release/push",
        Some(&admin_key),
        Some(json!({
            "title": "UnknownMovie.2024.1080p.WEB-DL",
            "downloadUrl": magnet,
            "protocol": "torrent",
            "downloadClientId": 0,
            "indexerId": 0
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
}

#[tokio::test]
async fn unpackerr_path_scoped_downloaded_scans_dedup_import_and_security() {
    let (dir, runtime, app, admin, admin_key) =
        boot_admin_env("arr_v3_unpackerr_scan.sqlite", ProxyConfig::default()).await;

    let movies_root = dir.path().join("movies_unp");
    let tv_root = dir.path().join("tv_unp");
    let unpack_root = dir.path().join("unpack_downloads");
    let outside_root = dir.path().join("outside_secret");
    std::fs::create_dir_all(&movies_root).unwrap();
    std::fs::create_dir_all(&tv_root).unwrap();
    std::fs::create_dir_all(&unpack_root).unwrap();
    std::fs::create_dir_all(&outside_root).unwrap();

    // Register remote path mapping for `unpack_root` so non-system.settings callers with
    // `queue.manage` can trigger Unpackerr scans inside `unpack_root` but NOT `outside_root`.
    runtime
        .acquisition
        .create_remote_path_mapping(SaveRemotePathMappingInput {
            host: "*".to_string(),
            remote_path: "/downloads/unpacked".to_string(),
            local_path: unpack_root.to_string_lossy().to_string(),
        })
        .await
        .unwrap();

    let profiles = runtime.quality.list_profiles().await.unwrap();
    let default_profile_id = profiles[0].id;
    let default_tv_profile_id = profiles
        .iter()
        .find(|p| {
            matches!(
                p.media_type,
                marquee_domain::VirtualMediaType::Series | marquee_domain::VirtualMediaType::Any
            )
        })
        .unwrap()
        .id;

    let _movie_lib = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "Movies Unpackerr".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: Some(default_profile_id),
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: true,
            enabled: true,
            is_default: true,
            root_folders: vec![movies_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let _tv_lib = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "TV Unpackerr".to_string(),
            media_type: MediaType::Series,
            default_quality_profile_id: Some(default_tv_profile_id),
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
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
        .unwrap();

    // Add movie target & TV target + S01E01.
    let (st, movie_json) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/movie",
        Some(&admin_key),
        Some(json!({
            "title": "Inception",
            "year": 2010,
            "tmdbId": 27205,
            "qualityProfileId": default_profile_id.as_i64(),
            "rootFolderPath": movies_root.to_string_lossy(),
            "monitored": true,
            "addOptions": { "searchForMovie": false }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let movie_target_id = VersionTargetId::new(movie_json["id"].as_i64().unwrap());

    let (st, series_json) = arr_req(
        &app,
        Method::POST,
        "/sonarr/api/v3/series",
        Some(&admin_key),
        Some(json!({
            "title": "Andor",
            "year": 2022,
            "tvdbId": 393189,
            "qualityProfileId": default_tv_profile_id.as_i64(),
            "rootFolderPath": tv_root.to_string_lossy(),
            "monitored": true,
            "addOptions": { "searchForMissingEpisodes": false }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let series_target_id = VersionTargetId::new(series_json["id"].as_i64().unwrap());
    let series_detail = runtime.targets.get_target(series_target_id).await.unwrap();
    runtime
        .catalog
        .sync_seasons_and_episodes(
            series_detail.summary.media_item_id,
            vec![UpsertSeasonInput {
                season_number: 1,
                name: Some("Season 1".to_string()),
                overview: None,
                poster_url: None,
                air_date: Some("2022-09-21".to_string()),
                episodes: vec![UpsertEpisodeInput {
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
                }],
            }],
            None,
        )
        .await
        .unwrap();
    let series_detail = runtime.targets.get_target(series_target_id).await.unwrap();
    let ep1_id = series_detail.episodes[0].episode_id;

    // Scoped keys:
    // - `queue_only_key`: `queue.manage` + `queue.view` + `library.view` (can run parameterless
    //   CDH polling, MUST be rejected with 403 for path-scoped scans that import/move files).
    // - `no_delete_key`: adds `library.manage` without `library.delete` (still rejected with 403).
    // - `unpackerr_key`: `queue.manage` + `library.manage` + `library.delete` (NO `system.settings`).
    let (_, queue_only_key) = runtime
        .auth
        .create_api_key(
            admin.user_id,
            "QueueOnlyKey",
            Some(vec![
                "queue.manage".to_string(),
                "queue.view".to_string(),
                "library.view".to_string(),
            ]),
        )
        .await
        .unwrap();
    let (_, no_delete_key) = runtime
        .auth
        .create_api_key(
            admin.user_id,
            "QueueLibManageNoDeleteKey",
            Some(vec![
                "queue.manage".to_string(),
                "queue.view".to_string(),
                "library.view".to_string(),
                "library.manage".to_string(),
            ]),
        )
        .await
        .unwrap();
    let (_, unpackerr_key) = runtime
        .auth
        .create_api_key(
            admin.user_id,
            "UnpackerrKey",
            Some(vec![
                "queue.manage".to_string(),
                "queue.view".to_string(),
                "library.view".to_string(),
                "library.manage".to_string(),
                "library.delete".to_string(),
            ]),
        )
        .await
        .unwrap();

    // 1. Reject path / downloadClientId / importMode on unrelated commands (e.g. RssSync).
    for field_payload in [
        json!({ "name": "RssSync", "path": unpack_root.to_string_lossy() }),
        json!({ "name": "RssSync", "downloadClientId": "abc123" }),
        json!({ "name": "RssSync", "importMode": "Move" }),
    ] {
        let (st, _) = arr_req(
            &app,
            Method::POST,
            "/radarr/api/v3/command",
            Some(&admin_key),
            Some(field_payload),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }

    // 2. Reject scope mismatch: DownloadedEpisodesScan on Radarr, DownloadedMoviesScan on Sonarr.
    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/command",
        Some(&admin_key),
        Some(json!({ "name": "DownloadedEpisodesScan" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/sonarr/api/v3/command",
        Some(&admin_key),
        Some(json!({ "name": "DownloadedMoviesScan" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 3. Reject path traversal (`..`), relative path, unknown importMode -> 400.
    for bad_cmd in [
        json!({ "name": "DownloadedMoviesScan", "path": format!("{}/../outside", unpack_root.display()) }),
        json!({ "name": "DownloadedMoviesScan", "path": "relative/unpack/folder" }),
        json!({ "name": "DownloadedMoviesScan", "path": unpack_root.to_string_lossy(), "importMode": "Symlink" }),
    ] {
        let (st, _) = arr_req(
            &app,
            Method::POST,
            "/radarr/api/v3/command",
            Some(&admin_key),
            Some(bad_cmd),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }

    // 4a. Reject path-scoped scan without `library.manage` + `library.delete` -> 403.
    for (label, key) in [
        ("queue.manage-only", &queue_only_key),
        ("missing library.delete", &no_delete_key),
    ] {
        let (st, resp) = arr_req(
            &app,
            Method::POST,
            "/radarr/api/v3/command",
            Some(key),
            Some(json!({
                "name": "DownloadedMoviesScan",
                "path": unpack_root.to_string_lossy(),
                "importMode": "Move"
            })),
        )
        .await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "path-scoped DownloadedMoviesScan must require library.manage + library.delete ({label}): {resp}"
        );
    }

    // 4b. Reject path outside configured roots / remote path mappings without `system.settings` -> 403.
    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/command",
        Some(&unpackerr_key),
        Some(json!({
            "name": "DownloadedMoviesScan",
            "path": outside_root.to_string_lossy(),
            "importMode": "Auto"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 5. Two different paths enqueue two distinct jobs (dedup keys do not collide), while
    //    re-submitting the exact same path deduplicates to the existing queued job.
    let path_a = unpack_root.join("Inception.2010.1080p.BluRay_unpackerred");
    let path_b = unpack_root.join("Other.Movie.2020.1080p_unpackerred");
    std::fs::create_dir_all(&path_a).unwrap();
    std::fs::create_dir_all(&path_b).unwrap();
    let movie_src = path_a.join("Inception.2010.1080p.BluRay.x264-GROUP.mkv");
    std::fs::write(&movie_src, vec![42u8; 4096]).unwrap();

    let (st, cmd_a1) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/command",
        Some(&unpackerr_key),
        Some(json!({
            "name": "DownloadedMoviesScan",
            "path": path_a.to_string_lossy(),
            "downloadClientId": "ABCDEF0123456789ABCDEF0123456789ABCDEF01",
            "importMode": "Copy"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "path_a command failed: {cmd_a1}");
    let job_a1_id = cmd_a1["id"].as_i64().unwrap();

    let (st, cmd_a_dup) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/command",
        Some(&unpackerr_key),
        Some(json!({
            "name": "DownloadedMoviesScan",
            "path": path_a.to_string_lossy(),
            "downloadClientId": "ABCDEF0123456789ABCDEF0123456789ABCDEF01",
            "importMode": "Copy"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(
        cmd_a_dup["id"].as_i64().unwrap(),
        job_a1_id,
        "identical path scan must deduplicate"
    );

    let (st, cmd_b) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/command",
        Some(&unpackerr_key),
        Some(json!({
            "name": "DownloadedMoviesScan",
            "path": path_b.to_string_lossy(),
            "importMode": "Auto"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let job_b_id = cmd_b["id"].as_i64().unwrap();
    assert_ne!(
        job_a1_id, job_b_id,
        "distinct scan paths must enqueue distinct CDH jobs"
    );

    // 6. Execute the queued path-scoped movie scan job and verify file imported cleanly.
    let job_a_done = run_job_to_completion(&runtime, JobId::new(job_a1_id)).await;
    assert_eq!(
        job_a_done.state,
        JobState::Succeeded,
        "movie path scan job failed: {:?}",
        job_a_done.error_message
    );
    let movie_detail = runtime.targets.get_target(movie_target_id).await.unwrap();
    assert_eq!(
        movie_detail.files.len(),
        1,
        "expected extracted movie to be imported into library"
    );
    // `importMode: Copy` preserves the source file.
    assert!(movie_src.exists());

    // 7. Execute a path-scoped episode scan (`DownloadedEpisodesScan`, `importMode: Move`).
    let ep_dir = unpack_root.join("Andor.S01E01.1080p.WEB-DL_unpackerred");
    std::fs::create_dir_all(&ep_dir).unwrap();
    let ep_src = ep_dir.join("Andor.S01E01.1080p.WEB-DL.DDP5.1-NTb.mkv");
    std::fs::write(&ep_src, vec![7u8; 4096]).unwrap();

    let (st, ep_cmd) = arr_req(
        &app,
        Method::POST,
        "/sonarr/api/v3/command",
        Some(&unpackerr_key),
        Some(json!({
            "name": "DownloadedEpisodesScan",
            "path": ep_dir.to_string_lossy(),
            "importMode": "Move"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "episode command failed: {ep_cmd}");
    let ep_job_id = JobId::new(ep_cmd["id"].as_i64().unwrap());
    let ep_job_done = run_job_to_completion(&runtime, ep_job_id).await;
    assert_eq!(
        ep_job_done.state,
        JobState::Succeeded,
        "episode path scan job failed: {:?}",
        ep_job_done.error_message
    );
    let tv_detail = runtime.targets.get_target(series_target_id).await.unwrap();
    assert_eq!(tv_detail.files.len(), 1);
    assert_eq!(tv_detail.files[0].episode_ids, vec![ep1_id]);
    assert!(!ep_src.exists(), "importMode Move must remove source file");

    // 8. Tracked download matched via `downloadClientId` (hash) under `importMode: Auto`:
    //    imports extracted file, preserves source for active seeding torrent, and clears queue claim.
    let blackhole_dir = dir.path().join("unpack_bh");
    std::fs::create_dir_all(&blackhole_dir).unwrap();
    let _bh = runtime
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            name: "Unpackerr BH".to_string(),
            client_type: DownloadClientType::TorrentBlackhole,
            base_url: blackhole_dir.to_string_lossy().to_string(),
            username: None,
            secret: None,
            category_movies: Some("movies".to_string()),
            category_tv: Some("tv".to_string()),
            category_anime: Some("anime".to_string()),
            priority: 1,
            enabled: true,
            remove_completed: false,
            remove_failed: false,
            add_paused: false,
            ignore_tls_errors: false,
            options: Default::default(),
            seed_relocate_path: None,
            tag_ids: vec![],
        })
        .await
        .unwrap();
    let (st, tracked_movie_json) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/movie",
        Some(&admin_key),
        Some(json!({
            "title": "Tenet",
            "year": 2020,
            "tmdbId": 577922,
            "qualityProfileId": default_profile_id.as_i64(),
            "rootFolderPath": movies_root.to_string_lossy(),
            "monitored": true,
            "addOptions": { "searchForMovie": false }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let tenet_target_id = VersionTargetId::new(tracked_movie_json["id"].as_i64().unwrap());
    let tenet_hash = "2222222222222222222222222222222222222222";
    let grabbed = runtime
        .acquisition
        .grab_release(marquee_core::GrabReleaseRequest {
            version_target_id: tenet_target_id,
            episode_ids: vec![],
            release_title: "Tenet.2020.1080p.BluRay.x264-GROUP".to_string(),
            download_url: format!("magnet:?xt=urn:btih:{tenet_hash}&dn=Tenet.2020"),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: Some("UnpackerrTest".to_string()),
            download_client_id: None,
            quality: Some("Bluray-1080p".to_string()),
            custom_format_score: Some(0),
            size_bytes: Some(4096),
            published_at: None,
            info_hash: Some(tenet_hash.to_string()),
            is_season_pack: false,
            bypass_delay: true,
            fallback_triggered: false,
        })
        .await
        .unwrap();
    let tracked_ext_id = grabbed
        .external_id
        .clone()
        .expect("blackhole grab must set external_id");

    let tenet_dir = unpack_root.join("Tenet.2020.1080p.BluRay_unpackerred");
    std::fs::create_dir_all(&tenet_dir).unwrap();
    let tenet_src = tenet_dir.join("obfuscated_main_file.mkv");
    std::fs::write(&tenet_src, vec![9u8; 4096]).unwrap();

    let (st, tenet_cmd) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/command",
        Some(&unpackerr_key),
        Some(json!({
            "name": "DownloadedMoviesScan",
            "path": tenet_dir.to_string_lossy(),
            "downloadClientId": tracked_ext_id.to_ascii_uppercase(),
            "importMode": "Auto"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let tenet_job_done =
        run_job_to_completion(&runtime, JobId::new(tenet_cmd["id"].as_i64().unwrap())).await;
    assert_eq!(
        tenet_job_done.state,
        JobState::Succeeded,
        "tracked download path scan failed: {:?}",
        tenet_job_done.error_message
    );
    let tenet_detail = runtime.targets.get_target(tenet_target_id).await.unwrap();
    assert_eq!(
        tenet_detail.files.len(),
        1,
        "tracked download matched by downloadClientId must import even with obfuscated filename"
    );
    assert!(
        tenet_src.exists(),
        "importMode Auto must preserve source for active torrent tracked downloads"
    );
    let remaining_tracked = runtime
        .acquisition
        .list_queue()
        .await
        .unwrap()
        .into_iter()
        .filter(|q| q.tracked_download.as_ref().is_some_and(|t| t.id == grabbed.id))
        .count();
    assert_eq!(
        remaining_tracked, 0,
        "imported tracked download must leave active queue"
    );

    // 9. Unscoped DownloadedMoviesScan (no `path`) still uses standard DEDUP_CDH behavior
    //    and works with a `queue.manage`-only key (without `library.manage` / `library.delete`).
    let (st, unscoped_cmd) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/command",
        Some(&queue_only_key),
        Some(json!({ "name": "DownloadedMoviesScan" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let unscoped_job = runtime
        .jobs
        .get(JobId::new(unscoped_cmd["id"].as_i64().unwrap()))
        .await
        .unwrap();
    assert_eq!(
        unscoped_job.dedup_key.as_deref(),
        Some(marquee_core::jobs::DEDUP_CDH)
    );
    assert!(unscoped_job.payload.get("scan_path").is_none());
}

#[tokio::test]
async fn arr_v3_phase0_delay_exclusions_notifications_and_monitor_new_items_roundtrip() {
    let (dir, runtime, app, _admin, admin_key) =
        boot_admin_env("arr_v3_phase0.sqlite", ProxyConfig::default()).await;
    let tag = runtime.tags.create("arr-p0").await.unwrap();

    // 1. Delay profile enableUsenet/enableTorrent roundtrip with Radarr media_type scope.
    let (st, dp_created) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/delayprofile",
        Some(&admin_key),
        Some(json!({
            "name": "Radarr Usenet Only",
            "enableUsenet": true,
            "enableTorrent": false,
            "preferredProtocol": "usenet",
            "usenetDelay": 10,
            "torrentDelay": 0,
            "order": 5,
            "tags": [tag.id.as_i64()]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "delay profile create failed: {dp_created}");
    assert_eq!(dp_created["enableUsenet"], true);
    assert_eq!(dp_created["enableTorrent"], false);

    // 2. Sonarr TVDB-only exclusion persists real tvdb_id without fabricating tmdb_id.
    let (st, ex_created) = arr_req(
        &app,
        Method::POST,
        "/sonarr/api/v3/importlistexclusion",
        Some(&admin_key),
        Some(json!({
            "tvdbId": 991122,
            "title": "Only On TVDB"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "exclusion create failed: {ex_created}");
    assert_eq!(ex_created["tvdbId"], 991122);
    assert_eq!(ex_created["tmdbId"], 0);

    // 3. Notification channel tags roundtrip.
    let (st, notif_created) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/notification",
        Some(&admin_key),
        Some(json!({
            "name": "Tagged Arr Hook",
            "implementation": "Webhook",
            "fields": [{ "name": "url", "value": "https://hooks.example.test/arr" }],
            "tags": [tag.id.as_i64()]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "notification create failed: {notif_created}");
    assert_eq!(notif_created["tags"], json!([tag.id.as_i64()]));

    // 4. Sonarr monitorNewItems roundtrip on /series.
    let tv_root = dir.path().join("tv_p0");
    std::fs::create_dir_all(&tv_root).unwrap();
    let tv_lib = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "TV Phase0".to_string(),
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
            is_default: true,
            root_folders: vec![tv_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let _ = tv_lib;
    let (st, series_created) = arr_req(
        &app,
        Method::POST,
        "/sonarr/api/v3/series",
        Some(&admin_key),
        Some(json!({
            "title": "Monitor New Test",
            "year": 2025,
            "tvdbId": 445566,
            "rootFolderPath": tv_root.to_string_lossy(),
            "path": tv_root.join("Monitor New Test").to_string_lossy(),
            "monitored": true,
            "monitorNewItems": "none",
            "seasonFolder": true,
            "seasons": []
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "series create failed: {series_created}");
    assert_eq!(series_created["monitorNewItems"], "none");
}
