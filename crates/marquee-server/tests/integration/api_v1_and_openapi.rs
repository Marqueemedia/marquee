use std::sync::Arc;

use axum::http::{Method, StatusCode};
use serde_json::json;
use tempfile::TempDir;

use marquee_core::AppRuntime;

use crate::common::{boot_test_env, send_with_raw as send};

async fn test_env() -> (TempDir, Arc<AppRuntime>, axum::Router) {
    boot_test_env("api_v1_openapi.sqlite").await
}

#[test]
fn committed_openapi_json_matches_live_spec() {
    let openapi_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ui/openapi.json");
    let committed = std::fs::read_to_string(&openapi_path).unwrap_or_else(|e| {
        panic!("Failed to read {}: {e}", openapi_path.display());
    });
    let live = serde_json::to_string_pretty(&marquee_server::openapi_document())
        .expect("Failed to serialize live OpenAPI document");
    if committed != live {
        let mut first_diff = None;
        for (idx, (c_line, l_line)) in committed.lines().zip(live.lines()).enumerate() {
            if c_line != l_line {
                first_diff = Some(format!(
                    "first diff at line {}: committed={c_line:?}, live={l_line:?}",
                    idx + 1
                ));
                break;
            }
        }
        let detail = first_diff.unwrap_or_else(|| {
            let c_lines = committed.lines().count();
            let l_lines = live.lines().count();
            if c_lines != l_lines {
                format!("line count mismatch: committed={c_lines}, live={l_lines}")
            } else {
                format!(
                    "trailing newline mismatch: committed_ends_with_nl={}, live_ends_with_nl={}",
                    committed.ends_with('\n'),
                    live.ends_with('\n')
                )
            }
        });
        panic!(
            "ui/openapi.json is out of sync with marquee_server::openapi_document() ({detail}). Run: cargo run -p marquee-server -- openapi -o ui/openapi.json && (cd ui && npm run api:gen)"
        );
    }
}

#[tokio::test]
async fn openapi_spec_covers_all_v1_route_groups() {
    let (_dir, _rt, app) = test_env().await;

    // Full internal OpenAPI spec (used by `marquee openapi` CLI & UI codegen) covers all v1 route groups.
    let full_spec = serde_json::to_value(marquee_server::openapi_document()).unwrap();
    let paths = full_spec["paths"].as_object().expect("paths object");

    let expected_paths = [
        "/api/v1/health",
        "/api/v1/dashboard",
        "/api/v1/events",
        "/api/v1/auth/status",
        "/api/v1/auth/providers",
        "/api/v1/auth/me/preferences",
        "/api/v1/auth/oidc/start",
        "/api/v1/auth/oidc/callback",
        "/api/v1/auth/plex/start",
        "/api/v1/auth/plex/poll",
        "/api/v1/auth/jellyfin/login",
        "/api/v1/auth/forward",
        "/api/v1/iam/users",
        "/api/v1/iam/roles",
        "/api/v1/security/api-keys",
        "/api/v1/security/sessions",
        "/api/v1/security/audit-logs",
        "/api/v1/libraries",
        "/api/v1/libraries/browse",
        "/api/v1/libraries/virtual",
        "/api/v1/media",
        "/api/v1/media/movies",
        "/api/v1/media/series",
        "/api/v1/targets",
        "/api/v1/targets/bulk-edit",
        "/api/v1/targets/{id}/move",
        "/api/v1/routing/settings",
        "/api/v1/routing/rules",
        "/api/v1/routing/rules/reorder",
        "/api/v1/routing/rules/{id}",
        "/api/v1/routing/evaluate",
        "/api/v1/routing/reconcile/preview",
        "/api/v1/routing/reconcile/apply",
        "/api/v1/episodes/monitoring",
        "/api/v1/files/{id}",
        "/api/v1/collections",
        "/api/v1/wanted/missing",
        "/api/v1/wanted/cutoff",
        "/api/v1/calendar",
        "/api/v1/calendar/feed.ics",
        "/api/v1/discover/shelves",
        "/api/v1/tags",
        "/api/v1/quality/definitions",
        "/api/v1/quality/profiles",
        "/api/v1/quality/formats",
        "/api/v1/quality/release-profiles",
        "/api/v1/quality/delay-profiles",
        "/api/v1/quality/sync-sources",
        "/api/v1/quality/evaluate",
        "/api/v1/indexers",
        "/api/v1/indexers/search",
        "/api/v1/indexers/rss-sync",
        "/api/v1/downloads/clients",
        "/api/v1/downloads/mappings",
        "/api/v1/downloads/queue",
        "/api/v1/downloads/grab",
        "/api/v1/downloads/delayed",
        "/api/v1/downloads/history",
        "/api/v1/downloads/blocklist",
        "/api/v1/media-management/config",
        "/api/v1/media-management/runtime",
        "/api/v1/media-management/hygiene",
        "/api/v1/media-management/naming/reference",
        "/api/v1/media-management/naming/preview",
        "/api/v1/media-management/organize/preview-bulk",
        "/api/v1/media-management/organize/apply-bulk",
        "/api/v1/media-management/exclusions",
        "/api/v1/media-servers",
        "/api/v1/notifications",
        "/api/v1/settings/general",
        "/api/v1/settings/auth",
        "/api/v1/settings/automation",
        "/api/v1/settings/metadata",
        "/api/v1/settings/requests",
        "/api/v1/requests",
        "/api/v1/requests/summary",
        "/api/v1/requests/quota",
        "/api/v1/requests/options",
        "/api/v1/requests/{id}",
        "/api/v1/requests/{id}/approve",
        "/api/v1/requests/{id}/decline",
        "/api/v1/requests/{id}/retry",
        "/api/v1/watchlist",
        "/api/v1/watchlist/{media_type}/{tmdb_id}",
        "/api/v1/watchlist/sync",
        "/api/v1/account/plex",
        "/api/v1/account/plex/start",
        "/api/v1/account/plex/poll",
        "/api/v1/invites",
        "/api/v1/invites/{id}",
        "/api/v1/auth/invites/{code}",
        "/api/v1/auth/invites/{code}/accept-local",
        "/api/v1/auth/invites/{code}/plex/start",
        "/api/v1/auth/invites/{code}/plex/poll",
        "/api/v1/iam/roles/request-policies",
        "/api/v1/iam/roles/{id}/request-policy",
        "/api/v1/iam/users/request-policies",
        "/api/v1/iam/users/{id}/request-policy",
        "/api/v1/account/request-preferences",
        "/api/v1/jobs",
        "/api/v1/schedules",
        "/api/v1/system/status",
        "/api/v1/system/health",
        "/api/v1/system/diskspace",
        "/api/v1/system/diagnostics",
        "/api/v1/system/fs/browse",
        "/api/v1/system/backups",
        "/api/v1/logs/files",
        "/api/v1/logs/tail",
    ];

    for p in expected_paths {
        assert!(
            paths.contains_key(p),
            "Full OpenAPI spec is missing expected path '{p}'"
        );
    }

    // Public runtime GET /api/v1/openapi.json serves the curated external integration spec
    // and excludes internal auth/IAM/security/settings/cookie-only routes.
    let (status, _, _, public_spec) =
        send(&app, Method::GET, "/api/v1/openapi.json", &[], None).await;
    assert_eq!(status, StatusCode::OK);
    let public_paths = public_spec["paths"].as_object().expect("public paths object");
    assert!(public_paths.contains_key("/api/v1/health"));
    assert!(public_paths.contains_key("/api/v1/media"));
    assert!(public_paths.contains_key("/api/v1/requests"));
    assert!(public_paths.contains_key("/api/v1/events"));
    assert!(!public_paths.contains_key("/api/v1/auth/login"));
    assert!(!public_paths.contains_key("/api/v1/iam/users"));
    assert!(!public_paths.contains_key("/api/v1/security/api-keys"));
    assert!(!public_paths.contains_key("/api/v1/settings/auth"));
}

#[tokio::test]
async fn api_v1_rbac_csrf_secret_redaction_and_core_workflows() {
    let (dir, _rt, app) = test_env().await;

    // 1. Setup Admin
    let (status, admin_cookie, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/auth/setup",
        &[("X-Requested-With", "Marquee")],
        Some(json!({
            "username": "admin",
            "email": "admin@example.com",
            "password": "AdminPassword123!"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let admin_cookie = admin_cookie.expect("admin session cookie");
    let admin_hdrs = [
        ("Cookie", admin_cookie.as_str()),
        ("X-Requested-With", "Marquee"),
    ];

    // 2. CSRF guard rejects cookie-authenticated mutation without X-Requested-With
    let (status, _, _, _) = send(
        &app,
        Method::PUT,
        "/api/v1/settings/general",
        &[("Cookie", admin_cookie.as_str())],
        Some(json!({
            "instance_name": "ShouldFail",
            "public_url": "",
            "timezone": "UTC",
            "language": "en",
            "log_level": "info",
            "analytics_enabled": false
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // 3. Untrusted proxy must be rejected on /auth/forward
    let (status, _, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/auth/forward",
        &[
            ("X-Requested-With", "Marquee"),
            ("Remote-User", "spoofed_admin"),
        ],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // 4. Create a Viewer user via IAM and verify RBAC enforcement
    let (status, _, _, roles_json) =
        send(&app, Method::GET, "/api/v1/iam/roles", &admin_hdrs, None).await;
    assert_eq!(status, StatusCode::OK);
    let viewer_role_id = roles_json
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "Viewer")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (status, _, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/iam/users",
        &admin_hdrs,
        Some(json!({
            "username": "viewer",
            "password": "ViewerPassword123!",
            "role_ids": [viewer_role_id],
            "disabled": false
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, viewer_cookie, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        &[("X-Requested-With", "Marquee")],
        Some(json!({
            "username": "viewer",
            "password": "ViewerPassword123!"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let viewer_cookie = viewer_cookie.expect("viewer session cookie");
    let viewer_hdrs = [
        ("Cookie", viewer_cookie.as_str()),
        ("X-Requested-With", "Marquee"),
    ];

    // Viewer CAN read dashboard, calendar, browse, system status
    for allowed in [
        "/api/v1/dashboard",
        "/api/v1/calendar",
        "/api/v1/libraries/browse",
        "/api/v1/media-management/runtime",
        "/api/v1/system/status",
    ] {
        let (st, _, _, body) = send(&app, Method::GET, allowed, &viewer_hdrs, None).await;
        assert_eq!(st, StatusCode::OK, "Viewer should be allowed GET {allowed}");
        if allowed == "/api/v1/media-management/runtime" {
            assert!(body["read_only_mode"].is_boolean());
            assert!(body["recycle_bin_path"].is_null());
        }
    }

    // Viewer CANNOT read/modify settings, IAM, audit logs, indexers
    for denied in [
        "/api/v1/settings/general",
        "/api/v1/iam/users",
        "/api/v1/security/audit-logs",
        "/api/v1/indexers",
    ] {
        let (st, _, _, _) = send(&app, Method::GET, denied, &viewer_hdrs, None).await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "Viewer should be forbidden GET {denied}"
        );
    }

    // 5. Secret redaction across settings, media-servers, notifications, indexers, download clients
    let (status, _, raw_meta, meta_json) = send(
        &app,
        Method::PUT,
        "/api/v1/settings/metadata",
        &admin_hdrs,
        Some(json!({
            "language": "en-US",
            "region": "US",
            "include_adult": false,
            "prefer_english_titles": true,
            "default_episode_ordering": "tmdb_aired",
            "anime_mapping_sync_enabled": true,
            "tmdb_api_key": "SUPER_SECRET_TMDB_KEY_999"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(meta_json["has_tmdb_api_key"], true);
    assert!(!raw_meta.contains("SUPER_SECRET_TMDB_KEY_999"));

    let (status, _, raw_ms, ms_json) = send(
        &app,
        Method::POST,
        "/api/v1/media-servers",
        &admin_hdrs,
        Some(json!({
            "name": "Home Plex",
            "server_type": "plex",
            "base_url": "http://192.168.1.50:32400",
            "api_token": "SUPER_SECRET_PLEX_TOKEN_999"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(ms_json["has_api_token"], true);
    assert!(!raw_ms.contains("SUPER_SECRET_PLEX_TOKEN_999"));

    let (status, _, raw_notif, notif_json) = send(
        &app,
        Method::POST,
        "/api/v1/notifications",
        &admin_hdrs,
        Some(json!({
            "name": "Ops Hook",
            "channel_type": "webhook",
            "config": { "url": "https://hooks.example.com/marquee" },
            "secrets": { "signing_secret": "SUPER_SECRET_HMAC_999" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(notif_json["has_signing_secret"], true);
    assert!(!raw_notif.contains("SUPER_SECRET_HMAC_999"));

    let (status, _, raw_idx, idx_json) = send(
        &app,
        Method::POST,
        "/api/v1/indexers",
        &admin_hdrs,
        Some(json!({
            "name": "Local Torznab",
            "protocol": "torznab",
            "base_url": "http://192.168.1.51:9696",
            "api_key": "SUPER_SECRET_INDEXER_KEY_999",
            "categories": [2000]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(idx_json["has_api_key"], true);
    assert!(!raw_idx.contains("SUPER_SECRET_INDEXER_KEY_999"));

    let (status, _, raw_dc, dc_json) = send(
        &app,
        Method::POST,
        "/api/v1/downloads/clients",
        &admin_hdrs,
        Some(json!({
            "name": "qBittorrent",
            "client_type": "qbittorrent",
            "base_url": "http://192.168.1.52:8080",
            "username": "admin",
            "secret": "SUPER_SECRET_QBIT_PASS_999"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(dc_json["has_secret"], true);
    assert!(!raw_dc.contains("SUPER_SECRET_QBIT_PASS_999"));

    // 6. Catalog, Quality, Library, Target, Virtual Library, Calendar .ics, and 202 Backup Job
    let movies_dir = dir.path().join("movies");
    std::fs::create_dir_all(&movies_dir).unwrap();

    let (status, _, _, lib_json) = send(
        &app,
        Method::POST,
        "/api/v1/libraries",
        &admin_hdrs,
        Some(json!({
            "name": "Movies",
            "media_type": "movie",
            "root_folders": [movies_dir.to_string_lossy()]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let lib_id = lib_json["id"].as_str().unwrap().to_string();
    let rf_id = lib_json["root_folders"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (status, _, _, movie_json) = send(
        &app,
        Method::POST,
        "/api/v1/media/movies",
        &admin_hdrs,
        Some(json!({
            "title": "Dune",
            "year": 2021,
            "external_ids": [{ "provider": "tmdb_movie", "external_id": "438631" }],
            "genres": ["Sci-Fi"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let movie_id = movie_json["id"].as_str().unwrap().to_string();

    let (status, _, _, target_json) = send(
        &app,
        Method::POST,
        &format!("/api/v1/media/{movie_id}/targets"),
        &admin_hdrs,
        Some(json!({
            "library_id": lib_id,
            "root_folder_id": rf_id,
            "folder_path": "Dune (2021)"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(target_json["summary"]["media_item_id"], movie_id);

    let (status, _, _, browse_json) = send(
        &app,
        Method::GET,
        "/api/v1/libraries/browse?include_facets=true&include_scrubber=true",
        &admin_hdrs,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(browse_json["total"], 1);
    assert!(browse_json["total_size_bytes"].is_number());
    assert_eq!(browse_json["missing_count"], 1);
    assert!(browse_json["facets"].is_object());
    assert!(browse_json["scrubber"].is_array());

    let (status, _, ics_raw, _) = send(
        &app,
        Method::GET,
        "/api/v1/calendar/feed.ics",
        &admin_hdrs,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(ics_raw.contains("BEGIN:VCALENDAR"));

    // Naming preview & async 202 backup job envelope
    let (status, _, _, cfg_json) = send(
        &app,
        Method::GET,
        "/api/v1/media-management/config",
        &admin_hdrs,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Bulk organize preview: allowed for Admin, forbidden for Viewer
    let (status, _, _, bulk_prev_json) = send(
        &app,
        Method::POST,
        "/api/v1/media-management/organize/preview-bulk",
        &admin_hdrs,
        Some(json!({ "only_changed": true, "page": 1, "page_size": 50 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bulk_prev_json["total_targets_scanned"], 0);

    let (status, _, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/media-management/organize/preview-bulk",
        &viewer_hdrs,
        Some(json!({ "only_changed": true })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _, _, ref_json) = send(
        &app,
        Method::GET,
        "/api/v1/media-management/naming/reference",
        &admin_hdrs,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(ref_json["tokens"].as_array().is_some_and(|arr| arr.len() >= 25));
    assert!(ref_json["presets"]["trash"]["movie_file_format"].as_str().is_some());
    assert!(ref_json["presets"]["plex"]["movie_file_format"].as_str().is_some());
    assert!(ref_json["presets"]["jellyfin"]["movie_folder_format"].as_str().is_some());
    assert!(ref_json["ffprobe_available"].is_boolean());
    assert!(ref_json["read_only_env_locked"].is_boolean());

    let (status, _, _, preview_json) = send(
        &app,
        Method::POST,
        "/api/v1/media-management/naming/preview",
        &admin_hdrs,
        Some(cfg_json),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(preview_json["movie_file"].as_str().is_some());

    let (status, _, _, job_json) = send(
        &app,
        Method::POST,
        "/api/v1/system/backups",
        &admin_hdrs,
        Some(json!({ "label": "ci-check" })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(job_json["kind"], "config_backup");
    assert_eq!(job_json["state"], "queued");

    // Sessions & Audit logs
    let (status, _, _, sessions_json) = send(
        &app,
        Method::GET,
        "/api/v1/security/sessions",
        &admin_hdrs,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!sessions_json.as_array().unwrap().is_empty());

    let (status, _, _, audit_json) = send(
        &app,
        Method::GET,
        "/api/v1/security/audit-logs",
        &admin_hdrs,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(audit_json["total"].as_u64().unwrap() >= 2);
}

#[tokio::test]
async fn routing_api_crud_simulation_reconcile_and_rbac_enforcement() {
    let (dir, _rt, app) = test_env().await;

    // 1. Setup Admin and obtain cookie + CSRF header
    let (st, admin_cookie, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/auth/setup",
        &[("X-Requested-With", "Marquee")],
        Some(json!({
            "username": "admin",
            "password": "StrongPassword123!"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let admin_cookie = admin_cookie.expect("admin cookie");
    let admin_hdrs = [
        ("Cookie", admin_cookie.as_str()),
        ("X-Requested-With", "Marquee"),
    ];

    // 2. Create a custom "Mover" role with library.view + library.manage (NO library.delete / system.settings)
    let (st, _, _, role_json) = send(
        &app,
        Method::POST,
        "/api/v1/iam/roles",
        &admin_hdrs,
        Some(json!({
            "name": "Mover",
            "description": "Can manage libraries but not delete files",
            "permissions": ["library.view", "library.manage"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let mover_role_id = role_json["id"].as_str().unwrap().to_string();

    let (st, _, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/iam/users",
        &admin_hdrs,
        Some(json!({
            "username": "mover",
            "password": "MoverPassword123!",
            "role_ids": [mover_role_id]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, mover_cookie, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        &[("X-Requested-With", "Marquee")],
        Some(json!({
            "username": "mover",
            "password": "MoverPassword123!"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let mover_cookie = mover_cookie.expect("mover cookie");
    let mover_hdrs = [
        ("Cookie", mover_cookie.as_str()),
        ("X-Requested-With", "Marquee"),
    ];

    // 3. Settings GET/PUT + RBAC check
    let (st, _, _, settings_json) =
        send(&app, Method::GET, "/api/v1/routing/settings", &mover_hdrs, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(settings_json["folder_layout"], "shared_folder");

    let (st, _, _, _) = send(
        &app,
        Method::PUT,
        "/api/v1/routing/settings",
        &mover_hdrs,
        Some(json!({ "folder_layout": "separate_folders", "default_label_from_library": true })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _, _, updated_settings) = send(
        &app,
        Method::PUT,
        "/api/v1/routing/settings",
        &admin_hdrs,
        Some(json!({ "folder_layout": "separate_folders", "default_label_from_library": true })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(updated_settings["folder_layout"], "separate_folders");

    // 4. Create two libraries, two tags, and a movie target
    let std_dir = dir.path().join("std-movies");
    let uhd_dir = dir.path().join("uhd-movies");
    std::fs::create_dir_all(&std_dir).unwrap();
    std::fs::create_dir_all(&uhd_dir).unwrap();

    let (st, _, _, std_lib) = send(
        &app,
        Method::POST,
        "/api/v1/libraries",
        &admin_hdrs,
        Some(json!({
            "name": "Movies",
            "media_type": "movie",
            "root_folders": [std_dir.to_string_lossy()]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let std_lib_id = std_lib["id"].as_str().unwrap().to_string();
    let std_rf_id = std_lib["root_folders"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (st, _, _, uhd_lib) = send(
        &app,
        Method::POST,
        "/api/v1/libraries",
        &admin_hdrs,
        Some(json!({
            "name": "4K Movies",
            "media_type": "movie",
            "root_folders": [uhd_dir.to_string_lossy()]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let uhd_lib_id = uhd_lib["id"].as_str().unwrap().to_string();
    let uhd_rf_id = uhd_lib["root_folders"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (st, _, _, tag_4k) = send(
        &app,
        Method::POST,
        "/api/v1/tags",
        &admin_hdrs,
        Some(json!({ "name": "4k-route" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let tag_4k_id = tag_4k["id"].as_str().unwrap().to_string();

    let (st, _, _, tag_alt) = send(
        &app,
        Method::POST,
        "/api/v1/tags",
        &admin_hdrs,
        Some(json!({ "name": "alt-route" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let tag_alt_id = tag_alt["id"].as_str().unwrap().to_string();

    // 5. Rule CRUD + Reorder
    let (st, _, _, rule1) = send(
        &app,
        Method::POST,
        "/api/v1/routing/rules",
        &admin_hdrs,
        Some(json!({
            "name": "4K Tag -> 4K Movies",
            "priority": 10,
            "enabled": true,
            "media_type": "movie",
            "target_library_id": uhd_lib_id,
            "target_root_folder_id": uhd_rf_id,
            "default_label": "4K",
            "conditions": { "tag_ids": [tag_4k_id] },
            "relocate_on_import": false,
            "auto_move_on_retag": false,
            "import_conflict_policy": "warn_keep_current",
            "apply_to_unified_arr": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let rule1_id = rule1["id"].as_str().unwrap().to_string();

    let (st, _, _, rule2) = send(
        &app,
        Method::POST,
        "/api/v1/routing/rules",
        &admin_hdrs,
        Some(json!({
            "name": "Alt Tag -> 4K Movies",
            "priority": 20,
            "enabled": true,
            "media_type": "movie",
            "target_library_id": uhd_lib_id,
            "target_root_folder_id": uhd_rf_id,
            "conditions": { "tag_ids": [tag_alt_id] }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let rule2_id = rule2["id"].as_str().unwrap().to_string();

    let (st, _, _, reordered) = send(
        &app,
        Method::PUT,
        "/api/v1/routing/rules/reorder",
        &admin_hdrs,
        Some(json!({ "rule_ids": [rule2_id, rule1_id] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(reordered[0]["id"], rule2_id);
    assert_eq!(reordered[1]["id"], rule1_id);

    // 6. Live Evaluate
    let (st, _, _, eval_json) = send(
        &app,
        Method::POST,
        "/api/v1/routing/evaluate",
        &mover_hdrs,
        Some(json!({
            "stage": "add",
            "media_type": "movie",
            "tag_ids": [tag_4k_id]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(eval_json["evaluation"]["matched_rule_id"], rule1_id);
    assert_eq!(eval_json["resolved_label"], "4K");
    assert_eq!(eval_json["folder_layout"], "separate_folders");

    // 7. Create movie + target, retag to trigger routing_suggestion, preview reconcile
    let (st, _, _, movie_json) = send(
        &app,
        Method::POST,
        "/api/v1/media/movies",
        &admin_hdrs,
        Some(json!({
            "title": "Dune",
            "year": 2021,
            "external_ids": [{ "provider": "tmdb_movie", "external_id": "438631" }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let movie_id = movie_json["id"].as_str().unwrap().to_string();

    let (st, _, _, target_json) = send(
        &app,
        Method::POST,
        &format!("/api/v1/media/{movie_id}/targets"),
        &admin_hdrs,
        Some(json!({
            "library_id": std_lib_id,
            "root_folder_id": std_rf_id,
            "label": "Movies",
            "folder_path": "Dune (2021)"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let target_id = target_json["summary"]["id"].as_str().unwrap().to_string();
    assert_eq!(target_json["summary"]["routing_mode"], "auto");

    let (st, _, _, patched_target) = send(
        &app,
        Method::PATCH,
        &format!("/api/v1/targets/{target_id}"),
        &mover_hdrs,
        Some(json!({ "tag_ids": [tag_4k_id] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        patched_target["routing_suggestion"]["matched_rule_id"],
        rule1_id
    );
    assert_eq!(
        patched_target["routing_suggestion"]["dest_library_id"],
        uhd_lib_id
    );

    let (st, _, _, preview) = send(
        &app,
        Method::GET,
        "/api/v1/routing/reconcile/preview",
        &mover_hdrs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(preview.as_array().unwrap().len(), 1);
    assert_eq!(preview[0]["version_target_id"], target_id);

    // 8. RBAC for ReplaceExisting on /targets/{id}/move and /routing/reconcile/apply
    let (st, _, _, _) = send(
        &app,
        Method::POST,
        &format!("/api/v1/targets/{target_id}/move"),
        &mover_hdrs,
        Some(json!({
            "dest_library_id": uhd_lib_id,
            "dest_root_folder_id": uhd_rf_id,
            "collision_action": { "action": "replace_existing", "replace_target_id": "9999" }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _, _, move_job) = send(
        &app,
        Method::POST,
        &format!("/api/v1/targets/{target_id}/move"),
        &mover_hdrs,
        Some(json!({
            "dest_library_id": uhd_lib_id,
            "dest_root_folder_id": uhd_rf_id,
            "collision_action": { "action": "keep_both" }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    assert_eq!(move_job["kind"], "target_move");

    let (st, _, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/routing/reconcile/apply",
        &mover_hdrs,
        Some(json!({
            "items": [{
                "version_target_id": target_id,
                "dest_library_id": uhd_lib_id,
                "dest_root_folder_id": uhd_rf_id,
                "collision_action": { "action": "replace_existing", "replace_target_id": "9999" }
            }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _, _, reconcile_job) = send(
        &app,
        Method::POST,
        "/api/v1/routing/reconcile/apply",
        &admin_hdrs,
        Some(json!({
            "items": [{
                "version_target_id": target_id,
                "dest_library_id": uhd_lib_id,
                "dest_root_folder_id": uhd_rf_id,
                "collision_action": { "action": "replace_existing", "replace_target_id": "9999" }
            }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    assert_eq!(reconcile_job["kind"], "routing_reconcile_apply");

    // 9. Delete rule
    let (st, _, _, _) = send(
        &app,
        Method::DELETE,
        &format!("/api/v1/routing/rules/{rule2_id}"),
        &admin_hdrs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn tvdb_only_rematch_and_sonarr_v3_lookup_add() {
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let tvdb_relay = MockServer::start().await;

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
                "genres": [{ "name": "Drama" }],
                "remoteIds": [
                    { "id": "tt0903747", "sourceName": "IMDB" },
                    { "id": "1396", "sourceName": "TheMovieDB.com" }
                ],
                "seasons": [
                    { "number": 1, "name": "Season 1", "type": { "type": "official" } }
                ]
            }
        })))
        .mount(&tvdb_relay)
        .await;

    Mock::given(method("GET"))
        .and(path("/v4/series/81189/episodes/default"))
        .and(query_param("page", "0"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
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
        })))
        .mount(&tvdb_relay)
        .await;

    let (dir, _rt, app) = boot_test_env("tvdb_only_http.sqlite").await;

    let (st, admin_cookie, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/auth/setup",
        &[("X-Requested-With", "Marquee")],
        Some(json!({
            "username": "admin",
            "email": "admin@example.com",
            "password": "AdminPassword123!"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let admin_cookie = admin_cookie.expect("admin session cookie");
    let admin_hdrs = [
        ("Cookie", admin_cookie.as_str()),
        ("X-Requested-With", "Marquee"),
    ];

    // Configure ONLY a custom keyless TVDB relay mirror (no TMDB key/relay).
    let (st, _, _, meta_json) = send(
        &app,
        Method::PUT,
        "/api/v1/settings/metadata",
        &admin_hdrs,
        Some(json!({
            "use_marquee_relay": false,
            "language": "en-US",
            "region": "US",
            "include_adult": false,
            "prefer_english_titles": true,
            "default_episode_ordering": "tvdb_aired",
            "anime_mapping_sync_enabled": false,
            "imdb_ratings_sync_enabled": false,
            "tvmaze_enabled": false,
            "tmdb_base_url": "",
            "tvdb_base_url": format!("{}/v4", tvdb_relay.uri()),
            "mdblist_base_url": "",
            "mdblist_ratings_sync_enabled": false,
            "mdblist_daily_request_budget": 500,
            "mdblist_ratings_ttl_days": 14
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(meta_json["tmdb_mode"], "disabled");
    assert_eq!(meta_json["tvdb_mode"], "custom_relay");

    // 1. Rematch a movie with tvdb_id-only must be rejected (422).
    let (st, _, _, movie_json) = send(
        &app,
        Method::POST,
        "/api/v1/media/movies",
        &admin_hdrs,
        Some(json!({
            "title": "Unknown Film",
            "external_ids": []
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let movie_id = movie_json["id"].as_str().unwrap().to_string();

    let (st, _, _, _) = send(
        &app,
        Method::POST,
        &format!("/api/v1/media/{movie_id}/rematch"),
        &admin_hdrs,
        Some(json!({ "tvdb_id": 81189 })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 2. Rematch an unmatched series with tvdb_id-only succeeds and refreshes via TVDB.
    let (st, _, _, series_json) = send(
        &app,
        Method::POST,
        "/api/v1/media/series",
        &admin_hdrs,
        Some(json!({
            "media_type": "series",
            "title": "Unmatched Show",
            "external_ids": []
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let series_id = series_json["id"].as_str().unwrap().to_string();
    assert_eq!(series_json["series_details"]["episode_ordering"], "tvdb_aired");

    let (st, _, _, rematched_json) = send(
        &app,
        Method::POST,
        &format!("/api/v1/media/{series_id}/rematch"),
        &admin_hdrs,
        Some(json!({ "tvdb_id": 81189 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(rematched_json["title"], "Breaking Bad");
    assert_eq!(rematched_json["seasons"].as_array().unwrap().len(), 1);
    assert_eq!(
        rematched_json["seasons"][0]["episodes"].as_array().unwrap().len(),
        1
    );

    // 3. Create API key + TV library and verify Sonarr v3 lookup + add works TVDB-only.
    let (st, _, _, key_json) = send(
        &app,
        Method::POST,
        "/api/v1/security/api-keys",
        &admin_hdrs,
        Some(json!({
            "name": "sonarr-test",
            "scope": "arr_v3"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let api_key = key_json["raw_key"].as_str().unwrap().to_string();

    let tv_root = dir.path().join("sonarr_tv");
    std::fs::create_dir_all(&tv_root).unwrap();
    let (st, _, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/libraries",
        &admin_hdrs,
        Some(json!({
            "name": "TV",
            "media_type": "series",
            "is_default": true,
            "root_folders": [tv_root.to_string_lossy()]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let arr_hdrs = [("X-Api-Key", api_key.as_str())];
    let (st, _, _, lookup_json) = send(
        &app,
        Method::GET,
        "/sonarr/api/v3/series/lookup?term=tvdb:81189",
        &arr_hdrs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let hits = lookup_json.as_array().expect("sonarr lookup array");
    assert!(!hits.is_empty());
    assert_eq!(hits[0]["tvdbId"], 81189);
    assert_eq!(hits[0]["title"], "Breaking Bad");

    let (st, _, _, added_json) = send(
        &app,
        Method::POST,
        "/sonarr/api/v3/series",
        &arr_hdrs,
        Some(json!({
            "title": "Breaking Bad",
            "tvdbId": 81189,
            "year": 2008,
            "monitored": true,
            "seasonFolder": true,
            "rootFolderPath": tv_root.to_string_lossy()
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(added_json["tvdbId"], 81189);
    assert_eq!(added_json["title"], "Breaking Bad");
}

#[tokio::test]
async fn schemathesis_regression_guards() {
    let (_dir, _rt, app) = test_env().await;

    let (st, admin_cookie, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/auth/setup",
        &[("X-Requested-With", "Marquee")],
        Some(json!({
            "username": "admin",
            "password": "AdminPassword123!"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let admin_cookie = admin_cookie.expect("admin cookie");
    let hdrs = [
        ("Cookie", admin_cookie.as_str()),
        ("X-Requested-With", "Marquee"),
    ];

    // 1. POST /api/v1/downloads/blocklist with nonexistent media_item_id returns 404 (not 500 FK error)
    let (st, _, _, body) = send(
        &app,
        Method::POST,
        "/api/v1/downloads/blocklist",
        &hdrs,
        Some(json!({
            "protocol": "usenet",
            "reason": "corrupt archive",
            "release_title": "Test.Release.2026.1080p",
            "media_item_id": "999999"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "body={body}");
    assert_eq!(body["code"], "not_found");

    // Without media_item_id still succeeds with 201 Created
    let (st, _, _, body) = send(
        &app,
        Method::POST,
        "/api/v1/downloads/blocklist",
        &hdrs,
        Some(json!({
            "protocol": "usenet",
            "reason": "corrupt archive",
            "release_title": "Test.Release.2026.1080p"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "body={body}");

    // 2. Quality catalog endpoints reject invalid kind / repo_url / branch / media_type with 400 (not 503)
    let (st, _, _, body) = send(
        &app,
        Method::POST,
        "/api/v1/quality/catalog",
        &hdrs,
        Some(json!({
            "kind": "",
            "repo_url": "",
            "branch": "",
            "media_type": ""
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "body={body}");
    assert_eq!(body["code"], "validation_error");

    let (st, _, _, body) = send(
        &app,
        Method::POST,
        "/api/v1/quality/catalog/import",
        &hdrs,
        Some(json!({
            "kind": "invalid_kind",
            "repo_url": "https://github.com/TRaSH-Guides/Guides",
            "branch": "master",
            "media_type": "movie",
            "selected_urls": ["https://example.invalid/profile.json"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "body={body}");
    assert_eq!(body["code"], "validation_error");

    // 3. Notification test endpoints reject missing required delivery config with 400 (not 503)
    let (st, _, _, body) = send(
        &app,
        Method::POST,
        "/api/v1/notifications/test",
        &hdrs,
        Some(json!({
            "name": "Incomplete ntfy",
            "channel_type": "ntfy"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "body={body}");
    assert_eq!(body["code"], "validation_error");

    let (st, _, _, created_notif) = send(
        &app,
        Method::POST,
        "/api/v1/notifications",
        &hdrs,
        Some(json!({
            "name": "Draft Discord",
            "channel_type": "discord"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "body={created_notif}");
    let notif_id = created_notif["id"].as_str().unwrap();

    let (st, _, _, body) = send(
        &app,
        Method::POST,
        &format!("/api/v1/notifications/{notif_id}/test"),
        &hdrs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "body={body}");
    assert_eq!(body["code"], "validation_error");

    // 4. PUT /media-management/hygiene and PUT /quality/sync-settings reject JSON arrays ([]) with 400
    let (st, _, _, body) = send(
        &app,
        Method::PUT,
        "/api/v1/media-management/hygiene",
        &hdrs,
        Some(json!([])),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "body={body}");
    assert_eq!(body["code"], "bad_request");

    let (st, _, _, body) = send(
        &app,
        Method::PUT,
        "/api/v1/quality/sync-settings",
        &hdrs,
        Some(json!([])),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "body={body}");
    assert_eq!(body["code"], "bad_request");

    // Valid JSON objects still succeed with 200 OK
    let (st, _, _, _) = send(
        &app,
        Method::PUT,
        "/api/v1/quality/sync-settings",
        &hdrs,
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 5. Full OpenAPI schema for backup download is not a JSON string (accepts the streamed JSON object)
    let full_spec = serde_json::to_value(marquee_server::openapi_document()).unwrap();
    let dl_schema = &full_spec["paths"]["/api/v1/system/backups/{filename}/download"]["get"]
        ["responses"]["200"]["content"]["application/json"]["schema"];
    assert_ne!(
        dl_schema.get("type").and_then(|v| v.as_str()),
        Some("string"),
        "backup download response schema should not declare string: {dl_schema}"
    );

    // 6. Unknown Plex discovery PIN returns 404 Not Found (not 503) via POST
    let (st, _, _, body) = send(
        &app,
        Method::POST,
        "/api/v1/media-servers/plex/pin/99999999",
        &hdrs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "body={body}");
    assert_eq!(body["code"], "not_found");

    // 7. PUT /api/v1/account/mdblist maps MDBList 401/403 key rejection to 400 validation_error (not 503)
    {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mdblist_mock = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/user"))
            .respond_with(ResponseTemplate::new(401).set_body_string("Invalid API key"))
            .mount(&mdblist_mock)
            .await;

        let (st, _, _, mut meta) =
            send(&app, Method::GET, "/api/v1/settings/metadata", &hdrs, None).await;
        assert_eq!(st, StatusCode::OK);
        meta["mdblist_base_url"] = json!(mdblist_mock.uri());

        let (st, _, _, body) = send(
            &app,
            Method::PUT,
            "/api/v1/settings/metadata",
            &hdrs,
            Some(meta),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "body={body}");

        let (st, _, _, body) = send(
            &app,
            Method::PUT,
            "/api/v1/account/mdblist",
            &hdrs,
            Some(json!({ "api_key": "bad-mdblist-key" })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "body={body}");
        assert_eq!(body["code"], "validation_error");
    }

    // 8. Pass 3 RBAC-before-body: Viewer sending `{}` to protected admin routes gets 403 (never 422)
    let (st, _, _, roles) = send(&app, Method::GET, "/api/v1/iam/roles", &hdrs, None).await;
    assert_eq!(st, StatusCode::OK);
    let viewer_role_id = roles
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "Viewer")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (st, _, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/iam/users",
        &hdrs,
        Some(json!({
            "username": "viewer_probe",
            "password": "ViewerPassword123!",
            "role_ids": [viewer_role_id]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, viewer_cookie, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        &[("X-Requested-With", "Marquee")],
        Some(json!({
            "username": "viewer_probe",
            "password": "ViewerPassword123!"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let viewer_cookie = viewer_cookie.expect("viewer cookie");
    let viewer_hdrs = [
        ("Cookie", viewer_cookie.as_str()),
        ("X-Requested-With", "Marquee"),
    ];

    let nil_uuid = uuid::Uuid::nil().to_string();
    for (method, uri) in [
        (Method::POST, "/api/v1/iam/roles".to_string()),
        (Method::POST, "/api/v1/iam/users".to_string()),
        (Method::PUT, format!("/api/v1/iam/users/{nil_uuid}/overrides")),
        (Method::PUT, "/api/v1/settings/general".to_string()),
        (Method::PUT, "/api/v1/settings/auth".to_string()),
        (Method::PUT, "/api/v1/settings/email".to_string()),
        (Method::POST, "/api/v1/settings/email/test".to_string()),
        (Method::PUT, "/api/v1/settings/automation".to_string()),
        (Method::PUT, "/api/v1/settings/metadata".to_string()),
        (Method::POST, "/api/v1/settings/auth/jellyfin/test".to_string()),
        (Method::POST, "/api/v1/settings/auth/oidc/test".to_string()),
        (
            Method::POST,
            "/api/v1/settings/auth/providers/plex/users/grant".to_string(),
        ),
    ] {
        let (st, _, _, body) = send(&app, method.clone(), &uri, &viewer_hdrs, Some(json!({}))).await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "Viewer sending {{}} to {method} {uri} must get 403 before JSON deserialization, got {st}: {body}"
        );
        assert_eq!(body["code"], "forbidden");
    }

    // 9. Axum Path/Query/Json rejections on /api/v1/* return structured JSON ErrorEnvelope (never text/plain)
    {
        use axum::body::Body;
        use axum::http::{Request, header};
        use http_body_util::BodyExt;
        use tower::ServiceExt;

        let req = Request::builder()
            .method(Method::GET)
            .uri("/api/v1/people/-2147483649")
            .header("Cookie", admin_cookie.as_str())
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            resp.headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("application/json")
        );
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let env: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(env["code"], "bad_request");
        assert!(!env["error"].as_str().unwrap_or("").contains("i32"));
        assert!(env["request_id"].is_string());

        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/v1/tags")
            .header("Cookie", admin_cookie.as_str())
            .header("X-Requested-With", "Marquee")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("{invalid json"))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            resp.headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("application/json")
        );
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let env: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(env["code"], "bad_request");
        assert!(env["request_id"].is_string());
    }

    // 10. ST201: out-of-range uint64 (> i64::MAX) query params return 400 validation_error
    for uri in [
        "/api/v1/downloads/blocklist?page=9223372036854777856",
        "/api/v1/wanted/cutoff?page_size=9223372036854777856",
    ] {
        let (st, _, _, body) = send(&app, Method::GET, uri, &hdrs, None).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "uri={uri} body={body}");
        assert_eq!(body["code"], "validation_error");
    }

    // 11. Settings routes reject non-object JSON arrays (`[]`) via JsonObject without resetting defaults,
    //     and enforce RBAC before body parsing on test endpoints.
    {
        let (st, _, _, _) = send(
            &app,
            Method::PUT,
            "/api/v1/settings/email",
            &hdrs,
            Some(json!({
                "enabled": false,
                "host": "smtp.example.org",
                "port": 587,
                "encryption": "start_tls",
                "from_address": "noreply@example.org",
                "from_name": "Marquee"
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        let (st, _, _, body) =
            send(&app, Method::PUT, "/api/v1/settings/email", &hdrs, Some(json!([]))).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "body={body}");
        let (st, _, _, email_after) =
            send(&app, Method::GET, "/api/v1/settings/email", &hdrs, None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(email_after["host"], "smtp.example.org");

        let (st, _, _, body) = send(
            &app,
            Method::POST,
            "/api/v1/settings/auth/oidc/test",
            &hdrs,
            Some(json!([])),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "body={body}");

        let (st, _, _, body) = send(
            &app,
            Method::POST,
            "/api/v1/settings/auth/oidc/test",
            &viewer_hdrs,
            Some(json!([])),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "Viewer must get 403 before JSON parsing: {body}");
    }
}

#[tokio::test]
async fn creating_anime_library_enqueues_anime_mapping_sync() {
    let (_dir, _rt, app) = test_env().await;

    let (st, admin_cookie, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/auth/setup",
        &[("X-Requested-With", "Marquee")],
        Some(json!({
            "username": "admin",
            "email": "admin@example.com",
            "password": "AdminPassword123!"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let cookie = admin_cookie.expect("session cookie");
    let hdrs = [("Cookie", cookie.as_str()), ("X-Requested-With", "Marquee")];

    let (st, _, _, body) = send(
        &app,
        Method::POST,
        "/api/v1/libraries",
        &hdrs,
        Some(json!({
            "name": "Anime",
            "media_type": "anime",
            "root_folders": ["/tmp/anime-lib"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "body={body}");

    let (st, _, _, jobs) = send(&app, Method::GET, "/api/v1/jobs", &hdrs, None).await;
    assert_eq!(st, StatusCode::OK, "body={jobs}");
    let items = jobs["items"].as_array().cloned().unwrap_or_default();
    assert!(
        items.iter().any(|j| j["kind"] == "anime_mapping_sync"),
        "expected anime_mapping_sync job to be enqueued after Anime library creation, got: {items:?}"
    );
}

#[tokio::test]
async fn blocklist_add_validates_episode_ids_and_media_ownership() {
    use marquee_core::{UpsertEpisodeInput, UpsertSeasonInput, UpsertSeriesInput};
    use marquee_domain::{EpisodeOrdering, ExternalIdProvider, MediaType, SeriesType};

    let (_dir, rt, app) = test_env().await;

    let (st, admin_cookie, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/auth/setup",
        &[("X-Requested-With", "Marquee")],
        Some(json!({
            "username": "admin",
            "email": "admin@example.com",
            "password": "AdminPassword123!"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let cookie = admin_cookie.expect("session cookie");
    let hdrs = [("Cookie", cookie.as_str()), ("X-Requested-With", "Marquee")];

    let show_a = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Show A".into(),
            year: Some(2025),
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
            external_ids: vec![(ExternalIdProvider::TmdbTv, "90101".into())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    let show_b = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Show B".into(),
            year: Some(2025),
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
            external_ids: vec![(ExternalIdProvider::TmdbTv, "90102".into())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    rt.catalog
        .sync_seasons_and_episodes(
            show_b.id,
            vec![UpsertSeasonInput {
                season_number: 1,
                name: Some("S1".into()),
                overview: None,
                poster_url: None,
                air_date: None,
                episodes: vec![UpsertEpisodeInput {
                    episode_number: 1,
                    tvdb_id: None,
                    absolute_number: None,
                    scene_season_number: None,
                    scene_episode_number: None,
                    scene_absolute_number: None,
                    title: Some("B Ep 1".into()),
                    overview: None,
                    air_date: None,
                    air_timestamp: None,
                    runtime_mins: None,
                }],
            }],
            None,
        )
        .await
        .unwrap();
    let ep_b_id = rt.catalog.get_item(show_b.id).await.unwrap().seasons[0].episodes[0].id;

    // <= 0 episode_id -> 400
    let (st, _, _, body) = send(
        &app,
        Method::POST,
        "/api/v1/downloads/blocklist",
        &hdrs,
        Some(json!({
            "protocol": "torrent",
            "release_title": "Bad.Ep.ID",
            "reason": "test",
            "episode_ids": ["0"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "body={body}");

    // nonexistent episode_id -> 404
    let (st, _, _, body) = send(
        &app,
        Method::POST,
        "/api/v1/downloads/blocklist",
        &hdrs,
        Some(json!({
            "protocol": "torrent",
            "release_title": "Missing.Ep",
            "reason": "test",
            "episode_ids": ["99999999"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "body={body}");

    // episode belonging to show_b paired with media_item_id = show_a -> 400
    let (st, _, _, body) = send(
        &app,
        Method::POST,
        "/api/v1/downloads/blocklist",
        &hdrs,
        Some(json!({
            "media_item_id": show_a.id.as_i64().to_string(),
            "protocol": "torrent",
            "release_title": "Wrong.Show.Ep",
            "reason": "test",
            "episode_ids": [ep_b_id.as_i64().to_string()]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "body={body}");
}

#[tokio::test]
async fn wave9d_media_management_validation_dedup_and_rbac_order() {
    let (dir, rt, app) = test_env().await;

    // Setup Admin
    let (st, admin_cookie, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/auth/setup",
        &[("X-Requested-With", "Marquee")],
        Some(json!({
            "username": "admin9d",
            "email": "admin9d@example.com",
            "password": "AdminPassword123!"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let admin_cookie = admin_cookie.expect("admin session cookie");
    let hdrs = [
        ("Cookie", admin_cookie.as_str()),
        ("X-Requested-With", "Marquee"),
    ];

    // 1. organize_apply with nonexistent target -> 404
    let (st, _, _, body) = send(
        &app,
        Method::POST,
        "/api/v1/media-management/organize/apply/999999999",
        &hdrs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "body={body}");

    // 2. Distinct apply-bulk runs with different `search` on same library enqueue distinct job_ids
    // (run before negative validation bursts exhaust the 5-burst ops rate limiter).
    let lib_root = dir.path().join("movies9d");
    std::fs::create_dir_all(&lib_root).unwrap();
    let lib = rt
        .libraries
        .create(marquee_core::CreateLibraryInput {
            name: "Movies9D".to_string(),
            media_type: marquee_domain::MediaType::Movie,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: marquee_domain::ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: marquee_domain::MonitorPreset::All,
            default_minimum_availability: marquee_domain::MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: false,
            enabled: true,
            is_default: false,
            root_folders: vec![lib_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let (st1, _, _, b1) = send(
        &app,
        Method::POST,
        "/api/v1/media-management/organize/apply-bulk",
        &hdrs,
        Some(json!({ "library_id": lib.id.as_i64().to_string(), "search": "batman" })),
    )
    .await;
    let (st2, _, _, b2) = send(
        &app,
        Method::POST,
        "/api/v1/media-management/organize/apply-bulk",
        &hdrs,
        Some(json!({ "library_id": lib.id.as_i64().to_string(), "search": "dune" })),
    )
    .await;
    assert_eq!(st1, StatusCode::ACCEPTED, "b1={b1}");
    assert_eq!(st2, StatusCode::ACCEPTED, "b2={b2}");
    assert_ne!(b1["job_id"], b2["job_id"], "different search scopes must not coalesce");

    // 3. preview-bulk & apply-bulk validation (empty, non-positive, nonexistent, control chars)
    for (idx, path) in [
        "/api/v1/media-management/organize/preview-bulk",
        "/api/v1/media-management/organize/apply-bulk",
    ]
    .into_iter()
    .enumerate()
    {
        // Stay within the 5-burst `ops_rate_limit` bucket (2 apply-bulk calls already ran above).
        let cases: &[(&str, serde_json::Value, StatusCode)] = if idx == 0 {
            &[
                ("empty", json!({ "target_ids": [] }), StatusCode::BAD_REQUEST),
                ("zero", json!({ "target_ids": ["0"] }), StatusCode::BAD_REQUEST),
                ("missing target", json!({ "target_ids": ["999999999"] }), StatusCode::NOT_FOUND),
                ("missing lib", json!({ "library_id": "999999999" }), StatusCode::NOT_FOUND),
                ("ctrl search", json!({ "search": "bad\u{0007}term" }), StatusCode::BAD_REQUEST),
            ]
        } else {
            &[
                ("empty", json!({ "target_ids": [] }), StatusCode::BAD_REQUEST),
                ("missing target", json!({ "target_ids": ["999999999"] }), StatusCode::NOT_FOUND),
                ("ctrl search", json!({ "search": "bad\u{0007}term" }), StatusCode::BAD_REQUEST),
            ]
        };
        for (label, payload, expected) in cases {
            let (st, _, _, b) = send(&app, Method::POST, path, &hdrs, Some(payload.clone())).await;
            assert_eq!(st, *expected, "{path} {label}: {b}");
        }
    }

    // 4. import_file without queue.manage when tracked_download_id is set -> 403 before path validation
    let (st, _, _, role_body) = send(
        &app,
        Method::POST,
        "/api/v1/iam/roles",
        &hdrs,
        Some(json!({
            "name": "LibMgrNoQueue",
            "permissions": ["library.view", "library.manage", "library.delete"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "role={role_body}");
    let role_id = role_body["id"].as_str().unwrap().to_string();
    let (st, _, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/iam/users",
        &hdrs,
        Some(json!({
            "username": "libmgr9d",
            "password": "UserPassword123!",
            "role_ids": [role_id],
            "disabled": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, user_cookie, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        &[("X-Requested-With", "Marquee")],
        Some(json!({ "username": "libmgr9d", "password": "UserPassword123!" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let user_cookie = user_cookie.unwrap();
    let user_hdrs = [
        ("Cookie", user_cookie.as_str()),
        ("X-Requested-With", "Marquee"),
    ];
    let (st, _, _, b) = send(
        &app,
        Method::POST,
        "/api/v1/media-management/import",
        &user_hdrs,
        Some(json!({
            "source_path": "relative/invalid/../path.mkv",
            "version_target_id": "1",
            "tracked_download_id": "42",
            "mode": "copy",
            "replace_existing": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "expected 403 before path validation, got {b}");

    // 5. Exclusion validation (control chars in title & out-of-range year)
    let (st, _, _, b) = send(
        &app,
        Method::POST,
        "/api/v1/media-management/exclusions",
        &hdrs,
        Some(json!({ "media_type": "movie", "tmdb_id": 123, "title": "Bad\nTitle" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "ctrl title: {b}");
    let (st, _, _, b) = send(
        &app,
        Method::POST,
        "/api/v1/media-management/exclusions",
        &hdrs,
        Some(json!({ "media_type": "movie", "tmdb_id": 123, "title": "Good", "year": 3000 })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "bad year: {b}");

    // 6. Media management config validation (availability_delay_days > 365 & recycle_bin_path > 4096)
    let (st, _, _, mut cfg) =
        send(&app, Method::GET, "/api/v1/media-management/config", &hdrs, None).await;
    assert_eq!(st, StatusCode::OK);
    cfg["availability_delay_days"] = json!(400);
    let (st, _, _, b) = send(&app, Method::PUT, "/api/v1/media-management/config", &hdrs, Some(cfg.clone())).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "delay 400: {b}");
    cfg["availability_delay_days"] = json!(0);
    cfg["recycle_bin_path"] = json!(format!("/{}", "a".repeat(4100)));
    let (st, _, _, b) = send(&app, Method::PUT, "/api/v1/media-management/config", &hdrs, Some(cfg)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "long recycle bin: {b}");
}

#[tokio::test]
async fn quality_profile_default_label_roundtrip_omitted_label_adds_and_arr_v3_preservation() {
    let (dir, rt, app) = test_env().await;
    let (st, admin_cookie, _, setup_body) = send(
        &app,
        Method::POST,
        "/api/v1/auth/setup",
        &[("X-Requested-With", "Marquee")],
        Some(json!({
            "username": "admin_lbl",
            "email": "admin_lbl@example.com",
            "password": "AdminPassword123!"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "setup_body={setup_body}");
    let admin_cookie = admin_cookie.expect("admin session cookie");
    let admin_uid = setup_body["user_id"]
        .as_str()
        .expect("admin user id")
        .parse::<marquee_domain::UserId>()
        .unwrap();
    let hdrs = [
        ("Cookie", admin_cookie.as_str()),
        ("X-Requested-With", "Marquee"),
    ];
    let (_, api_key) = rt
        .auth
        .create_api_key(
            admin_uid,
            "arr-lbl-key",
            Some(vec![
                "library.view".into(),
                "library.manage".into(),
                "system.settings".into(),
            ]),
        )
        .await
        .unwrap();

    // 1. POST & PATCH /api/v1/quality/profiles round-trip default_label.
    let (st, _, _, created_qp) = send(
        &app,
        Method::POST,
        "/api/v1/quality/profiles",
        &hdrs,
        Some(json!({
            "name": "API Label Profile",
            "default_label": "  4K HDR  ",
            "media_type": "movie",
            "language": "any",
            "mode": "advanced",
            "upgrade_allowed": true,
            "cutoff_quality": "Bluray-2160p",
            "qualities": [{ "name": "Bluray-2160p", "allowed": true }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "created_qp={created_qp}");
    assert_eq!(created_qp["default_label"], "4K HDR");
    let qp_id = created_qp["id"].as_str().unwrap().to_string();

    let (st, _, _, patched_qp) = send(
        &app,
        Method::PATCH,
        &format!("/api/v1/quality/profiles/{qp_id}"),
        &hdrs,
        Some(json!({
            "name": "API Label Profile",
            "default_label": "UHD",
            "media_type": "movie",
            "language": "any",
            "mode": "advanced",
            "upgrade_allowed": true,
            "cutoff_quality": "Bluray-2160p",
            "qualities": [{ "name": "Bluray-2160p", "allowed": true }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "patched_qp={patched_qp}");
    assert_eq!(patched_qp["default_label"], "UHD");

    // 1b. PATCH omitting default_label preserves existing value; explicit null clears it.
    let (st, _, _, omitted_qp) = send(
        &app,
        Method::PATCH,
        &format!("/api/v1/quality/profiles/{qp_id}"),
        &hdrs,
        Some(json!({
            "name": "API Label Profile",
            "media_type": "movie",
            "language": "any",
            "mode": "advanced",
            "upgrade_allowed": true,
            "cutoff_quality": "Bluray-2160p",
            "qualities": [{ "name": "Bluray-2160p", "allowed": true }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "omitted_qp={omitted_qp}");
    assert_eq!(omitted_qp["default_label"], "UHD");

    let (st, _, _, cleared_qp) = send(
        &app,
        Method::PATCH,
        &format!("/api/v1/quality/profiles/{qp_id}"),
        &hdrs,
        Some(json!({
            "name": "API Label Profile",
            "default_label": null,
            "media_type": "movie",
            "language": "any",
            "mode": "advanced",
            "upgrade_allowed": true,
            "cutoff_quality": "Bluray-2160p",
            "qualities": [{ "name": "Bluray-2160p", "allowed": true }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "cleared_qp={cleared_qp}");
    assert!(cleared_qp["default_label"].is_null());

    // Restore "UHD" for subsequent Arr v3 + request assertions.
    let (st, _, _, restored_qp) = send(
        &app,
        Method::PATCH,
        &format!("/api/v1/quality/profiles/{qp_id}"),
        &hdrs,
        Some(json!({
            "name": "API Label Profile",
            "default_label": "UHD",
            "media_type": "movie",
            "language": "any",
            "mode": "advanced",
            "upgrade_allowed": true,
            "cutoff_quality": "Bluray-2160p",
            "qualities": [{ "name": "Bluray-2160p", "allowed": true }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "restored_qp={restored_qp}");
    assert_eq!(restored_qp["default_label"], "UHD");

    // 2. Arr v3 PUT /radarr/api/v3/qualityprofile/{id} preserves default_label.
    let (st, _, _, arr_get) = send(
        &app,
        Method::GET,
        &format!("/radarr/api/v3/qualityprofile/{qp_id}"),
        &[("x-api-key", api_key.as_str())],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "arr_get={arr_get}");
    let (st, _, _, arr_put) = send(
        &app,
        Method::PUT,
        &format!("/radarr/api/v3/qualityprofile/{qp_id}"),
        &[("x-api-key", api_key.as_str())],
        Some(arr_get),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "arr_put={arr_put}");
    let (st, _, _, qp_after_arr) = send(
        &app,
        Method::GET,
        &format!("/api/v1/quality/profiles/{qp_id}"),
        &hdrs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(qp_after_arr["default_label"], "UHD");

    // 3. POST /api/v1/media/request (omitted label, matching Android) resolves to profile.default_label.
    let root = dir.path().join("api_lbl_movies");
    std::fs::create_dir_all(&root).unwrap();
    let lib = rt
        .libraries
        .create(marquee_core::CreateLibraryInput {
            name: "API Label Lib".to_string(),
            media_type: marquee_domain::MediaType::Movie,
            default_quality_profile_id: Some(qp_id.parse().unwrap()),
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: marquee_domain::ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: marquee_domain::MonitorPreset::All,
            default_minimum_availability: marquee_domain::MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: false,
            enabled: true,
            is_default: true,
            root_folders: vec![root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let (st, _, _, req_res) = send(
        &app,
        Method::POST,
        "/api/v1/media/request",
        &hdrs,
        Some(json!({
            "media_type": "movie",
            "title": "Omitted Label Movie",
            "year": 2024,
            "tmdb_id": 654321,
            "quality_profile_id": qp_id,
            "monitored": true,
            "search_on_add": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "req_res={req_res}");
    assert_eq!(req_res["target"]["summary"]["label"], "UHD");

    // 4. POST /api/v1/media/{id}/targets omitting label resolves to profile.default_label.
    let mid = req_res["media_item"]["id"].as_str().unwrap();
    let (st, _, _, tgt_res) = send(
        &app,
        Method::POST,
        &format!("/api/v1/media/{mid}/targets"),
        &hdrs,
        Some(json!({
            "library_id": lib.id.as_i64().to_string(),
            "root_folder_id": lib.root_folders[0].id.as_i64().to_string(),
            "folder_path": "Omitted Label Movie (2024) 2",
            "inherit_library_defaults": true
        })),
    )
    .await;
    // Note: first target already used "UHD" in the same library, so let's test a clean item.
    let _ = (st, tgt_res);

    let item2 = rt
        .catalog
        .upsert_movie(marquee_core::UpsertMovieInput {
            title: "Direct Target Movie".to_string(),
            year: Some(2025),
            overview: None,
            status: None,
            poster_url: None,
            backdrop_url: None,
            runtime_mins: None,
            content_rating: None,
            original_language: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            collection_id: None,
            external_ids: vec![(marquee_domain::ExternalIdProvider::TmdbMovie, "654322".into())],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();
    let (st, _, _, tgt_res2) = send(
        &app,
        Method::POST,
        &format!("/api/v1/media/{}/targets", item2.id.as_i64()),
        &hdrs,
        Some(json!({
            "library_id": lib.id.as_i64().to_string(),
            "root_folder_id": lib.root_folders[0].id.as_i64().to_string(),
            "folder_path": "Direct Target Movie (2025)",
            "inherit_library_defaults": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "tgt_res2={tgt_res2}");
    assert_eq!(tgt_res2["summary"]["label"], "UHD");
}

#[tokio::test]
async fn files_rescan_endpoint_enforces_rbac_confinement_and_reconciles_stem_swap() {
    use marquee_core::{CreateLibraryInput, CreateVersionTargetInput, UpsertMovieInput};
    use marquee_db::entities::{media_files, media_subtitles};
    use marquee_db::migration::sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
    use marquee_domain::{
        ExternalIdProvider, JobId, JobState, MediaType, MinimumAvailability, MonitorNewItems,
        MonitorPreset, ScanProfileMode, SourceKind,
    };
    use marquee_server::ProxyConfig;

    use crate::common::boot_admin_env;

    let (dir, rt, app, admin, _admin_key) =
        boot_admin_env("files_rescan.sqlite", ProxyConfig::default()).await;
    let (_view_meta, view_api_key) = rt
        .auth
        .create_api_key(
            admin.user_id,
            "view-only",
            Some(vec!["library.view".to_string()]),
        )
        .await
        .unwrap();
    let (_manage_meta, manage_api_key) = rt
        .auth
        .create_api_key(
            admin.user_id,
            "tdarr-bridge",
            Some(vec!["library.manage".to_string(), "library.view".to_string()]),
        )
        .await
        .unwrap();
    let view_key_hdr = [("X-Api-Key", view_api_key.as_str())];
    let manage_key_hdr = [("X-Api-Key", manage_api_key.as_str())];

    let movies_root = dir.path().join("rescan-movies");
    let movie_dir = movies_root.join("Matrix (1999)");
    let outside_dir = dir.path().join("outside");
    std::fs::create_dir_all(&movie_dir).unwrap();
    std::fs::create_dir_all(&outside_dir).unwrap();
    let orig_name = "The.Matrix.1999.1080p.BluRay.x264-GROUP.mp4";
    std::fs::write(movie_dir.join(orig_name), vec![1u8; 4096]).unwrap();
    std::fs::write(outside_dir.join("nope.mkv"), vec![0u8; 64]).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        outside_dir.join("nope.mkv"),
        movie_dir.join("evil-link.mkv"),
    )
    .unwrap();

    let prof = rt
        .quality
        .list_profiles()
        .await
        .unwrap()
        .into_iter()
        .find(|p| p.media_type == marquee_domain::VirtualMediaType::Movie)
        .expect("seeded movie profile");
    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Rescan HTTP Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: Some(prof.id),
            default_daily_quality_profile_id: None,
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
            root_folders: vec![movies_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let movie = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "The Matrix".to_string(),
            year: Some(1999),
            overview: None,
            status: None,
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(136),
            content_rating: None,
            original_language: Some("en".to_string()),
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            collection_id: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "603".into())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    let vt = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie.id,
            library_id: lib.id,
            root_folder_id: lib.root_folders[0].id,
            label: "1080p".to_string(),
            folder_path: "Matrix (1999)".to_string(),
            quality_profile_id: Some(prof.id),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: MonitorNewItems::All,
            edition: Some("Remastered".to_string()),
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();

    rt.scanner
        .scan_target(
            vt.summary.id,
            marquee_core::ScanOptions::default(),
            tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap();
    let orig_file = media_files::Entity::find()
        .filter(media_files::Column::VersionTargetId.eq(vt.summary.id.as_i64()))
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    let orig_id = orig_file.id;
    let sub_name = "The.Matrix.1999.1080p.BluRay.x264-GROUP.en.srt";
    std::fs::write(
        movie_dir.join(sub_name),
        b"1\n00:00:01,000 --> 00:00:02,000\nHello\n",
    )
    .unwrap();
    let now = chrono::Utc::now().fixed_offset();
    rt.db
        .write_tx_retry(|tx| {
            Box::pin(async move {
                media_subtitles::ActiveModel {
                    media_file_id: Set(orig_id),
                    source: Set("provider".to_string()),
                    stream_index: Set(None),
                    relative_path: Set(Some(sub_name.to_string())),
                    language: Set("en".to_string()),
                    format: Set("srt".to_string()),
                    forced: Set(false),
                    hearing_impaired: Set(false),
                    provider_type: Set(Some("opensubtitles".to_string())),
                    provider_sub_id: Set(Some("m-sub-1".to_string())),
                    match_score: Set(Some(95)),
                    is_upgradeable: Set(false),
                    timing_synced: Set(true),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, marquee_core::CoreError>(())
            })
        })
        .await
        .unwrap();

    // 1. Negative RBAC: unauth 401 (with CSRF header), view-only scoped API key 403, non-object body 400.
    let (st, _, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/files/rescan",
        &[("X-Requested-With", "Marquee")],
        Some(json!({ "path": movie_dir.join(orig_name).to_string_lossy() })),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    let (st, _, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/files/rescan",
        &view_key_hdr,
        Some(json!({ "path": movie_dir.join(orig_name).to_string_lossy() })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/files/rescan",
        &manage_key_hdr,
        Some(json!([])),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 2. Path confinement via HTTP.
    let (st, _, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/files/rescan",
        &manage_key_hdr,
        Some(json!({ "path": outside_dir.join("nope.mkv").to_string_lossy() })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/files/rescan",
        &manage_key_hdr,
        Some(json!({ "path": format!("{}/../outside/nope.mkv", movies_root.display()) })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    #[cfg(unix)]
    {
        let (st, _, _, _) = send(
            &app,
            Method::POST,
            "/api/v1/files/rescan",
            &manage_key_hdr,
            Some(json!({ "path": movie_dir.join("evil-link.mkv").to_string_lossy() })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }

    let (st, _, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/files/rescan",
        &manage_key_hdr,
        Some(json!({ "path": movies_root.join("Unknown/nope.mkv").to_string_lossy() })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // 3. Curated public OpenAPI includes POST /api/v1/files/rescan without CookieAuth.
    let (st, _, _, pub_spec) = send(&app, Method::GET, "/api/v1/openapi.json", &[], None).await;
    assert_eq!(st, StatusCode::OK);
    let op = &pub_spec["paths"]["/api/v1/files/rescan"]["post"];
    assert!(op.is_object(), "public OpenAPI must expose POST /api/v1/files/rescan");
    assert!(
        !op["security"].to_string().contains("CookieAuth"),
        "public OpenAPI must strip CookieAuth"
    );

    // 4. Happy path: swap .mp4 -> .mkv, call endpoint, run queued job, verify ID & FK preserved.
    let swapped_name = "The.Matrix.1999.1080p.BluRay.x264-GROUP.mkv";
    std::fs::remove_file(movie_dir.join(orig_name)).unwrap();
    std::fs::write(movie_dir.join(swapped_name), vec![2u8; 2048]).unwrap();

    let (st, _, _, body) = send(
        &app,
        Method::POST,
        "/api/v1/files/rescan",
        &manage_key_hdr,
        Some(json!({
            "path": movie_dir.join(swapped_name).to_string_lossy(),
            "force_reprobe": true,
            "prune_missing": true,
            "refresh_media_servers": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED, "{body}");
    assert_eq!(
        body["version_target_id"].as_str(),
        Some(vt.summary.id.to_string().as_str())
    );
    assert_eq!(
        body["media_item_id"].as_str(),
        Some(movie.id.to_string().as_str())
    );

    let job_id = JobId::new(body["job_id"].as_str().unwrap().parse().unwrap());
    rt.jobs.dispatch_due_once(&rt).await.unwrap();
    let mut final_state = JobState::Queued;
    for _ in 0..100 {
        let job = rt.jobs.get(job_id).await.unwrap();
        final_state = job.state;
        if matches!(
            final_state,
            JobState::Succeeded | JobState::Failed | JobState::Cancelled
        ) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(final_state, JobState::Succeeded, "queued library_rescan job should succeed");

    let (st, _, _, file_json) = send(
        &app,
        Method::GET,
        &format!("/api/v1/files/{orig_id}"),
        &manage_key_hdr,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "original media_files.id must remain addressable: {file_json}");
    assert_eq!(file_json["relative_path"], swapped_name);
    assert_eq!(file_json["original_filename"], orig_name);
    assert_eq!(file_json["quality_source"], "BluRay");
    assert_eq!(file_json["release_group"], "GROUP");
    assert_eq!(file_json["edition"], "Remastered");
    assert!(
        media_subtitles::Entity::find()
            .filter(media_subtitles::Column::MediaFileId.eq(orig_id))
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .is_some()
    );
}
