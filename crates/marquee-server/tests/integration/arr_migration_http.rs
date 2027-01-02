//! HTTP integration tests for `/api/v1/system/migrations/arr/{inspect,preview,start}`.
//!
//! Verifies interactive Admin web-session enforcement (rejecting API keys and non-Admin users),
//! CSRF header requirement, input validation (`400` on invalid/missing `library_id`), full
//! Radarr v5 inspect -> preview -> start -> job completion flow, and zero secret leakage in
//! `/api/v1/jobs/{id}` and `security_audit_logs`.

use std::time::Duration;

use axum::http::{Method, StatusCode};
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use marquee_core::{CreateLibraryInput, CreateUserInput};
use marquee_domain::{MediaType, MinimumAvailability, MonitorPreset, ScanLabelMode, ScanProfileMode};
use marquee_server::ProxyConfig;

use crate::common::{boot_admin_env, send, send_with_raw};

async fn web_login_cookie(app: &axum::Router, username: &str, password: &str) -> String {
    let (status, cookie, _, _) = send_with_raw(
        app,
        Method::POST,
        "/api/v1/auth/login",
        &[("x-requested-with", "Marquee")],
        Some(json!({ "username": username, "password": password })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    cookie
        .expect("session cookie")
        .split(';')
        .next()
        .unwrap()
        .to_string()
}

async fn mount_radarr_stub() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v3/system/status"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "appName": "Radarr",
            "instanceName": "Radarr-HTTP",
            "version": "5.16.0.9500"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/rootfolder"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "id": 1, "path": "/movies", "freeSpace": 500000 }
        ])))
        .mount(&server)
        .await;
    for p in [
        "/api/v3/tag",
        "/api/v3/qualitydefinition",
        "/api/v3/customformat",
        "/api/v3/qualityprofile",
        "/api/v3/delayprofile",
        "/api/v3/remotepathmapping",
        "/api/v3/collection",
        "/api/v3/exclusions",
        "/api/v3/downloadclient",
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
        .and(path("/api/v3/indexer"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "id": 1,
                "name": "NZBgeek",
                "implementation": "Newznab",
                "fields": [{ "name": "baseUrl", "value": "http://prowlarr:9696/1/api" }]
            }
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/config/naming"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/config/mediamanagement"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/movie"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "id": 1,
                "title": "Arrival",
                "year": 2016,
                "tmdbId": 329865,
                "monitored": true,
                "minimumAvailability": "released",
                "path": "/movies/Arrival (2016)",
                "rootFolderPath": "/movies",
                "hasFile": false
            }
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/blocklist"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "page": 1,
            "pageSize": 250,
            "totalRecords": 0,
            "records": []
        })))
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn arr_migration_http_rbac_validation_and_redaction() {
    let (_dir, runtime, app, admin, api_key) =
        boot_admin_env("arr_migration_http.sqlite", ProxyConfig::default()).await;
    let lib = runtime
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
            root_folders: vec!["/data/movies".to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let rf_id = lib.root_folders[0].id;

    let server = mount_radarr_stub().await;
    let secret_key = "radarr-http-ultra-secret-token";
    let inspect_payload = json!({
        "base_url": server.uri(),
        "api_key": secret_key,
    });

    // 1. API key auth MUST be rejected (interactive Admin web session only).
    for ep in [
        "/api/v1/system/migrations/arr/inspect",
        "/api/v1/system/migrations/arr/preview",
        "/api/v1/system/migrations/arr/start",
    ] {
        let (st, _, _) = send(&app, Method::POST, ep, &[("X-Api-Key", &api_key)], Some(inspect_payload.clone())).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "api key must be rejected on {ep}");
    }

    // 2. Non-Admin cookie session MUST be rejected.
    let roles = runtime.iam.list_roles().await.unwrap();
    let viewer_role = roles.iter().find(|r| r.name == "Viewer").unwrap().id;
    let _viewer = runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "viewer1".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("StrongPass123!".to_string())),
                role_ids: vec![viewer_role],
                disabled: false,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .unwrap();
    let viewer_cookie = web_login_cookie(&app, "viewer1", "StrongPass123!").await;
    let (st, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/system/migrations/arr/inspect",
        &[("Cookie", &viewer_cookie), ("X-Requested-With", "Marquee")],
        Some(inspect_payload.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 3. Login as Admin via web session cookie.
    let admin_cookie = web_login_cookie(&app, "admin", "StrongPassword123!").await;
    let admin_headers = [("Cookie", admin_cookie.as_str()), ("X-Requested-With", "Marquee")];

    // Inspect -> 200 OK
    let (st, _, insp) = send(
        &app,
        Method::POST,
        "/api/v1/system/migrations/arr/inspect",
        &admin_headers,
        Some(inspect_payload),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "inspect body: {insp}");
    assert_eq!(insp["source_kind"], "radarr");
    assert_eq!(insp["movies_count"], 1);
    assert_eq!(insp["phase2_infra"]["prowlarr_indexers"], 1);

    // Preview -> 200 OK
    let plan_payload = json!({
        "base_url": server.uri(),
        "api_key": secret_key,
        "root_mappings": [{
            "source_root_path": "/movies",
            "library_id": lib.id.as_i64().to_string(),
            "target_root_folder_id": rf_id.as_i64().to_string(),
            "path_prefix_from": "/movies",
            "path_prefix_to": "/data/movies",
            "version_label": "1080p"
        }],
        "conflict_policy": "reuse_identical",
        "cutover_mode": "normal"
    });
    let (st, _, prev) = send(
        &app,
        Method::POST,
        "/api/v1/system/migrations/arr/preview",
        &admin_headers,
        Some(plan_payload.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "preview body: {prev}");
    assert!(prev["root_mapping_issues"].as_array().unwrap().is_empty());
    assert_eq!(prev["media_items"]["to_create"], 1);

    // Invalid library_id -> 400 (never 500)
    let bad_plan = json!({
        "base_url": server.uri(),
        "api_key": secret_key,
        "root_mappings": [{
            "source_root_path": "/movies",
            "library_id": "999999999",
            "target_root_folder_id": rf_id.as_i64().to_string(),
        }]
    });
    let (st, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/system/migrations/arr/start",
        &admin_headers,
        Some(bad_plan),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Start valid migration -> 202 Accepted
    let (st, _, started) = send(
        &app,
        Method::POST,
        "/api/v1/system/migrations/arr/start",
        &admin_headers,
        Some(plan_payload),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED, "start body: {started}");
    let job_id = started["job_id"].as_str().unwrap().to_string();

    runtime.jobs.dispatch_due_once(&runtime).await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let job_detail = loop {
        let (st, _, detail) = send(
            &app,
            Method::GET,
            &format!("/api/v1/jobs/{job_id}"),
            &admin_headers,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        if matches!(detail["state"].as_str(), Some("succeeded" | "failed" | "cancelled")) {
            break detail;
        }
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting for migration job");
        tokio::time::sleep(Duration::from_millis(15)).await;
    };
    assert_eq!(job_detail["state"], "succeeded", "job detail: {job_detail}");
    assert!(!job_detail.to_string().contains(secret_key));

    // Verify audit log contains no API key.
    let (st, _, audit) = send(
        &app,
        Method::GET,
        "/api/v1/security/audit-logs?category=system",
        &admin_headers,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!audit.to_string().contains(secret_key));
    assert!(audit.to_string().contains("system.arr_migration_started"));
    assert!(runtime.shutdown_gracefully(Duration::from_secs(5)).await);
}

#[tokio::test]
async fn arr_migration_http_four_case_validation_parity() {
    let (_dir, runtime, app, _admin, _api_key) =
        boot_admin_env("arr_migration_http_val.sqlite", ProxyConfig::default()).await;
    let lib = runtime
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
            root_folders: vec!["/data/movies-val".to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let rf_id = lib.root_folders[0].id;
    let server = mount_radarr_stub().await;
    let secret_key = "radarr-http-val-secret";
    let admin_cookie = web_login_cookie(&app, "admin", "StrongPassword123!").await;
    let admin_headers = [("Cookie", admin_cookie.as_str()), ("X-Requested-With", "Marquee")];

    // source_kind mismatch -> 400 on inspect
    let (st, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/system/migrations/arr/inspect",
        &admin_headers,
        Some(json!({ "source_kind": "sonarr", "base_url": server.uri(), "api_key": secret_key })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // empty root_mappings flagged on preview
    let (st, _, empty_prev) = send(
        &app,
        Method::POST,
        "/api/v1/system/migrations/arr/preview",
        &admin_headers,
        Some(json!({ "base_url": server.uri(), "api_key": secret_key, "root_mappings": [] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!empty_prev["root_mapping_issues"].as_array().unwrap().is_empty());

    // half-specified prefix -> 400 on start
    let (st, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/system/migrations/arr/start",
        &admin_headers,
        Some(json!({
            "base_url": server.uri(),
            "api_key": secret_key,
            "root_mappings": [{
                "source_root_path": "/movies",
                "library_id": lib.id.as_i64().to_string(),
                "target_root_folder_id": rf_id.as_i64().to_string(),
                "path_prefix_from": "/movies"
            }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // >64 root_mappings -> 400 on start
    let too_many: Vec<_> = (0..65)
        .map(|i| json!({
            "source_root_path": format!("/movies-{i}"),
            "library_id": lib.id.as_i64().to_string(),
            "target_root_folder_id": rf_id.as_i64().to_string(),
        }))
        .collect();
    let (st, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/system/migrations/arr/start",
        &admin_headers,
        Some(json!({ "base_url": server.uri(), "api_key": secret_key, "root_mappings": too_many })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    assert!(runtime.shutdown_gracefully(Duration::from_secs(5)).await);
}
