use std::sync::Arc;

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;

use marquee_core::{
    AppRuntime, CreateLibraryInput, CreateRoutingRuleInput, ImportFileRequest, ImportMode,
    UpsertEpisodeInput, UpsertSeasonInput,
};
use marquee_domain::routing::RoutingConditions;
use marquee_domain::{
    ImportConflictPolicy, JobId, MediaType, MinimumAvailability, MonitorPreset, RoutingMode,
    ScanProfileMode, VersionTargetId,
};
use marquee_server::ProxyConfig;

use crate::common::{boot_admin_env, send_json};

async fn boot_arr_env() -> (TempDir, Arc<AppRuntime>, axum::Router, String) {
    let (dir, runtime, app, _admin, api_key) =
        boot_admin_env("arr_v3_ecosystem.sqlite", ProxyConfig::default()).await;
    (dir, runtime, app, api_key)
}

async fn arr_req(
    app: &axum::Router,
    method: Method,
    uri: &str,
    api_key: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    send_json(app, method, uri, api_key, body).await
}

#[tokio::test]
async fn recyclarr_profilarr_quality_and_config_parity() {
    let (_dir, _rt, app, api_key) = boot_arr_env().await;

    // 1. System status across Radarr & Sonarr mounts (both header and ?apikey= query auth)
    let (st, radarr_status) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/system/status",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(radarr_status["appName"], "Radarr");

    let (st, sonarr_status) = arr_req(
        &app,
        Method::GET,
        &format!("/sonarr/api/v3/system/status?apikey={api_key}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(sonarr_status["appName"], "Sonarr");

    // 2. Custom Format schema + CRUD
    let (st, schema) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/customformat/schema",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!schema.as_array().unwrap().is_empty());

    let (st, cf) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/customformat",
        Some(&api_key),
        Some(json!({
            "name": "DV HDR10",
            "includeCustomFormatWhenRenaming": true,
            "specifications": [
                {
                    "name": "Dolby Vision",
                    "implementation": "ReleaseTitleSpecification",
                    "negate": false,
                    "required": true,
                    "fields": [{ "name": "value", "value": "(?i)\\bDV\\b" }]
                }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let cf_id = cf["id"].as_i64().unwrap();

    // 3. Quality Profile CRUD referencing the custom format
    let (st, qp) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/qualityprofile",
        Some(&api_key),
        Some(json!({
            "name": "TRaSH 4K Remux",
            "upgradeAllowed": true,
            "cutoff": 1,
            "minFormatScore": 0,
            "cutoffFormatScore": 1000,
            "items": [
                { "quality": { "id": 3, "name": "WEBDL-2160p" }, "allowed": true, "items": [] },
                { "quality": { "id": 1, "name": "Remux-2160p" }, "allowed": true, "items": [] }
            ],
            "formatItems": [
                { "format": cf_id, "name": "DV HDR10", "score": 500 }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let qp_id = qp["id"].as_i64().unwrap();

    let (st, qp_get) = arr_req(
        &app,
        Method::GET,
        &format!("/radarr/api/v3/qualityprofile/{qp_id}"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(qp_get["name"], "TRaSH 4K Remux");
    let scored_cf = qp_get["formatItems"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["format"].as_i64() == Some(cf_id))
        .unwrap();
    assert_eq!(scored_cf["score"], 500);

    // 4. Quality definitions + Tags + Delay/Release profiles + Naming/MediaManagement + Parse
    let (st, defs) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/qualitydefinition",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!defs.as_array().unwrap().is_empty());

    let (st, tag) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/tag",
        Some(&api_key),
        Some(json!({ "label": "uhd" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let tag_id = tag["id"].as_i64().unwrap();

    let (st, dp) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/delayprofile",
        Some(&api_key),
        Some(json!({
            "preferredProtocol": "usenet",
            "usenetDelay": 0,
            "torrentDelay": 120,
            "bypassIfHighestQuality": true,
            "tags": [tag_id]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(dp["torrentDelay"], 120);

    let (st, rp) = arr_req(
        &app,
        Method::POST,
        "/sonarr/api/v3/releaseprofile",
        Some(&api_key),
        Some(json!({
            "name": "No CAM",
            "enabled": true,
            "required": [],
            "ignored": ["CAM", "TS"],
            "tags": [tag_id]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(rp["name"], "No CAM");

    let (st, naming) = arr_req(
        &app,
        Method::PUT,
        "/radarr/api/v3/config/naming",
        Some(&api_key),
        Some(json!({ "renameMovies": true })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(naming["renameMovies"], true);

    let (st, parsed) = arr_req(
        &app,
        Method::GET,
        "/sonarr/api/v3/parse?title=Severance.S01E05.1080p.WEB-DL.DDP5.1.H.264-NTb",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(parsed["parsedEpisodeInfo"]["seasonNumber"], 1);
    assert_eq!(parsed["parsedEpisodeInfo"]["episodeNumbers"], json!([5]));
}

#[tokio::test]
async fn seerr_bazarr_maintainerr_library_scoped_multi_version_and_commands() {
    let (dir, runtime, app, api_key) = boot_arr_env().await;

    let root_1080 = dir.path().join("movies_1080p");
    let root_4k = dir.path().join("movies_4k");
    let root_tv = dir.path().join("tv");
    std::fs::create_dir_all(&root_1080).unwrap();
    std::fs::create_dir_all(&root_4k).unwrap();
    std::fs::create_dir_all(&root_tv).unwrap();

    let lib_1080 = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "Movies 1080p".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            root_folders: vec![root_1080.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let lib_4k = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "Movies 4K".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::None,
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
        .unwrap();

    let lib_tv = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "TV Shows".to_string(),
            media_type: MediaType::Series,
            default_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            root_folders: vec![root_tv.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let base_1080 = format!("/arr/library/{}/api/v3", lib_1080.id.as_i64());
    let base_4k = format!("/arr/library/{}/api/v3", lib_4k.id.as_i64());
    let base_tv = format!("/arr/library/{}/api/v3", lib_tv.id.as_i64());

    // 1. Dynamic library-scoped appName and root folders
    let (st, st_4k) = arr_req(
        &app,
        Method::GET,
        &format!("{base_4k}/system/status"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(st_4k["appName"], "Radarr");

    let (st, st_tv) = arr_req(
        &app,
        Method::GET,
        &format!("{base_tv}/system/status"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(st_tv["appName"], "Sonarr");

    let (st, rfs_4k) = arr_req(
        &app,
        Method::GET,
        &format!("{base_4k}/rootfolder"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(rfs_4k.as_array().unwrap().len(), 1);
    assert_eq!(rfs_4k[0]["path"], root_4k.to_string_lossy().as_ref());

    // 2. Add the SAME movie (Dune, tmdbId 438631) to both 1080p and 4K library-scoped endpoints
    let (st, m_1080) = arr_req(
        &app,
        Method::POST,
        &format!("{base_1080}/movie"),
        Some(&api_key),
        Some(json!({
            "title": "Dune",
            "year": 2021,
            "tmdbId": 438631,
            "monitored": true,
            "rootFolderPath": root_1080.to_string_lossy()
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let id_1080 = m_1080["id"].as_i64().unwrap();

    let (st, m_4k) = arr_req(
        &app,
        Method::POST,
        &format!("{base_4k}/movie"),
        Some(&api_key),
        Some(json!({
            "title": "Dune",
            "year": 2021,
            "tmdbId": 438631,
            "monitored": true,
            "rootFolderPath": root_4k.to_string_lossy()
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let id_4k = m_4k["id"].as_i64().unwrap();
    assert_ne!(id_1080, id_4k);

    // 3. Strict library isolation: 1080p scope sees ONLY id_1080 and gets 404 for id_4k
    let (st, list_1080) = arr_req(
        &app,
        Method::GET,
        &format!("{base_1080}/movie"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(list_1080.as_array().unwrap().len(), 1);
    assert_eq!(list_1080[0]["id"], id_1080);

    let (st, _) = arr_req(
        &app,
        Method::GET,
        &format!("{base_1080}/movie/{id_4k}"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // 4. Import a file into 1080p target & verify /moviefile for Bazarr
    let src = dir.path().join("Dune.2021.1080p.BluRay.x264.mkv");
    std::fs::write(&src, vec![0u8; 2048]).unwrap();
    let imp = runtime
        .importer
        .import_file(ImportFileRequest {
            source_path: src,
            version_target_id: VersionTargetId::new(id_1080),
            episode_ids: vec![],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: Some("Dune.2021.1080p.BluRay.x264".to_string()),
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .expect("import movie");

    let (st, mfiles) = arr_req(
        &app,
        Method::GET,
        &format!("{base_1080}/moviefile?movieId={id_1080}"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(mfiles.as_array().unwrap().len(), 1);
    assert_eq!(mfiles[0]["id"], imp.media_file.id.as_i64());

    // 5. Maintainerr delete on 4K scope leaves 1080p intact
    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        &format!("{base_4k}/movie/{id_4k}"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, still_there) = arr_req(
        &app,
        Method::GET,
        &format!("{base_1080}/movie/{id_1080}"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(still_there["hasFile"], true);

    // 6. Sonarr series + episodes + episode monitor + languages
    let (st, series) = arr_req(
        &app,
        Method::POST,
        "/sonarr/api/v3/series",
        Some(&api_key),
        Some(json!({
            "title": "Severance",
            "year": 2022,
            "tvdbId": 371980,
            "monitored": true,
            "rootFolderPath": root_tv.to_string_lossy()
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let series_id = series["id"].as_i64().unwrap();
    let series_target = runtime
        .targets
        .get_target(VersionTargetId::new(series_id))
        .await
        .unwrap();
    runtime
        .catalog
        .sync_seasons_and_episodes(
            series_target.summary.media_item_id,
            vec![UpsertSeasonInput {
                season_number: 1,
                name: Some("Season 1".to_string()),
                overview: None,
                poster_url: None,
                air_date: Some("2022-02-18".to_string()),
                episodes: vec![UpsertEpisodeInput {
                    episode_number: 1,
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
            Some(&runtime.quality),
        )
        .await
        .unwrap();

    let (st, eps) = arr_req(
        &app,
        Method::GET,
        &format!("/sonarr/api/v3/episode?seriesId={series_id}"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(eps.as_array().unwrap().len(), 1);
    let ep_id = eps[0]["id"].as_i64().unwrap();

    let (st, _) = arr_req(
        &app,
        Method::PUT,
        "/sonarr/api/v3/episode/monitor",
        Some(&api_key),
        Some(json!({
            "seriesId": series_id,
            "episodeIds": [ep_id],
            "monitored": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, eps_after) = arr_req(
        &app,
        Method::GET,
        &format!("/sonarr/api/v3/episode?seriesId={series_id}"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(eps_after[0]["monitored"], false);

    // 7. Persistent /command backed by JobEngine + queue/wanted/history/calendar/health
    let (st, cmd) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/command",
        Some(&api_key),
        Some(json!({ "name": "RssSync" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let cmd_id = cmd["id"].as_i64().unwrap();
    assert_eq!(cmd["status"], "queued");

    let (st, cmd_get) = arr_req(
        &app,
        Method::GET,
        &format!("/radarr/api/v3/command/{cmd_id}"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(cmd_get["name"], "RssSync");

    for endpoint in [
        "/radarr/api/v3/queue",
        "/radarr/api/v3/queue/details",
        "/radarr/api/v3/queue/status",
        "/radarr/api/v3/calendar",
        "/radarr/api/v3/history",
        "/radarr/api/v3/wanted/missing",
        "/radarr/api/v3/wanted/cutoff",
        "/radarr/api/v3/health",
        "/radarr/api/v3/diskspace",
        "/sonarr/api/v3/language",
        "/sonarr/api/v3/languageprofile",
    ] {
        let (st, _) = arr_req(&app, Method::GET, endpoint, Some(&api_key), None).await;
        assert_eq!(st, StatusCode::OK, "Expected 200 OK for GET {endpoint}");
    }
}

#[tokio::test]
async fn arr_v3_routing_precedence_scoped_vs_unified() {
    let (dir, runtime, app, api_key) = boot_arr_env().await;

    let std_dir = dir.path().join("movies-std");
    let uhd_dir = dir.path().join("movies-uhd");
    std::fs::create_dir_all(&std_dir).unwrap();
    std::fs::create_dir_all(&uhd_dir).unwrap();

    let std_lib = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "Standard Movies".to_string(),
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
            root_folders: vec![std_dir.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let uhd_lib = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "4K Movies".to_string(),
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
            root_folders: vec![uhd_dir.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let uhd_rf = uhd_lib.root_folders[0].id;

    let tag_soft = runtime.tags.create("uhd-soft").await.unwrap();
    let tag_force = runtime.tags.create("uhd-force").await.unwrap();

    let rule_soft = runtime
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "Soft 4K Rule".to_string(),
            priority: Some(10),
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: uhd_lib.id,
            target_root_folder_id: uhd_rf,
            default_label: Some("4K".to_string()),
            conditions: RoutingConditions {
                tag_ids: vec![tag_soft.id],
                ..Default::default()
            },
            relocate_on_import: false,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();

    let rule_force = runtime
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "Forced Unified 4K Rule".to_string(),
            priority: Some(20),
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: uhd_lib.id,
            target_root_folder_id: uhd_rf,
            default_label: Some("4K".to_string()),
            conditions: RoutingConditions {
                tag_ids: vec![tag_force.id],
                ..Default::default()
            },
            relocate_on_import: false,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: true,
        })
        .await
        .unwrap();

    // 1. Library-scoped endpoint ALWAYS pins to the scoped library and ignores routing rules.
    let scoped_url = format!("/arr/library/{}/api/v3/movie", std_lib.id.as_i64());
    let (st, scoped_body) = arr_req(
        &app,
        Method::POST,
        &scoped_url,
        Some(&api_key),
        Some(json!({
            "title": "Scoped Pin Movie",
            "year": 2024,
            "tmdbId": 910001,
            "monitored": true,
            "tags": [tag_force.id.as_i64()]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let scoped_target = runtime
        .targets
        .get_target(VersionTargetId::new(scoped_body["id"].as_i64().unwrap()))
        .await
        .unwrap();
    assert_eq!(scoped_target.summary.library_id, std_lib.id);
    assert_eq!(scoped_target.summary.routing_mode, RoutingMode::Pinned);
    assert_eq!(scoped_target.summary.routed_by_rule_id, None);

    // 2. Unified endpoint with explicit rootFolderPath & apply_to_unified_arr = false respects rootFolderPath.
    let (st, explicit_body) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/movie",
        Some(&api_key),
        Some(json!({
            "title": "Unified Explicit Root",
            "year": 2024,
            "tmdbId": 910002,
            "monitored": true,
            "rootFolderPath": std_dir.to_string_lossy(),
            "tags": [tag_soft.id.as_i64()]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let explicit_target = runtime
        .targets
        .get_target(VersionTargetId::new(explicit_body["id"].as_i64().unwrap()))
        .await
        .unwrap();
    assert_eq!(explicit_target.summary.library_id, std_lib.id);
    assert_eq!(explicit_target.summary.routing_mode, RoutingMode::Auto);
    assert_eq!(explicit_target.summary.routed_by_rule_id, None);

    // 3. Unified endpoint with omitted rootFolderPath routes via matching rule even when apply_to_unified_arr = false.
    let (st, omitted_body) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/movie",
        Some(&api_key),
        Some(json!({
            "title": "Unified Omitted Root",
            "year": 2024,
            "tmdbId": 910003,
            "monitored": true,
            "tags": [tag_soft.id.as_i64()]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let omitted_target = runtime
        .targets
        .get_target(VersionTargetId::new(omitted_body["id"].as_i64().unwrap()))
        .await
        .unwrap();
    assert_eq!(omitted_target.summary.library_id, uhd_lib.id);
    assert_eq!(omitted_target.summary.routed_by_rule_id, Some(rule_soft.id));
    assert_eq!(omitted_target.summary.label, "4K");

    // 4. Unified endpoint with explicit rootFolderPath & apply_to_unified_arr = true overrides to the matched rule.
    let (st, forced_body) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/movie",
        Some(&api_key),
        Some(json!({
            "title": "Unified Forced Override",
            "year": 2024,
            "tmdbId": 910004,
            "monitored": true,
            "rootFolderPath": std_dir.to_string_lossy(),
            "tags": [tag_force.id.as_i64()]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let forced_target = runtime
        .targets
        .get_target(VersionTargetId::new(forced_body["id"].as_i64().unwrap()))
        .await
        .unwrap();
    assert_eq!(forced_target.summary.library_id, uhd_lib.id);
    assert_eq!(forced_target.summary.routed_by_rule_id, Some(rule_force.id));
    assert_eq!(forced_target.summary.label, "4K");
}

#[tokio::test]
async fn arr_v3_scope_isolation_and_custom_format_parity() {
    let (dir, runtime, app, api_key) = boot_arr_env().await;

    let movies_root = dir.path().join("movies");
    let tv_root = dir.path().join("tv");
    std::fs::create_dir_all(&movies_root).unwrap();
    std::fs::create_dir_all(&tv_root).unwrap();

    let movie_lib = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "Movies".to_string(),
            media_type: MediaType::Movie,
            root_folders: vec![movies_root.to_string_lossy().to_string()],
            default_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let tv_lib = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "TV".to_string(),
            media_type: MediaType::Series,
            root_folders: vec![tv_root.to_string_lossy().to_string()],
            default_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    // Add a movie via Radarr v3 and a series via Sonarr v3.
    let (st, movie_json) = send_json(
        &app,
        Method::POST,
        "/radarr/api/v3/movie",
        Some(&api_key),
        Some(json!({
            "title": "Arrival",
            "year": 2016,
            "tmdbId": 329865,
            "rootFolderPath": movies_root.to_string_lossy(),
            "monitored": true,
            "addOptions": { "searchForMovie": true }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let movie_id = movie_json["id"].as_i64().unwrap();

    let (st, series_json) = send_json(
        &app,
        Method::POST,
        "/sonarr/api/v3/series",
        Some(&api_key),
        Some(json!({
            "title": "Severance",
            "year": 2022,
            "tvdbId": 371980,
            "rootFolderPath": tv_root.to_string_lossy(),
            "monitored": true,
            "addOptions": { "monitor": "firstSeason", "searchForMissingEpisodes": true }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let series_id = series_json["id"].as_i64().unwrap();

    // Import an episode file into the series so we can test cross-media-type /moviefile isolation.
    let series_target = runtime
        .targets
        .get_target(VersionTargetId::new(series_id))
        .await
        .unwrap();
    runtime
        .catalog
        .sync_seasons_and_episodes(
            series_target.summary.media_item_id,
            vec![UpsertSeasonInput {
                season_number: 1,
                name: Some("Season 1".to_string()),
                overview: None,
                poster_url: None,
                air_date: Some("2022-02-18".to_string()),
                episodes: vec![UpsertEpisodeInput {
                    episode_number: 1,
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
            Some(&runtime.quality),
        )
        .await
        .unwrap();
    let refreshed_series = runtime
        .targets
        .get_target(VersionTargetId::new(series_id))
        .await
        .unwrap();
    let ep_id = refreshed_series.episodes[0].episode_id;

    let src_ep = dir.path().join("Severance.S01E01.1080p.WEB-DL.mkv");
    std::fs::write(&src_ep, b"fake video data").unwrap();
    let imp = runtime
        .importer
        .import_file(ImportFileRequest {
            source_path: src_ep,
            version_target_id: VersionTargetId::new(series_id),
            episode_ids: vec![ep_id],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: Some("Severance.S01E01.1080p.WEB-DL".to_string()),
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();
    let ep_file_id = imp.media_file.id.as_i64();

    // 1. REV4-015: Cross-media-type isolation on /series/{movie_id} and /moviefile/{ep_file_id}.
    let (st, _) = send_json(
        &app,
        Method::GET,
        &format!("/sonarr/api/v3/series/{movie_id}"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, _) = send_json(
        &app,
        Method::DELETE,
        &format!("/radarr/api/v3/moviefile/{ep_file_id}"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, movie_files) = send_json(
        &app,
        Method::GET,
        "/radarr/api/v3/moviefile",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(movie_files.as_array().unwrap().len(), 0);

    // 2. REV4-013: /radarr/api/v3/history must NOT return TV import history.
    let (st, radarr_hist) = send_json(
        &app,
        Method::GET,
        "/radarr/api/v3/history",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(radarr_hist["totalRecords"].as_u64().unwrap(), 0);

    let (st, sonarr_hist) = send_json(
        &app,
        Method::GET,
        "/sonarr/api/v3/history",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(sonarr_hist["totalRecords"].as_u64().unwrap() >= 1);

    // 3. REV4-014: Library-scoped /command/{id} isolation.
    let (st, cmd) = send_json(
        &app,
        Method::POST,
        &format!("/arr/library/{}/api/v3/command", movie_lib.id.as_i64()),
        Some(&api_key),
        Some(json!({ "name": "RescanMovie" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let cmd_id = cmd["id"].as_i64().unwrap();

    let (st, _) = send_json(
        &app,
        Method::GET,
        &format!("/arr/library/{}/api/v3/command/{cmd_id}", tv_lib.id.as_i64()),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // 4. REV4-034: PUT /sonarr/api/v3/episode/monitor returns EpisodeResource[].
    let (st, mon_res) = send_json(
        &app,
        Method::PUT,
        "/sonarr/api/v3/episode/monitor",
        Some(&api_key),
        Some(json!({ "episodeIds": [ep_id.as_i64()], "monitored": false })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let mon_arr = mon_res.as_array().expect("must return JSON array");
    assert_eq!(mon_arr.len(), 1);
    assert_eq!(mon_arr[0]["monitored"].as_bool(), Some(false));

    // 5. REV4-018: Custom Format SizeSpecification & QualityModifierSpecification round-trip.
    let (st, cf) = send_json(
        &app,
        Method::POST,
        "/radarr/api/v3/customformat",
        Some(&api_key),
        Some(json!({
            "name": "Remux Size Guard",
            "includeCustomFormatWhenRenaming": false,
            "specifications": [
                {
                    "name": "Remux Modifier",
                    "implementation": "QualityModifierSpecification",
                    "negate": false,
                    "required": true,
                    "fields": [{ "name": "value", "value": 5 }]
                },
                {
                    "name": "Size Range",
                    "implementation": "SizeSpecification",
                    "negate": false,
                    "required": true,
                    "fields": [
                        { "name": "min", "value": 10.5 },
                        { "name": "max", "value": 80.0 }
                    ]
                }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let specs = cf["specifications"].as_array().unwrap();
    assert_eq!(specs[0]["implementation"], "QualityModifierSpecification");
    assert_eq!(specs[0]["fields"][0]["value"], 5);
    assert_eq!(specs[1]["implementation"], "SizeSpecification");
    assert_eq!(specs[1]["fields"][0]["name"], "min");
    assert_eq!(specs[1]["fields"][0]["value"], 10.5);
    assert_eq!(specs[1]["fields"][1]["name"], "max");
    assert_eq!(specs[1]["fields"][1]["value"], 80.0);
}

#[tokio::test]
async fn arr_v3_part_5_hardening_and_parity() {
    let (dir, runtime, app, admin, api_key) =
        boot_admin_env("arr_v3_part5.sqlite", ProxyConfig::default()).await;

    let movies_root = dir.path().join("movies");
    let tv_root = dir.path().join("tv");
    std::fs::create_dir_all(&movies_root).unwrap();
    std::fs::create_dir_all(&tv_root).unwrap();

    let movie_lib = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "Movies".to_string(),
            media_type: MediaType::Movie,
            root_folders: vec![movies_root.to_string_lossy().to_string()],
            default_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let tv_lib = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "TV".to_string(),
            media_type: MediaType::Series,
            root_folders: vec![tv_root.to_string_lossy().to_string()],
            default_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    // 1. Reject non-positive library_id in library-scoped mount.
    let (st, _) = arr_req(
        &app,
        Method::GET,
        "/arr/library/0/api/v3/system/status",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 2. Backup command requires system.settings (not just library.manage), and command payload
    //    strips internal JobEngine control fields & blocks cross-scope libraryId.
    let (_key_meta, limited_key) = runtime
        .auth
        .create_api_key(
            admin.user_id,
            "Library Manager Only",
            Some(vec!["library.view".to_string(), "library.manage".to_string()]),
        )
        .await
        .unwrap();

    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/command",
        Some(&limited_key),
        Some(json!({ "name": "Backup" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/command",
        Some(&limited_key),
        Some(json!({ "name": "RssSync" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/command",
        Some(&limited_key),
        Some(json!({ "name": "RescanMovie" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/command",
        Some(&api_key),
        Some(json!({ "name": "RescanMovie", "libraryId": tv_lib.id.as_i64() })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (st, scoped_cmd) = arr_req(
        &app,
        Method::POST,
        &format!("/arr/library/{}/api/v3/command", movie_lib.id.as_i64()),
        Some(&api_key),
        Some(json!({
            "name": "RescanMovie",
            "version_target_id": 9999,
            "media_item_id": 8888
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let stored_job = runtime
        .jobs
        .get(JobId::new(scoped_cmd["id"].as_i64().unwrap()))
        .await
        .unwrap();
    assert!(stored_job.payload.get("version_target_id").is_none());
    assert!(stored_job.payload.get("media_item_id").is_none());
    assert_eq!(
        stored_job.payload["library_id"].as_i64(),
        Some(movie_lib.id.as_i64())
    );

    // 3. Read-Only Safe Mode MUST block DELETE /movie/{id}?deleteFiles=true and keep file on disk.
    let (st, movie_json) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/movie",
        Some(&api_key),
        Some(json!({
            "title": "Dune",
            "year": 2021,
            "tmdbId": 438631,
            "rootFolderPath": movies_root.to_string_lossy(),
            "monitored": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let movie_id = movie_json["id"].as_i64().unwrap();

    // Verify fast-path ?tmdbId= lookup works.
    let (st, by_tmdb) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/movie?tmdbId=438631",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(by_tmdb.as_array().unwrap().len(), 1);
    assert_eq!(by_tmdb[0]["id"], movie_id);

    let src_movie = dir.path().join("Dune.2021.1080p.BluRay.x264.mkv");
    std::fs::write(&src_movie, vec![7u8; 1024]).unwrap();
    let imp_movie = runtime
        .importer
        .import_file(ImportFileRequest {
            source_path: src_movie,
            version_target_id: VersionTargetId::new(movie_id),
            episode_ids: vec![],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: Some("Dune.2021.1080p.BluRay.x264".to_string()),
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();
    assert!(imp_movie.destination_path.exists());

    let mut mm_cfg = runtime.importer.get_media_management_config().await.unwrap();
    mm_cfg.read_only_mode = true;
    runtime
        .importer
        .update_media_management_config(mm_cfg.clone())
        .await
        .unwrap();

    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        &format!("/radarr/api/v3/movie/{movie_id}?deleteFiles=true"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert!(imp_movie.destination_path.exists());

    mm_cfg.read_only_mode = false;
    runtime
        .importer
        .update_media_management_config(mm_cfg)
        .await
        .unwrap();
    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        &format!("/radarr/api/v3/movie/{movie_id}?deleteFiles=true"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!imp_movie.destination_path.exists());

    // 4. Series season monitoring via PUT /series/{id}, per-season sizeOnDisk, and real
    //    seasonNumber on GET /episodefile without seriesId.
    let (st, series_json) = arr_req(
        &app,
        Method::POST,
        "/sonarr/api/v3/series",
        Some(&api_key),
        Some(json!({
            "title": "Severance",
            "year": 2022,
            "tvdbId": 371980,
            "rootFolderPath": tv_root.to_string_lossy(),
            "monitored": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let series_id = series_json["id"].as_i64().unwrap();
    let series_target = runtime
        .targets
        .get_target(VersionTargetId::new(series_id))
        .await
        .unwrap();
    runtime
        .catalog
        .sync_seasons_and_episodes(
            series_target.summary.media_item_id,
            vec![
                UpsertSeasonInput {
                    season_number: 1,
                    name: Some("Season 1".to_string()),
                    overview: None,
                    poster_url: None,
                    air_date: Some("2022-02-18".to_string()),
                    episodes: vec![UpsertEpisodeInput {
                        episode_number: 1,
                        absolute_number: Some(1),
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("S1E1".to_string()),
                        overview: None,
                        air_date: Some("2022-02-18".to_string()),
                        air_timestamp: None,
                        runtime_mins: Some(55),
                    }],
                },
                UpsertSeasonInput {
                    season_number: 2,
                    name: Some("Season 2".to_string()),
                    overview: None,
                    poster_url: None,
                    air_date: Some("2025-01-17".to_string()),
                    episodes: vec![UpsertEpisodeInput {
                        episode_number: 1,
                        absolute_number: Some(10),
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("S2E1".to_string()),
                        overview: None,
                        air_date: Some("2025-01-17".to_string()),
                        air_timestamp: None,
                        runtime_mins: Some(55),
                    }],
                },
            ],
            Some(&runtime.quality),
        )
        .await
        .unwrap();

    let refreshed = runtime
        .targets
        .get_target(VersionTargetId::new(series_id))
        .await
        .unwrap();
    let s2_ep = refreshed
        .episodes
        .iter()
        .find(|e| e.season_number == 2)
        .unwrap()
        .episode_id;

    let src_s2 = dir.path().join("Severance.S02E01.1080p.WEB-DL.mkv");
    std::fs::write(&src_s2, vec![9u8; 4096]).unwrap();
    let imp_s2 = runtime
        .importer
        .import_file(ImportFileRequest {
            source_path: src_s2,
            version_target_id: VersionTargetId::new(series_id),
            episode_ids: vec![s2_ep],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: Some("Severance.S02E01.1080p.WEB-DL".to_string()),
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();

    // PUT /series/{id} toggles Season 1 monitoring to false while keeping Season 2 true.
    let (st, updated_series) = arr_req(
        &app,
        Method::PUT,
        &format!("/sonarr/api/v3/series/{series_id}"),
        Some(&api_key),
        Some(json!({
            "monitored": true,
            "seasons": [
                { "seasonNumber": 1, "monitored": false },
                { "seasonNumber": 2, "monitored": true }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let seasons = updated_series["seasons"].as_array().unwrap();
    let s1_json = seasons.iter().find(|s| s["seasonNumber"] == 1).unwrap();
    let s2_json = seasons.iter().find(|s| s["seasonNumber"] == 2).unwrap();
    assert_eq!(s1_json["monitored"], false);
    assert_eq!(s2_json["monitored"], true);
    assert_eq!(s2_json["statistics"]["sizeOnDisk"], 4096);

    // GET /episodefile without seriesId resolves real seasonNumber (2, not hardcoded 1).
    let (st, ep_files) = arr_req(
        &app,
        Method::GET,
        &format!(
            "/sonarr/api/v3/episodefile?episodeFileIds={}",
            imp_s2.media_file.id.as_i64()
        ),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ep_files.as_array().unwrap().len(), 1);
    assert_eq!(ep_files[0]["seasonNumber"], 2);

    // Fast-path ?tvdbId= lookup works.
    let (st, by_tvdb) = arr_req(
        &app,
        Method::GET,
        "/sonarr/api/v3/series?tvdbId=371980",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(by_tvdb.as_array().unwrap().len(), 1);
    assert_eq!(by_tvdb[0]["id"], series_id);

    // 5. PUT /radarr/api/v3/qualityprofile/{id} preserves VirtualMediaType::Any so it stays
    //    visible on Sonarr.
    let (st, any_qp) = arr_req(
        &app,
        Method::POST,
        "/api/v3/qualityprofile",
        Some(&api_key),
        Some(json!({
            "name": "Shared Any Profile",
            "upgradeAllowed": true,
            "cutoff": 1,
            "items": [
                { "quality": { "id": 1, "name": "Remux-2160p" }, "allowed": true, "items": [] }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let any_qp_id = any_qp["id"].as_i64().unwrap();

    let (st, _) = arr_req(
        &app,
        Method::PUT,
        &format!("/radarr/api/v3/qualityprofile/{any_qp_id}"),
        Some(&api_key),
        Some(json!({
            "name": "Shared Any Profile Updated",
            "upgradeAllowed": true,
            "cutoff": 1,
            "items": [
                { "quality": { "id": 1, "name": "Remux-2160p" }, "allowed": true, "items": [] }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, sonarr_qp) = arr_req(
        &app,
        Method::GET,
        &format!("/sonarr/api/v3/qualityprofile/{any_qp_id}"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(sonarr_qp["name"], "Shared Any Profile Updated");

    // 6. PUT /config/naming persists colonReplacementFormat & multiEpisodeStyle, and
    //    GET /calendar rejects ranges exceeding 366 days.
    let (st, naming) = arr_req(
        &app,
        Method::PUT,
        "/radarr/api/v3/config/naming",
        Some(&api_key),
        Some(json!({
            "colonReplacementFormat": "spaceDash",
            "multiEpisodeStyle": 4
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(naming["colonReplacementFormat"], "spaceDash");
    assert_eq!(naming["multiEpisodeStyle"], "range");

    let (st, _) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/calendar?start=2025-01-01&end=2027-01-01",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn wave_1b_arr_v3_rbac_and_scope_isolation() {
    use marquee_core::{EnqueueJobRequest, JOB_CONFIG_BACKUP, SaveIndexerInput};
    use marquee_domain::{FreeleechMode, IndexerProtocol, QueueClass};

    let (dir, runtime, app, admin, admin_key) =
        boot_admin_env("arr_v3_wave1b.sqlite", ProxyConfig::default()).await;

    let movies_root = dir.path().join("movies_w1b");
    let tv_root = dir.path().join("tv_w1b");
    std::fs::create_dir_all(&movies_root).unwrap();
    std::fs::create_dir_all(&tv_root).unwrap();

    let _movie_lib = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "Movies W1B".to_string(),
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
        .unwrap();
    let _tv_lib = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "TV W1B".to_string(),
            media_type: MediaType::Series,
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
            root_folders: vec![tv_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    // Scoped key with library.view + library.manage + library.delete (NO queue.manage, NO system.settings).
    let (_, lib_key) = runtime
        .auth
        .create_api_key(
            admin.user_id,
            "LibOnly",
            Some(vec![
                "library.view".to_string(),
                "library.manage".to_string(),
                "library.delete".to_string(),
            ]),
        )
        .await
        .unwrap();

    // 1. Non-library system jobs (config_backup) are hidden from /command and /command/{id} without system.settings.
    let backup_job = runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_CONFIG_BACKUP.to_string(),
            queue_class: QueueClass::DiskIo,
            dedup_key: None,
            priority: 5,
            payload: json!({ "arr_command": "Backup", "arr_scope": "radarr" }),
            max_attempts: 1,
            created_by_user_id: Some(admin.user_id),
        })
        .await
        .unwrap();

    let (st, cmds) = arr_req(&app, Method::GET, "/radarr/api/v3/command", Some(&lib_key), None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        cmds.as_array()
            .unwrap()
            .iter()
            .all(|c| c["id"].as_i64() != Some(backup_job.job_id.as_i64())),
        "config_backup job must be hidden from non-system.settings callers"
    );
    let (st, _) = arr_req(
        &app,
        Method::GET,
        &format!("/radarr/api/v3/command/{}", backup_job.job_id.as_i64()),
        Some(&lib_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = arr_req(
        &app,
        Method::GET,
        &format!("/radarr/api/v3/command/{}", backup_job.job_id.as_i64()),
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 2. Queue/search commands require queue.manage.
    for cmd_name in [
        "DownloadedMoviesScan",
        "DownloadedEpisodesScan",
        "RefreshMonitoredDownloads",
        "RssSync",
        "MoviesSearch",
        "MissingMoviesSearch",
        "SeriesSearch",
        "SeasonSearch",
        "EpisodeSearch",
        "MissingEpisodeSearch",
    ] {
        let (st, _) = arr_req(
            &app,
            Method::POST,
            "/radarr/api/v3/command",
            Some(&lib_key),
            Some(json!({ "name": cmd_name })),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{cmd_name} must require queue.manage");
    }

    // 3. add_movie / add_series with searchFor* requires queue.manage.
    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/movie",
        Some(&lib_key),
        Some(json!({
            "title": "Blocked Search Movie",
            "year": 2024,
            "tmdbId": 999111,
            "rootFolderPath": movies_root.to_string_lossy(),
            "addOptions": { "searchForMovie": true }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/sonarr/api/v3/series",
        Some(&lib_key),
        Some(json!({
            "title": "Blocked Search Series",
            "year": 2024,
            "tvdbId": 999222,
            "rootFolderPath": tv_root.to_string_lossy(),
            "addOptions": { "searchForCutoffUnmetEpisodes": true }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 4. /health requires system.settings; /diskspace omits data_dir & out-of-scope roots for non-admins.
    let (st, _) = arr_req(&app, Method::GET, "/radarr/api/v3/health", Some(&lib_key), None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = arr_req(&app, Method::GET, "/radarr/api/v3/health", Some(&admin_key), None).await;
    assert_eq!(st, StatusCode::OK);

    let (st, disks) =
        arr_req(&app, Method::GET, "/radarr/api/v3/diskspace", Some(&lib_key), None).await;
    assert_eq!(st, StatusCode::OK);
    let disk_paths: Vec<&str> = disks
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|d| d["path"].as_str())
        .collect();
    assert!(disk_paths.contains(&movies_root.to_string_lossy().as_ref()));
    assert!(!disk_paths.contains(&tv_root.to_string_lossy().as_ref()));
    assert!(!disk_paths.contains(&dir.path().to_string_lossy().as_ref()));

    // 5. /tag/detail omits indexerIds/downloadClientIds without system.settings; DELETE /tag/{id}
    //    requires library.delete AND system.settings when attached to an indexer.
    let tag = runtime.tags.create("indexer-tag").await.unwrap();
    let free_tag = runtime.tags.create("free-tag").await.unwrap();
    let _idx = runtime
        .acquisition
        .create_indexer(SaveIndexerInput {
            name: "Tagged Indexer".to_string(),
            protocol: IndexerProtocol::Torznab,
            base_url: "http://127.0.0.1:19117".to_string(),
            api_key: None,
            categories: vec![2000],
            enabled: true,
            enable_rss: true,
            enable_interactive_search: true,
            enable_automatic_search: true,
            priority: 1,
            rate_limit_per_min: 60,
            minimum_seeders: 0,
            use_proxy: false,
            download_client_id: None,
            api_path: None,
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            season_pack_seed_time_mins: None,
            freeleech_mode: FreeleechMode::None,
            skip_stalled_strikes: false,
            tag_ids: vec![tag.id],
        })
        .await
        .unwrap();

    let (st, limited_tags) =
        arr_req(&app, Method::GET, "/radarr/api/v3/tag/detail", Some(&lib_key), None).await;
    assert_eq!(st, StatusCode::OK);
    let limited_tag_row = limited_tags
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"].as_i64() == Some(tag.id.as_i64()))
        .unwrap();
    assert!(limited_tag_row.get("indexerIds").is_none());
    assert!(limited_tag_row.get("downloadClientIds").is_none());

    let (st, admin_tags) =
        arr_req(&app, Method::GET, "/radarr/api/v3/tag/detail", Some(&admin_key), None).await;
    assert_eq!(st, StatusCode::OK);
    let admin_tag_row = admin_tags
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"].as_i64() == Some(tag.id.as_i64()))
        .unwrap();
    assert_eq!(admin_tag_row["indexerIds"].as_array().unwrap().len(), 1);

    // Deleting indexer-attached tag without system.settings is 403; unattached tag with library.delete is 200.
    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        &format!("/radarr/api/v3/tag/{}", tag.id.as_i64()),
        Some(&lib_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        &format!("/radarr/api/v3/tag/{}", free_tag.id.as_i64()),
        Some(&lib_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Deleting without library.delete is 403 even on unattached tag.
    let (_, manage_only_key) = runtime
        .auth
        .create_api_key(
            admin.user_id,
            "ManageOnly",
            Some(vec!["library.view".to_string(), "library.manage".to_string()]),
        )
        .await
        .unwrap();
    let tag2 = runtime.tags.create("another-tag").await.unwrap();
    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        &format!("/radarr/api/v3/tag/{}", tag2.id.as_i64()),
        Some(&manage_only_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn wave_3a_arr_v3_ecosystem_parity() {
    use marquee_core::{
        AddBlocklistInput, SaveQualityProfileInput, UpsertMediaFileInput,
    };
    use marquee_domain::quality::{CANONICAL_QUALITIES, QualityTierConfig, SimpleProfileConfig};
    use marquee_domain::{
        DownloadProtocol, ProfileMode, VirtualMediaType,
    };

    let (dir, runtime, app, admin, api_key) =
        boot_admin_env("arr_v3_wave3a.sqlite", ProxyConfig::default()).await;

    let movies_root = dir.path().join("movies_w3a");
    let tv_root = dir.path().join("tv_w3a");
    std::fs::create_dir_all(&movies_root).unwrap();
    std::fs::create_dir_all(&tv_root).unwrap();

    let movie_lib = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "Movies W3A".to_string(),
            media_type: MediaType::Movie,
            root_folders: vec![movies_root.to_string_lossy().to_string()],
            default_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let tv_lib = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "TV W3A".to_string(),
            media_type: MediaType::Series,
            root_folders: vec![tv_root.to_string_lossy().to_string()],
            default_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let tag = runtime.tags.create("wave3a-tag").await.unwrap();

    // 1. POST /movie omitting rootFolderPath (deriving from `path`) + searchForMovie -> JOB_TARGET_SEARCH
    let movie_path = movies_root.join("Inception (2010)");
    let (st, m1_json) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/movie",
        Some(&api_key),
        Some(json!({
            "title": "Inception",
            "year": 2010,
            "tmdbId": 27205,
            "status": "Released",
            "path": movie_path.to_string_lossy(),
            "monitored": true,
            "tags": [tag.id.as_i64()],
            "addOptions": { "searchForMovie": true }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let m1_id = m1_json["id"].as_i64().unwrap();
    assert_eq!(m1_json["status"], "released");
    assert_eq!(m1_json["isAvailable"], true);
    assert_eq!(m1_json["titleSlug"], "inception");
    assert_eq!(
        m1_json["rootFolderPath"],
        movies_root.to_string_lossy().as_ref()
    );
    assert_eq!(m1_json["path"], movie_path.to_string_lossy().as_ref());

    // Verify addOptions.searchForMovie enqueued JOB_TARGET_SEARCH with `version_target_id` (NOT missing_upgrade_sweep / target_id).
    let jobs_page = runtime
        .jobs
        .list(
            marquee_core::PageRequest {
                page: Some(1),
                page_size: Some(20),
            },
            None,
            None,
        )
        .await
        .unwrap();
    let add_movie_job = jobs_page
        .items
        .iter()
        .find(|j| j.payload.get("version_target_id").and_then(Value::as_i64) == Some(m1_id))
        .expect("add_movie should enqueue target_search with version_target_id");
    assert_eq!(add_movie_job.kind, marquee_core::JOB_TARGET_SEARCH);
    assert!(add_movie_job.payload.get("target_id").is_none());

    // Future unreleased movie should have isAvailable == false and normalized status == "announced".
    let (st, m2_json) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/movie",
        Some(&api_key),
        Some(json!({
            "title": "Future SciFi",
            "year": 2099,
            "tmdbId": 999888,
            "status": "Planned",
            "rootFolderPath": movies_root.to_string_lossy(),
            "monitored": true,
            "minimumAvailability": "released"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let m2_id = m2_json["id"].as_i64().unwrap();
    assert_eq!(m2_json["status"], "announced");
    assert_eq!(m2_json["isAvailable"], false);

    // 2. Lookup enrichment: added movie in scope returns full movie JSON (id, path, added, statistics).
    let (st, lookup_arr) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/movie/lookup?term=tmdb:27205",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(lookup_arr[0]["id"], m1_id);
    assert_eq!(lookup_arr[0]["path"], movie_path.to_string_lossy().as_ref());
    assert!(lookup_arr[0].get("added").is_some());
    assert!(lookup_arr[0].get("statistics").is_some());

    let (st, lookup_tmdb) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/movie/lookup/tmdb?tmdbId=27205",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(lookup_tmdb["id"], m1_id);

    // 3. Series with Season 0 + Season 1 + Season 2, path fallback, and statistics.seasonCount excluding Season 0.
    let series_path = tv_root.join("Andor");
    let (st, s1_json) = arr_req(
        &app,
        Method::POST,
        "/sonarr/api/v3/series",
        Some(&api_key),
        Some(json!({
            "title": "Andor",
            "year": 2022,
            "tvdbId": 393189,
            "status": "Returning Series",
            "path": series_path.to_string_lossy(),
            "monitored": true,
            "tags": [tag.id.as_i64()],
            "addOptions": { "searchForMissingEpisodes": true }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let s1_id = s1_json["id"].as_i64().unwrap();
    assert_eq!(s1_json["status"], "continuing");
    assert_eq!(s1_json["ended"], false);
    assert_eq!(s1_json["titleSlug"], "andor");
    assert_eq!(s1_json["path"], series_path.to_string_lossy().as_ref());

    let s1_target = runtime
        .targets
        .get_target(VersionTargetId::new(s1_id))
        .await
        .unwrap();
    runtime
        .catalog
        .sync_seasons_and_episodes(
            s1_target.summary.media_item_id,
            vec![
                UpsertSeasonInput {
                    season_number: 0,
                    name: Some("Specials".to_string()),
                    overview: None,
                    poster_url: None,
                    air_date: None,
                    episodes: vec![UpsertEpisodeInput {
                        episode_number: 1,
                        absolute_number: None,
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Special 1".to_string()),
                        overview: None,
                        air_date: Some("2022-09-01".to_string()),
                        air_timestamp: None,
                        runtime_mins: Some(20),
                    }],
                },
                UpsertSeasonInput {
                    season_number: 1,
                    name: Some("Season 1".to_string()),
                    overview: None,
                    poster_url: None,
                    air_date: Some("2022-09-21".to_string()),
                    episodes: vec![
                        UpsertEpisodeInput {
                            episode_number: 1,
                            absolute_number: Some(1),
                            scene_season_number: None,
                            scene_episode_number: None,
                            scene_absolute_number: None,
                            title: Some("Kassa".to_string()),
                            overview: None,
                            air_date: Some("2022-09-21".to_string()),
                            air_timestamp: None,
                            runtime_mins: Some(42),
                        },
                        UpsertEpisodeInput {
                            episode_number: 2,
                            absolute_number: Some(2),
                            scene_season_number: None,
                            scene_episode_number: None,
                            scene_absolute_number: None,
                            title: Some("That Would Be Me".to_string()),
                            overview: None,
                            air_date: Some("2022-09-21".to_string()),
                            air_timestamp: None,
                            runtime_mins: Some(38),
                        },
                    ],
                },
            ],
            Some(&runtime.quality),
        )
        .await
        .unwrap();

    let (st, s1_get) = arr_req(
        &app,
        Method::GET,
        &format!("/sonarr/api/v3/series/{s1_id}"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    // Season 0 is excluded from statistics.seasonCount!
    assert_eq!(s1_get["statistics"]["seasonCount"], 1);
    assert_eq!(s1_get["seasons"].as_array().unwrap().len(), 2);

    // 4. Commands: targeted search, multi-ID, episode search, refresh, sweep, unknown -> 400, out-of-scope -> 404.
    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/command",
        Some(&api_key),
        Some(json!({ "name": "TotallyBogusCommand" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/command",
        Some(&api_key),
        Some(json!({ "name": "MoviesSearch", "movieIds": [s1_id] })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, multi_msearch) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/command",
        Some(&api_key),
        Some(json!({ "name": "MoviesSearch", "movieIds": [m1_id, m2_id] })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let multi_job = runtime
        .jobs
        .get(JobId::new(multi_msearch["id"].as_i64().unwrap()))
        .await
        .unwrap();
    assert_eq!(multi_job.kind, marquee_core::JOB_TARGET_SEARCH);
    assert_eq!(multi_job.payload["version_target_ids"], json!([m1_id, m2_id]));

    let (st, season_cmd) = arr_req(
        &app,
        Method::POST,
        "/sonarr/api/v3/command",
        Some(&api_key),
        Some(json!({ "name": "SeasonSearch", "seriesId": s1_id, "seasonNumber": 1 })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let season_job = runtime
        .jobs
        .get(JobId::new(season_cmd["id"].as_i64().unwrap()))
        .await
        .unwrap();
    assert_eq!(season_job.kind, marquee_core::JOB_TARGET_SEARCH);
    assert_eq!(season_job.payload["version_target_id"], s1_id);
    assert_eq!(season_job.payload["season"], 1);

    // Get episode IDs for EpisodeSearch and repeated-param tests
    let (st, eps_list) = arr_req(
        &app,
        Method::GET,
        &format!("/sonarr/api/v3/episode?seriesId={s1_id}&seasonNumber=1"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let eps_arr = eps_list.as_array().unwrap();
    assert_eq!(eps_arr.len(), 2);
    let ep1_id = eps_arr[0]["id"].as_i64().unwrap();
    let ep2_id = eps_arr[1]["id"].as_i64().unwrap();

    let (st, ep_cmd) = arr_req(
        &app,
        Method::POST,
        "/sonarr/api/v3/command",
        Some(&api_key),
        Some(json!({ "name": "EpisodeSearch", "episodeIds": [ep1_id, ep2_id] })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let ep_job = runtime
        .jobs
        .get(JobId::new(ep_cmd["id"].as_i64().unwrap()))
        .await
        .unwrap();
    assert_eq!(ep_job.kind, marquee_core::JOB_TARGET_SEARCH);
    assert_eq!(ep_job.payload["search_targets"].as_array().unwrap().len(), 2);

    let (st, refresh_cmd) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/command",
        Some(&api_key),
        Some(json!({ "name": "RefreshMovie", "movieId": m1_id })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let refresh_job = runtime
        .jobs
        .get(JobId::new(refresh_cmd["id"].as_i64().unwrap()))
        .await
        .unwrap();
    assert_eq!(refresh_job.kind, marquee_core::JOB_LIBRARY_RESCAN);
    assert_eq!(refresh_job.payload["version_target_id"], m1_id);

    let (st, missing_cmd) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/command",
        Some(&api_key),
        Some(json!({ "name": "MissingMoviesSearch" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let missing_job = runtime
        .jobs
        .get(JobId::new(missing_cmd["id"].as_i64().unwrap()))
        .await
        .unwrap();
    assert_eq!(missing_job.kind, marquee_core::JOB_MISSING_UPGRADE_SWEEP);
    assert_eq!(missing_job.payload["media_types"], json!(["movie"]));

    // 5. Repeated query params (?episodeIds=1&episodeIds=2) + Bazarr file metadata + GET/PUT /episode/{id}
    let (st, rep_eps) = arr_req(
        &app,
        Method::GET,
        &format!("/sonarr/api/v3/episode?episodeIds={ep1_id}&episodeIds={ep2_id}"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(rep_eps.as_array().unwrap().len(), 2);

    let ep_file = runtime
        .targets
        .upsert_media_file(UpsertMediaFileInput {
            version_target_id: VersionTargetId::new(s1_id),
            relative_path: "Season 01/Andor - S01E01 - Kassa.mkv".to_string(),
            size_bytes: 2_000_000,
            part_number: None,
            resolution: Some("1080p".to_string()),
            video_codec: Some("x265".to_string()),
            hdr_format: None,
            audio_codec: Some("DDP".to_string()),
            audio_channels: Some("5.1".to_string()),
            audio_languages: Some("eng, jpn".to_string()),
            subtitle_languages: Some("eng, spa".to_string()),
            release_group: Some("NTb".to_string()),
            quality_source: Some("WEB-DL".to_string()),
            quality_tier: Some("WEBDL-1080p".to_string()),
            custom_format_score: Some(50),
            edition: None,
            original_filename: Some("Andor.S01E01.1080p.WEB-DL.DDP5.1-NTb.mkv".to_string()),
            media_info_json: None,
            episode_ids: vec![marquee_domain::EpisodeId::new(ep1_id)],
        })
        .await
        .unwrap();

    let (st, ep_by_file) = arr_req(
        &app,
        Method::GET,
        &format!(
            "/sonarr/api/v3/episode?episodeFileId={}&includeEpisodeFile=true",
            ep_file.id.as_i64()
        ),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ep_by_file.as_array().unwrap().len(), 1);
    assert_eq!(ep_by_file[0]["id"], ep1_id);
    assert_eq!(
        ep_by_file[0]["episodeFile"]["mediaInfo"]["audioLanguages"],
        "eng/jpn"
    );
    assert_eq!(
        ep_by_file[0]["episodeFile"]["mediaInfo"]["subtitles"],
        "eng/spa"
    );
    assert_eq!(
        ep_by_file[0]["episodeFile"]["sceneName"],
        "Andor.S01E01.1080p.WEB-DL.DDP5.1-NTb"
    );
    assert_eq!(
        ep_by_file[0]["episodeFile"]["originalFilePath"],
        "Andor.S01E01.1080p.WEB-DL.DDP5.1-NTb.mkv"
    );
    assert_eq!(
        ep_by_file[0]["episodeFile"]["languages"],
        json!([
            { "id": 1, "name": "English" },
            { "id": 8, "name": "Japanese" }
        ])
    );

    let (st, ep_single) = arr_req(
        &app,
        Method::GET,
        &format!("/sonarr/api/v3/episode/{ep1_id}?includeEpisodeFile=true"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ep_single["id"], ep1_id);
    assert!(ep_single["episodeFile"].is_object());

    let (st, ep_put) = arr_req(
        &app,
        Method::PUT,
        &format!("/sonarr/api/v3/episode/{ep1_id}"),
        Some(&api_key),
        Some(json!({ "monitored": false })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ep_put["monitored"], false);

    // 6. Scope-aware Custom Formats (Sonarr vs Radarr SourceSpecification, unknown spec, exceptLanguage, IndexerFlag)
    let (st, scf) = arr_req(
        &app,
        Method::POST,
        "/sonarr/api/v3/customformat",
        Some(&api_key),
        Some(json!({
            "name": "Sonarr Spec Parity",
            "includeCustomFormatWhenRenaming": false,
            "specifications": [
                {
                    "name": "WEB Source",
                    "implementation": "SourceSpecification",
                    "negate": false,
                    "required": true,
                    "fields": [{ "name": "value", "value": 3 }]
                },
                {
                    "name": "Not English",
                    "implementation": "LanguageSpecification",
                    "negate": false,
                    "required": true,
                    "fields": [
                        { "name": "value", "value": 1 },
                        { "name": "exceptLanguage", "value": true }
                    ]
                },
                {
                    "name": "Internal Flag",
                    "implementation": "IndexerFlagSpecification",
                    "negate": false,
                    "required": false,
                    "fields": [{ "name": "value", "value": 32 }]
                },
                {
                    "name": "Season Pack",
                    "implementation": "ReleaseTypeSpecification",
                    "negate": false,
                    "required": false,
                    "fields": [{ "name": "value", "value": 2 }]
                }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let scf_id = scf["id"].as_i64().unwrap();
    let s_specs = scf["specifications"].as_array().unwrap();
    assert_eq!(s_specs[0]["fields"][0]["value"], 3); // Sonarr WEB = 3
    assert_eq!(s_specs[1]["negate"], false);
    assert_eq!(s_specs[1]["fields"][1]["name"], "exceptLanguage");
    assert_eq!(s_specs[1]["fields"][1]["value"], true);
    assert_eq!(s_specs[2]["fields"][0]["value"], 32); // integer bitmask
    assert_eq!(s_specs[3]["implementation"], "ReleaseTypeSpecification");

    // Reading the same CF from Radarr translates SourceSpecification to Radarr ID 7 (webdl).
    let (st, rcf) = arr_req(
        &app,
        Method::GET,
        &format!("/radarr/api/v3/customformat/{scf_id}"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(rcf["specifications"][0]["fields"][0]["value"], 7);

    // 7. Scope-aware /config/naming/{id} & /config/mediamanagement/{id}
    let (st, r_naming) = arr_req(
        &app,
        Method::PUT,
        "/radarr/api/v3/config/naming/1",
        Some(&api_key),
        Some(json!({
            "colonReplacementFormat": "spaceDashSpace",
            "multiEpisodeStyle": "prefixedRange"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(r_naming["colonReplacementFormat"], "spaceDashSpace");
    assert_eq!(r_naming["multiEpisodeStyle"], "prefixedRange");

    let (st, s_naming) = arr_req(
        &app,
        Method::GET,
        "/sonarr/api/v3/config/naming/1",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(s_naming["colonReplacementFormat"], 3);
    assert_eq!(s_naming["multiEpisodeStyle"], 5);

    let (st, lib_tv_naming) = arr_req(
        &app,
        Method::GET,
        &format!("/arr/library/{}/api/v3/config/naming/1", tv_lib.id.as_i64()),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(lib_tv_naming["colonReplacementFormat"], 3);

    let (st, _) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/config/naming/2",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, _) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/config/mediamanagement/1",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/config/mediamanagement/99",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // 8. History endpoints (/history/since, /history/movie, /history/series) + camelCase eventType
    let src_m = dir.path().join("Inception.2010.1080p.BluRay.mkv");
    std::fs::write(&src_m, vec![1u8; 512]).unwrap();
    runtime
        .importer
        .import_file(ImportFileRequest {
            source_path: src_m,
            version_target_id: VersionTargetId::new(m1_id),
            episode_ids: vec![],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: Some("Inception.2010.1080p.BluRay".to_string()),
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();

    let (st, m_hist) = arr_req(
        &app,
        Method::GET,
        &format!("/radarr/api/v3/history/movie?movieId={m1_id}"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let m_hist_arr = m_hist.as_array().unwrap();
    assert!(!m_hist_arr.is_empty());
    assert_eq!(m_hist_arr[0]["eventType"], "downloadFolderImported");

    let (st, since_hist) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/history/since?date=2020-01-01&eventType=downloadFolderImported",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!since_hist.as_array().unwrap().is_empty());

    let (st, s_hist) = arr_req(
        &app,
        Method::GET,
        &format!("/sonarr/api/v3/history/series?seriesId={s1_id}&seasonNumber=1"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(s_hist.is_array());

    // 9. Blocklist endpoints + scope isolation
    let m1_target = runtime
        .targets
        .get_target(VersionTargetId::new(m1_id))
        .await
        .unwrap();
    let bl_movie = runtime
        .acquisition
        .add_blocklist_entry(AddBlocklistInput {
            media_item_id: Some(m1_target.summary.media_item_id),
            indexer_name: Some("TestIdx".to_string()),
            protocol: DownloadProtocol::Torrent,
            release_title: "Inception.2010.BAD.mkv".to_string(),
            download_id: Some("dl-m1".to_string()),
            reason: "Failed import".to_string(),
        })
        .await
        .unwrap();
    let bl_series = runtime
        .acquisition
        .add_blocklist_entry(AddBlocklistInput {
            media_item_id: Some(s1_target.summary.media_item_id),
            indexer_name: Some("TestIdx".to_string()),
            protocol: DownloadProtocol::Usenet,
            release_title: "Andor.S01E01.BAD.nzb".to_string(),
            download_id: Some("dl-s1".to_string()),
            reason: "Missing articles".to_string(),
        })
        .await
        .unwrap();

    let (st, radarr_bl) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/blocklist?protocols=torrent",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(radarr_bl["totalRecords"], 1);
    assert_eq!(radarr_bl["records"][0]["movieId"], m1_id);

    // Deleting series blocklist item from Radarr scope -> 404
    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        &format!("/radarr/api/v3/blocklist/{}", bl_series.id.as_i64()),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        &format!("/radarr/api/v3/blocklist/{}", bl_movie.id.as_i64()),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        "/sonarr/api/v3/blocklist/bulk",
        Some(&api_key),
        Some(json!({ "ids": [bl_series.id.as_i64()] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 10. Interactive /release + /movie/editor + /series/editor + /tag/detail
    let (st, rels) = arr_req(
        &app,
        Method::GET,
        &format!("/radarr/api/v3/release?movieId={m1_id}"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(rels.is_array());

    let (st, _) = arr_req(
        &app,
        Method::GET,
        &format!("/radarr/api/v3/release?movieId={s1_id}"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (_, lib_only_key) = runtime
        .auth
        .create_api_key(
            admin.user_id,
            "LibOnlyW3A",
            Some(vec!["library.view".to_string(), "library.manage".to_string()]),
        )
        .await
        .unwrap();
    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/release",
        Some(&lib_only_key),
        Some(json!({ "movieId": m1_id, "guid": "x" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // /tag/detail populates movieIds & seriesIds in scope!
    let (st, r_tag_details) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/tag/detail",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let r_tag = r_tag_details
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"].as_i64() == Some(tag.id.as_i64()))
        .unwrap();
    assert!(
        r_tag["movieIds"]
            .as_array()
            .unwrap()
            .contains(&json!(m1_id))
    );

    let (st, edited_movies) = arr_req(
        &app,
        Method::PUT,
        "/radarr/api/v3/movie/editor",
        Some(&api_key),
        Some(json!({
            "movieIds": [m1_id, m2_id],
            "monitored": false,
            "tags": [tag.id.as_i64()],
            "applyTags": "add"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(edited_movies.as_array().unwrap().len(), 2);
    assert_eq!(edited_movies[0]["monitored"], false);
    assert_eq!(edited_movies[1]["monitored"], false);

    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        "/radarr/api/v3/movie/editor",
        Some(&api_key),
        Some(json!({ "movieIds": [m2_id], "deleteFiles": false })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, edited_series) = arr_req(
        &app,
        Method::PUT,
        "/sonarr/api/v3/series/editor",
        Some(&api_key),
        Some(json!({
            "seriesIds": [s1_id],
            "monitored": false,
            "seasonFolder": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(edited_series[0]["monitored"], false);
    assert_eq!(edited_series[0]["seasonFolder"], false);

    // 11. Audit 11 P1-2: Protect Simple quality profiles on PUT /qualityprofile/{id}
    let simple_qualities: Vec<QualityTierConfig> = CANONICAL_QUALITIES
        .iter()
        .map(|q| QualityTierConfig {
            name: (*q).to_string(),
            allowed: true,
            min_mb_per_min: None,
            max_mb_per_min: None,
            group: None,
        })
        .collect();
    let simple_qp = runtime
        .quality
        .create_profile(SaveQualityProfileInput {
            name: "Simple H265 Profile".to_string(),
            media_type: VirtualMediaType::Movie,
            mode: ProfileMode::Simple,
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: simple_qualities,
            format_scores: Default::default(),
            simple_config: Some(SimpleProfileConfig {
                enabled: true,
                codec: "h265".to_string(),
                ..Default::default()
            }),
        })
        .await
        .unwrap();

    // Updating a Simple profile without CF scores preserves Simple mode & simple_config!
    let (st, _) = arr_req(
        &app,
        Method::PUT,
        &format!("/radarr/api/v3/qualityprofile/{}", simple_qp.id.as_i64()),
        Some(&api_key),
        Some(json!({
            "name": "Simple H265 Renamed",
            "upgradeAllowed": true,
            "cutoff": 3,
            "items": [
                { "quality": { "id": 3, "name": "WEBDL-2160p" }, "allowed": true, "items": [] }
            ],
            "formatItems": []
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let reloaded_qp = runtime.quality.get_profile(simple_qp.id).await.unwrap();
    assert_eq!(reloaded_qp.mode, ProfileMode::Simple);
    assert_eq!(
        reloaded_qp
            .simple_config
            .as_ref()
            .map(|c| c.codec.as_str()),
        Some("h265")
    );

    // Pushing Custom Format scores onto a Simple profile returns 409 Conflict!
    let (st, _) = arr_req(
        &app,
        Method::PUT,
        &format!("/radarr/api/v3/qualityprofile/{}", simple_qp.id.as_i64()),
        Some(&api_key),
        Some(json!({
            "name": "Simple H265 With CF",
            "upgradeAllowed": true,
            "cutoff": 3,
            "items": [
                { "quality": { "id": 3, "name": "WEBDL-2160p" }, "allowed": true, "items": [] }
            ],
            "formatItems": [
                { "format": scf_id, "name": "Sonarr Spec Parity", "score": 500 }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    // Cleanup check: movie_lib still intact
    assert!(movie_lib.id.as_i64() > 0);
}

#[tokio::test]
async fn seerr_case_insensitive_routes_and_preset_scopes() {
    let (_dir, runtime, app, admin, _admin_key) =
        boot_admin_env("seerr_case_routes.sqlite", ProxyConfig::default()).await;

    // Create a scoped API key matching the UI "Seerr / Jellyseerr" preset.
    let (_summary, seerr_key) = runtime
        .auth
        .create_api_key(
            admin.user_id,
            "Seerr",
            Some(vec![
                "library.view".to_string(),
                "library.manage".to_string(),
                "queue.view".to_string(),
                "queue.manage".to_string(),
            ]),
        )
        .await
        .unwrap();

    let movie_lib = runtime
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
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            root_folders: vec![],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let profiles = runtime.quality.list_profiles().await.unwrap();
    let any_profile_id = profiles[0].id.as_i64();

    // 1. Seerr calls GET /qualityProfile (camelCase) on Radarr & Sonarr during Test.
    for uri in [
        "/radarr/api/v3/qualityProfile",
        "/radarr/api/v3/qualityProfile/",
        "/radarr/api/v3/profile",
        "/sonarr/api/v3/qualityProfile",
        "/api/v3/qualityProfile",
        &format!("/arr/library/{}/api/v3/qualityProfile", movie_lib.id.as_i64()),
    ] {
        let (st, body) = arr_req(&app, Method::GET, uri, Some(&seerr_key), None).await;
        assert_eq!(st, StatusCode::OK, "expected 200 OK for {uri}: {body}");
        assert!(
            body.as_array().is_some_and(|a| !a.is_empty()),
            "expected non-empty profile list for {uri}: {body}"
        );
    }

    // 2. Single profile lookup with mixed case, trailing slash, and library scope + {id}.
    for uri in [
        format!("/radarr/api/v3/qualityProfile/{any_profile_id}"),
        format!("/radarr/api/v3/qualityProfile/{any_profile_id}/"),
        format!("/radarr/api/v3/profile/{any_profile_id}"),
        format!(
            "/arr/library/{}/api/v3/qualityProfile/{any_profile_id}/",
            movie_lib.id.as_i64()
        ),
    ] {
        let (st, body) = arr_req(&app, Method::GET, &uri, Some(&seerr_key), None).await;
        assert_eq!(st, StatusCode::OK, "expected 200 OK for {uri}: {body}");
        assert_eq!(body["id"], any_profile_id);
    }

    // 3. Other camelCase Arr endpoints and Seerr queue polling with the preset key.
    for uri in [
        "/radarr/api/v3/rootFolder",
        "/sonarr/api/v3/languageProfile",
        "/radarr/api/v3/diskSpace",
        "/radarr/api/v3/queue",
        "/sonarr/api/v3/queue",
        "/radarr/api/",
        "/sonarr/api/",
    ] {
        let (st, body) = arr_req(&app, Method::GET, uri, Some(&seerr_key), None).await;
        assert_eq!(st, StatusCode::OK, "expected 200 OK for {uri}: {body}");
    }

    // 4. Auth is enforced BEFORE case-insensitive fallback dispatch.
    let (st, _) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/qualityProfile",
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // 5. Unknown mixed-case paths still return 404 without recursing.
    let (st, body) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/DoesNotExist/",
        Some(&seerr_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "body={body}");
}

#[tokio::test]
async fn arr_v3_presets_exclusions_commands_and_calendar_parity() {
    let (dir, runtime, app, admin, _admin_key) =
        boot_admin_env("arr_presets_parity.sqlite", ProxyConfig::default()).await;

    let movie_root = dir.path().join("movies");
    std::fs::create_dir_all(&movie_root).unwrap();
    let movie_lib = runtime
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
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            root_folders: vec![movie_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let rf_id = movie_lib.root_folders[0].id.as_i64();

    // Helper to create a key with exact UI preset scopes
    let make_key = |name: &'static str, scopes: &[&str]| {
        let rt = runtime.clone();
        let uid = admin.user_id;
        let scopes: Vec<String> = scopes.iter().map(|s| (*s).to_string()).collect();
        async move {
            rt.auth
                .create_api_key(uid, name, Some(scopes))
                .await
                .unwrap()
                .1
        }
    };

    let bazarr_key = make_key("Bazarr", &["library.view", "library.manage", "queue.view"]).await;
    let homepage_key =
        make_key("Homepage", &["library.view", "queue.view", "calendar.view"]).await;
    let maintainerr_key = make_key(
        "Maintainerr",
        &["library.view", "library.manage", "library.delete", "queue.view"],
    )
    .await;
    let huntarr_key = make_key("Huntarr", &["library.view", "queue.view", "queue.manage"]).await;

    // 1. Bazarr preset: library, history, rootFolder/{id}, languageProfile/{id}, and case-insensitive RescanFolders
    for uri in [
        "/radarr/api/v3/movie",
        "/radarr/api/v3/history",
        &format!("/radarr/api/v3/rootFolder/{rf_id}"),
        "/sonarr/api/v3/languageProfile/1",
    ] {
        let (st, body) = arr_req(&app, Method::GET, uri, Some(&bazarr_key), None).await;
        assert_eq!(st, StatusCode::OK, "bazarr GET {uri}: {body}");
    }
    let (st, cmd) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/command",
        Some(&bazarr_key),
        Some(json!({ "name": "rescanfolders" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "case-insensitive command: {cmd}");
    assert_eq!(cmd["name"], "RescanFolders");

    // 2. Maintainerr preset: /exclusions and /importlistexclusion full CRUD + scope isolation
    let (st, created) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/exclusions",
        Some(&maintainerr_key),
        Some(json!({
            "tmdbId": 550,
            "movieTitle": "Fight Club",
            "movieYear": 1999
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "create exclusion: {created}");
    let excl_id = created["id"].as_i64().unwrap();
    assert_eq!(created["tmdbId"], 550);
    assert_eq!(created["movieTitle"], "Fight Club");

    // Visible on Radarr (/exclusions & /importListExclusion/paged), isolated from Sonarr
    let (st, list) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/importListExclusion",
        Some(&maintainerr_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(list.as_array().unwrap().len(), 1);

    let (st, paged) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/exclusions/paged?page=1&pageSize=10",
        Some(&maintainerr_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(paged["totalRecords"], 1);

    let (st, sonarr_list) = arr_req(
        &app,
        Method::GET,
        "/sonarr/api/v3/importListExclusion",
        Some(&maintainerr_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(sonarr_list.as_array().unwrap().is_empty());

    // Read-only Homepage key cannot delete exclusions (403); Maintainerr key can (200)
    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        &format!("/radarr/api/v3/exclusions/{excl_id}"),
        Some(&homepage_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        &format!("/radarr/api/v3/exclusions/{excl_id}"),
        Some(&maintainerr_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 3. Homepage preset: movie, wanted/missing, queue/status, and calendar (with airDateUtc + series)
    for uri in [
        "/radarr/api/v3/movie",
        "/radarr/api/v3/wanted/missing",
        "/radarr/api/v3/queue/status",
        "/sonarr/api/v3/calendar",
    ] {
        let (st, body) = arr_req(&app, Method::GET, uri, Some(&homepage_key), None).await;
        assert_eq!(st, StatusCode::OK, "homepage GET {uri}: {body}");
    }

    // 4. Huntarr / Cleanuparr preset: wanted/cutoff, queue, blocklist, and case-insensitive rssSync command
    for uri in [
        "/radarr/api/v3/wanted/cutoff",
        "/radarr/api/v3/queue",
        "/radarr/api/v3/blocklist",
    ] {
        let (st, body) = arr_req(&app, Method::GET, uri, Some(&huntarr_key), None).await;
        assert_eq!(st, StatusCode::OK, "huntarr GET {uri}: {body}");
    }
    let (st, cmd) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/command",
        Some(&huntarr_key),
        Some(json!({ "name": "rsssync" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "huntarr rssSync: {cmd}");
    assert_eq!(cmd["name"], "RssSync");
}

#[tokio::test]
async fn nzb360_dashboard_widgets_payload_contract() {
    use chrono::NaiveDate;
    use marquee_core::{CreateVersionTargetInput, UpsertMovieInput, UpsertSeriesInput};
    use marquee_domain::{EpisodeOrdering, ExternalIdProvider, SeriesType, SourceKind};

    let (dir, runtime, app, _admin, api_key) =
        boot_admin_env("nzb360_contract.sqlite", ProxyConfig::default()).await;

    let movie_root = dir.path().join("movies");
    let tv_root = dir.path().join("tv");
    std::fs::create_dir_all(&movie_root).unwrap();
    std::fs::create_dir_all(&tv_root).unwrap();

    let movie_lib = runtime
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
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            root_folders: vec![movie_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let tv_lib = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "TV".to_string(),
            media_type: MediaType::Series,
            default_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            root_folders: vec![tv_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let today = chrono::Utc::now().date_naive();
    let release_day = (today + chrono::Duration::days(3))
        .format("%Y-%m-%d")
        .to_string();

    let movie_item = runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Dune Part Two".to_string(),
            year: Some(2024),
            overview: Some("Paul Atreides unites with the Fremen.".to_string()),
            status: Some("Released".to_string()),
            poster_url: Some("https://image.tmdb.org/t/p/w500/poster.jpg".to_string()),
            backdrop_url: Some("https://image.tmdb.org/t/p/w1280/fanart.jpg".to_string()),
            runtime_mins: Some(166),
            content_rating: Some("PG-13".to_string()),
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: Some(release_day.clone()),
            digital_release_date: Some(release_day.clone()),
            physical_release_date: None,
            external_ids: vec![
                (ExternalIdProvider::TmdbMovie, "693134".to_string()),
                (ExternalIdProvider::Imdb, "tt15239678".to_string()),
            ],
            aliases: vec![],
            genres: vec!["Science Fiction".to_string()],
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
            edition: None,
            preferred_language: None,
            folder_path: "Dune Part Two (2024)".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
        })
        .await
        .unwrap();

    // Import a movie file so movieFile.mediaInfo.audioChannels is exercised
    let src_mkv = dir.path().join("Dune.Part.Two.2024.1080p.WEB-DL.DDP5.1.mkv");
    std::fs::write(&src_mkv, vec![0u8; 2048]).unwrap();
    runtime
        .importer
        .import_file(ImportFileRequest {
            source_path: src_mkv,
            version_target_id: movie_target.summary.id,
            episode_ids: vec![],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: Some("Dune.Part.Two.2024.1080p.WEB-DL.DDP5.1-FLUX".to_string()),
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();

    let tv_item = runtime
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Severance".to_string(),
            year: Some(2022),
            overview: Some("Work-life balance taken literally.".to_string()),
            status: Some("Continuing".to_string()),
            poster_url: Some("https://image.tmdb.org/t/p/w500/sev_poster.jpg".to_string()),
            backdrop_url: Some("https://image.tmdb.org/t/p/w1280/sev_fanart.jpg".to_string()),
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
                (ExternalIdProvider::Imdb, "tt11280740".to_string()),
            ],
            aliases: vec![],
            genres: vec!["Drama".to_string()],
            synced_now: true,
        })
        .await
        .unwrap();
    runtime
        .catalog
        .sync_seasons_and_episodes(
            tv_item.id,
            vec![UpsertSeasonInput {
                season_number: 1,
                name: Some("Season 1".to_string()),
                overview: None,
                poster_url: None,
                air_date: Some(release_day.clone()),
                episodes: vec![UpsertEpisodeInput {
                    episode_number: 1,
                    absolute_number: Some(1),
                    scene_season_number: None,
                    scene_episode_number: None,
                    scene_absolute_number: None,
                    title: Some("Good News About Hell".to_string()),
                    overview: Some("Mark leads the team.".to_string()),
                    air_date: Some(release_day.clone()),
                    air_timestamp: NaiveDate::parse_from_str(&release_day, "%Y-%m-%d")
                        .ok()
                        .and_then(|d| d.and_hms_opt(0, 0, 0))
                        .map(|ndt| chrono::DateTime::<chrono::Utc>::from_naive_utc_and_offset(ndt, chrono::Utc)),
                    runtime_mins: Some(57),
                }],
            }],
            None,
        )
        .await
        .unwrap();

    let tv_target = runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: tv_item.id,
            library_id: tv_lib.id,
            root_folder_id: tv_lib.root_folders[0].id,
            label: "Default".to_string(),
            edition: None,
            preferred_language: None,
            folder_path: "Severance (2022)".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: true,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
        })
        .await
        .unwrap();
    let ep1_id = tv_target.episodes[0].episode_id;

    // Import an episode file so Sonarr history & episodeFile.mediaInfo.audioChannels are exercised
    let ep_mkv = dir.path().join("Severance.S01E01.1080p.WEB-DL.DDP5.1.mkv");
    std::fs::write(&ep_mkv, vec![0u8; 2048]).unwrap();
    runtime
        .importer
        .import_file(ImportFileRequest {
            source_path: ep_mkv,
            version_target_id: tv_target.summary.id,
            episode_ids: vec![ep1_id],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: Some("Severance.S01E01.1080p.WEB-DL-FLUX".to_string()),
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();

    // 1. GET /radarr/api/v3/movie: numeric audioChannels, ISO-8601 UTC dates, ratings, poster + fanart
    let (st, movies) = arr_req(&app, Method::GET, "/radarr/api/v3/movie", Some(&api_key), None).await;
    assert_eq!(st, StatusCode::OK);
    let m = &movies.as_array().unwrap()[0];
    assert!(m["movieFile"]["mediaInfo"]["audioChannels"].is_number(), "audioChannels must be numeric: {m}");
    assert!(m["ratings"]["tmdb"]["value"].is_number());
    assert!(m["digitalRelease"].as_str().unwrap().contains('T'));
    assert!(m["inCinemas"].as_str().unwrap().contains('T'));
    assert!(m.get("physicalRelease").is_none(), "unset date must be omitted rather than null");
    assert_eq!(m["images"].as_array().unwrap().len(), 2);
    assert_eq!(m["certification"], "PG-13");
    assert!(m["imdbId"].is_string());

    // 2. GET /radarr/api/v3/history?includeMovie=true ("Downloaded Recently")
    let (st, radarr_hist) = arr_req(
        &app,
        Method::GET,
        "/radarr/api/v3/history?page=1&pageSize=25&includeMovie=true",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let h0 = &radarr_hist["records"].as_array().unwrap()[0];
    assert!(h0["movie"].is_object(), "includeMovie=true must embed full movie: {h0}");
    assert_eq!(h0["movie"]["tmdbId"], 693134);
    assert!(h0["data"].is_object(), "history data must never be null: {h0}");
    assert!(h0["movieId"].is_i64());
    assert!(h0["quality"]["quality"]["source"].is_string());

    // 3. GET /sonarr/api/v3/history?includeSeries=true&includeEpisode=true ("Downloaded Recently")
    let (st, sonarr_hist) = arr_req(
        &app,
        Method::GET,
        "/sonarr/api/v3/history?page=1&pageSize=25&includeSeries=true&includeEpisode=true",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let sh0 = &sonarr_hist["records"].as_array().unwrap()[0];
    assert!(sh0["series"].is_object(), "includeSeries=true must embed series: {sh0}");
    assert_eq!(sh0["series"]["tvdbId"], 371980);
    assert!(sh0["episode"].is_object(), "includeEpisode=true must embed episode: {sh0}");
    assert_eq!(sh0["episode"]["seasonNumber"], 1);
    assert!(sh0["data"].is_object(), "history data must default to empty object: {sh0}");

    // 4. GET /radarr/api/v3/calendar & /sonarr/api/v3/calendar?includeSeries=true ("Upcoming")
    let start_s = today.format("%Y-%m-%d").to_string();
    let end_s = (today + chrono::Duration::days(10))
        .format("%Y-%m-%d")
        .to_string();
    let (st, radarr_cal) = arr_req(
        &app,
        Method::GET,
        &format!("/radarr/api/v3/calendar?start={start_s}&end={end_s}"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let rc0 = &radarr_cal.as_array().unwrap()[0];
    assert_eq!(rc0["tmdbId"], 693134);
    assert!(rc0["ratings"]["tmdb"].is_object());
    assert!(rc0["images"].as_array().unwrap().len() == 2);

    let (st, sonarr_cal) = arr_req(
        &app,
        Method::GET,
        &format!("/sonarr/api/v3/calendar?start={start_s}&end={end_s}&includeSeries=true"),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let sc0 = &sonarr_cal.as_array().unwrap()[0];
    assert!(sc0["airDateUtc"].as_str().unwrap().contains('T'));
    assert_eq!(sc0["series"]["tvdbId"], 371980);
    assert!(sc0["series"]["ratings"].is_object());
    assert_eq!(sc0["series"]["images"].as_array().unwrap().len(), 2);
}

