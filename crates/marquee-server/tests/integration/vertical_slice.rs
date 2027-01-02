use std::sync::Arc;
use std::time::Duration;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
};
use http_body_util::BodyExt;
use serde_json::json;
use tempfile::TempDir;
use tower::ServiceExt;

use marquee_core::AppRuntime;
use marquee_server::ProxyConfig;

use crate::common::{boot_test_env, send};

async fn test_env() -> (TempDir, Arc<AppRuntime>, axum::Router) {
    boot_test_env("vertical_slice.sqlite").await
}

#[tokio::test]
async fn vertical_slice_auth_csrf_tags_libraries_and_jobs() {
    let (_dir, runtime, app) = test_env().await;

    // 1. Unauthenticated checks
    let (status, _, auth_status) =
        send(&app, Method::GET, "/api/v1/auth/status", &[], None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(auth_status["initialized"], false);

    let (status, _, _) = send(&app, Method::GET, "/api/v1/libraries", &[], None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // 2. CSRF guard rejects POST without X-Requested-With: Marquee
    let (status, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/auth/setup",
        &[],
        Some(json!({ "username": "admin", "password": "password123" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // 3. Initial setup succeeds + sets HttpOnly session cookie; second setup conflicts
    let (status, cookie, setup_body) = send(
        &app,
        Method::POST,
        "/api/v1/auth/setup",
        &[("X-Requested-With", "Marquee")],
        Some(json!({ "username": "admin", "password": "password123" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(setup_body["username"], "admin");
    let cookie = cookie.expect("session cookie returned");

    let (status, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/auth/setup",
        &[("X-Requested-With", "Marquee")],
        Some(json!({ "username": "admin2", "password": "password123" })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // 4. Cookie-authenticated /me and API key creation (API key bypasses CSRF header)
    let (status, _, me_body) = send(
        &app,
        Method::GET,
        "/api/v1/auth/me",
        &[("Cookie", &cookie)],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(me_body["username"], "admin");

    let (status, _, key_body) = send(
        &app,
        Method::POST,
        "/api/v1/security/api-keys",
        &[("Cookie", &cookie), ("X-Requested-With", "Marquee")],
        Some(json!({ "name": "ci-key" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let raw_key = key_body["raw_key"].as_str().unwrap().to_string();

    // 5. Create tag -> attach to library -> 1-row rename -> verify library reflects new tag
    let (status, _, tag_body) = send(
        &app,
        Method::POST,
        "/api/v1/tags",
        &[("X-Api-Key", &raw_key)],
        Some(json!({ "name": "Anime-4K" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let tag_id = tag_body["id"].as_str().unwrap().to_string();
    assert_eq!(tag_body["name"], "anime-4k");

    let (status, _, lib_body) = send(
        &app,
        Method::POST,
        "/api/v1/libraries",
        &[("X-Api-Key", &raw_key)],
        Some(json!({
            "name": "4K Movies",
            "media_type": "movie",
            "root_folders": ["/media/movies-4k"],
            "default_tag_ids": [tag_id],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let lib_id = lib_body["id"].as_str().unwrap().to_string();
    assert_eq!(lib_body["default_tags"][0]["name"], "anime-4k");

    // Rename tag in 1 row -> library reads renamed tag immediately
    let (status, _, _) = send(
        &app,
        Method::PATCH,
        &format!("/api/v1/tags/{tag_id}"),
        &[("X-Api-Key", &raw_key)],
        Some(json!({ "name": "uhd" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, lib_after_rename) = send(
        &app,
        Method::GET,
        &format!("/api/v1/libraries/{lib_id}"),
        &[("X-Api-Key", &raw_key)],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(lib_after_rename["default_tags"][0]["name"], "uhd");

    // Delete tag -> cascades cleanly from library
    let (status, _, _) = send(
        &app,
        Method::DELETE,
        &format!("/api/v1/tags/{tag_id}"),
        &[("X-Api-Key", &raw_key)],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // 6. Trigger library scan (202 Accepted) + verify deduplication
    let (status, _, scan1) = send(
        &app,
        Method::POST,
        &format!("/api/v1/libraries/{lib_id}/scan"),
        &[("X-Api-Key", &raw_key)],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(scan1["deduplicated"], false);

    let (status, _, scan2) = send(
        &app,
        Method::POST,
        &format!("/api/v1/libraries/{lib_id}/scan"),
        &[("X-Api-Key", &raw_key)],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(scan2["deduplicated"], true);
    assert_eq!(scan2["job_id"], scan1["job_id"]);

    // 7. Trigger schedule & dispatch workers -> verify completion
    let (status, _, scheds) = send(
        &app,
        Method::GET,
        "/api/v1/schedules",
        &[("X-Api-Key", &raw_key)],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(scheds.as_array().unwrap().len(), 27);

    let (status, _, sched_job) = send(
        &app,
        Method::POST,
        "/api/v1/schedules/session_cleanup/run",
        &[("X-Api-Key", &raw_key)],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let sched_job_id = sched_job["job_id"].as_str().unwrap().to_string();

    runtime.jobs.dispatch_due_once(&runtime).await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let job_detail = loop {
        let (status, _, detail) = send(
            &app,
            Method::GET,
            &format!("/api/v1/jobs/{sched_job_id}"),
            &[("X-Api-Key", &raw_key)],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        if matches!(
            detail["state"].as_str(),
            Some("succeeded" | "failed" | "cancelled")
        ) {
            break detail;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for job {sched_job_id} to reach terminal state (last state: {:?})",
            detail["state"]
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    assert!(runtime.shutdown_gracefully(Duration::from_secs(5)).await);
    assert_eq!(job_detail["state"], "succeeded");

    // 8. Full OpenAPI spec contains all Phase 1B endpoints + SSE + CookieAuth,
    //    while public runtime GET /api/v1/openapi.json serves only curated integration endpoints.
    let full_openapi = serde_json::to_value(marquee_server::openapi_document()).unwrap();
    for path in [
        "/api/v1/auth/status",
        "/api/v1/auth/setup",
        "/api/v1/auth/login",
        "/api/v1/auth/me",
        "/api/v1/events",
        "/api/v1/security/api-keys",
        "/api/v1/tags",
        "/api/v1/libraries",
        "/api/v1/libraries/{id}/scan",
        "/api/v1/jobs",
        "/api/v1/schedules",
    ] {
        assert!(
            full_openapi["paths"].get(path).is_some(),
            "Full OpenAPI spec missing path '{path}'"
        );
    }
    assert!(
        full_openapi["components"]["securitySchemes"]["CookieAuth"].is_object(),
        "Full OpenAPI spec must declare CookieAuth"
    );

    let (status, _, public_openapi) =
        send(&app, Method::GET, "/api/v1/openapi.json", &[], None).await;
    assert_eq!(status, StatusCode::OK);
    for path in [
        "/api/v1/events",
        "/api/v1/tags",
        "/api/v1/libraries",
        "/api/v1/libraries/{id}/scan",
        "/api/v1/jobs",
        "/api/v1/schedules",
    ] {
        assert!(
            public_openapi["paths"].get(path).is_some(),
            "Public OpenAPI spec missing curated path '{path}'"
        );
    }
    assert!(
        public_openapi["components"]["securitySchemes"]["CookieAuth"].is_null(),
        "Public OpenAPI spec must omit CookieAuth"
    );
    assert!(
        public_openapi["components"]["securitySchemes"]["ApiKeyAuth"].is_object(),
        "Public OpenAPI spec must declare ApiKeyAuth"
    );

    // 9. API keys (scoped or unrestricted) cannot manage API keys (session auth required)
    let (status, _, scoped_key_body) = send(
        &app,
        Method::POST,
        "/api/v1/security/api-keys",
        &[("Cookie", &cookie), ("X-Requested-With", "Marquee")],
        Some(json!({ "name": "readonly", "scopes": ["library.view"] })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let scoped_key = scoped_key_body["raw_key"].as_str().unwrap().to_string();

    let (status, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/security/api-keys",
        &[("X-Api-Key", &scoped_key)],
        Some(json!({ "name": "escalated", "scopes": null })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _, _) = send(
        &app,
        Method::GET,
        "/api/v1/security/api-keys",
        &[("X-Api-Key", &raw_key)],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // 10. Unknown POST outside /api/v1 returns 404 (not 403 from leaked CSRF fallback)
    let (status, _, _) = send(&app, Method::POST, "/nonexistent-route", &[], None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn server_rate_limit_proxy_headers_sse_shutdown_and_double_option() {
    use axum::http::HeaderMap;
    use marquee_server::proxy::RequestContext;
    use std::net::{IpAddr, Ipv4Addr};

    let (_dir, runtime, app) = test_env().await;

    // 1. Setup + verify login rate limiting trips 429 after burst
    let (status, cookie, _) = send(
        &app,
        Method::POST,
        "/api/v1/auth/setup",
        &[("X-Requested-With", "Marquee")],
        Some(json!({ "username": "admin", "password": "password123" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let cookie = cookie.unwrap();

    let burst = futures::future::join_all((0..15).map(|_| {
        let app = app.clone();
        async move {
            send(
                &app,
                Method::POST,
                "/api/v1/auth/login",
                &[("X-Requested-With", "Marquee")],
                Some(json!({ "username": "admin", "password": "wrong-password" })),
            )
            .await
            .0
        }
    }))
    .await;
    let saw_429 = burst.into_iter().any(|st| st == StatusCode::TOO_MANY_REQUESTS);
    assert!(saw_429, "login endpoint must enforce 429 rate limiting");

    // 2. Reverse-proxy multi-XFF + missing ConnectInfo safety
    let mut cfg = ProxyConfig::default();
    cfg.trusted_proxies = vec!["127.0.0.1/32".parse().unwrap()];
    let mut headers = HeaderMap::new();
    headers.append("x-forwarded-for", "1.2.3.4".parse().unwrap());
    headers.append("x-forwarded-for", "198.51.100.42".parse().unwrap());
    headers.append("x-forwarded-proto", "http, https".parse().unwrap());
    let ctx_trusted = RequestContext::from_headers_opt(
        &cfg,
        Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        &headers,
    );
    assert_eq!(
        ctx_trusted.client_ip,
        Some("198.51.100.42".parse::<IpAddr>().unwrap())
    );
    assert!(ctx_trusted.is_https);

    let ctx_missing_peer = RequestContext::from_headers_opt(&cfg, None, &headers);
    assert!(!ctx_missing_peer.is_trusted_proxy);
    assert!(!ctx_missing_peer.is_https);
    assert_eq!(ctx_missing_peer.client_ip, None);

    // 3. SSE connects with Cookie + X-Accel-Buffering: no, and terminates cleanly on shutdown
    let req = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/events")
        .header("Cookie", &cookie)
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        res.headers()
            .get("x-accel-buffering")
            .and_then(|v| v.to_str().ok()),
        Some("no")
    );
    runtime.shutdown.cancel();
    let drained = tokio::time::timeout(Duration::from_secs(2), res.into_body().collect())
        .await
        .expect("SSE stream must close immediately on shutdown cancellation");
    assert!(drained.is_ok());

    // 4. Double-option PATCH deserializes explicit null vs omitted field cleanly
    use marquee_server::routes::libraries::UpdateLibraryBody;
    let body_with_null: UpdateLibraryBody =
        serde_json::from_str(r#"{"default_quality_profile_id": null}"#).unwrap();
    assert_eq!(body_with_null.default_quality_profile_id, Some(None));
    assert_eq!(body_with_null.scan_quality_profile_id, None);
}

#[tokio::test]
async fn rbac_sse_arr_v3_and_openapi_id_hardening() {
    let (_dir, runtime, app) = test_env().await;

    // 1. Setup Admin and create minimally-scoped keys for RBAC/SSE boundary checks.
    let (status, cookie, _) = send(
        &app,
        Method::POST,
        "/api/v1/auth/setup",
        &[("X-Requested-With", "Marquee")],
        Some(json!({ "username": "admin", "password": "password123" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let cookie = cookie.unwrap();

    let create_key = async |name: &str, scopes: &[&str]| -> String {
        let (st, _, body) = send(
            &app,
            Method::POST,
            "/api/v1/security/api-keys",
            &[("Cookie", &cookie), ("X-Requested-With", "Marquee")],
            Some(json!({ "name": name, "scopes": scopes })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
        body["raw_key"].as_str().unwrap().to_string()
    };

    let manage_only_key = create_key("lib-manage-only", &["library.view", "library.manage"]).await;
    let delete_key = create_key("lib-delete", &["library.view", "library.manage", "library.delete"]).await;
    let sys_only_key = create_key("sys-only", &["system.settings"]).await;
    let viewer_only_key = create_key("viewer-only", &["library.view"]).await;

    // 2. Arr v3 /system/status rejects unauthenticated requests, accepts X-Api-Key & ?apikey=.
    let (st, _, _) = send(&app, Method::GET, "/api/v3/system/status", &[], None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, _, arr_status) = send(
        &app,
        Method::GET,
        "/sonarr/api/v3/system/status",
        &[("X-Api-Key", &viewer_only_key)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(arr_status["appName"], "Sonarr");
    let (st, _, _) = send(
        &app,
        Method::GET,
        &format!("/radarr/api/v3/system/status?apikey={viewer_only_key}"),
        &[],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 3. Attaching host `root_folders` requires `system.settings` in addition to `library.manage` (`F-04`),
    //    and deleting a library / root-folder strictly requires `library.delete`, not `library.manage`.
    let manage_with_settings_key = create_key(
        "lib-manage-settings",
        &["library.view", "library.manage", "system.settings"],
    )
    .await;
    let (st, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/libraries",
        &[("X-Api-Key", &manage_only_key)],
        Some(json!({
            "name": "Blocked Root Folder Movies",
            "media_type": "movie",
            "root_folders": ["/media/rbac1"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _, created_lib) = send(
        &app,
        Method::POST,
        "/api/v1/libraries",
        &[("X-Api-Key", &manage_with_settings_key)],
        Some(json!({
            "name": "RBAC Movies",
            "media_type": "movie",
            "root_folders": ["/media/rbac1"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let lib_id = created_lib["id"].as_str().unwrap().to_string();
    let rf_id = created_lib["root_folders"][0]["id"].as_str().unwrap().to_string();

    let (st, _, _) = send(
        &app,
        Method::DELETE,
        &format!("/api/v1/libraries/root-folders/{rf_id}"),
        &[("X-Api-Key", &manage_only_key)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _, _) = send(
        &app,
        Method::DELETE,
        &format!("/api/v1/libraries/{lib_id}"),
        &[("X-Api-Key", &manage_only_key)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _, _) = send(
        &app,
        Method::DELETE,
        &format!("/api/v1/libraries/root-folders/{rf_id}"),
        &[("X-Api-Key", &delete_key)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, _, _) = send(
        &app,
        Method::DELETE,
        &format!("/api/v1/libraries/{lib_id}"),
        &[("X-Api-Key", &delete_key)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // 4. system.settings-only key can cancel a system schedule job, and cannot cancel a library job.
    let (st, _, sched_job) = send(
        &app,
        Method::POST,
        "/api/v1/schedules/session_cleanup/run",
        &[("X-Api-Key", &sys_only_key)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let sys_job_id = sched_job["job_id"].as_str().unwrap().to_string();
    let (st, _, _) = send(
        &app,
        Method::POST,
        &format!("/api/v1/jobs/{sys_job_id}/cancel"),
        &[("X-Api-Key", &sys_only_key)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _, scan_job) = send(
        &app,
        Method::POST,
        "/api/v1/libraries/scan-all",
        &[("X-Api-Key", &manage_only_key)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let lib_job_id = scan_job["job_id"].as_str().unwrap().to_string();
    let (st, _, _) = send(
        &app,
        Method::POST,
        &format!("/api/v1/jobs/{lib_job_id}/cancel"),
        &[("X-Api-Key", &sys_only_key)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 5. OpenAPI path IDs emit schema type "string" across v1 endpoints.
    let full_openapi = serde_json::to_value(marquee_server::openapi_document()).unwrap();
    for (path, method) in [
        ("/api/v1/libraries/{id}", "get"),
        ("/api/v1/libraries/root-folders/{id}", "delete"),
        ("/api/v1/tags/{id}", "patch"),
        ("/api/v1/jobs/{id}", "get"),
        ("/api/v1/security/api-keys/{id}", "delete"),
    ] {
        let schema = &full_openapi["paths"][path][method]["parameters"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == "id")
            .unwrap()["schema"];
        let resolved_type = schema["type"].as_str().or_else(|| {
            schema["$ref"]
                .as_str()
                .and_then(|r| r.strip_prefix("#/components/schemas/"))
                .and_then(|name| full_openapi["components"]["schemas"][name]["type"].as_str())
        });
        assert_eq!(resolved_type, Some("string"), "{path} {method} id must resolve to string");
    }

    // 6. SSE filters out system/queue events for library.view-only keys and enforces per-user cap.
    use marquee_core::events::DomainEvent;
    use marquee_domain::{JobId, TrackedDownloadId};

    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/events")
                .header("X-Api-Key", &viewer_only_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    // Hold 15 more SSE responses so per-user cap (16) trips on the 17th while global cap (256) isn't reached.
    let mut held_streams = Vec::with_capacity(15);
    for _ in 0..15 {
        let extra = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/v1/events")
                    .header("X-Api-Key", &viewer_only_key)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(extra.status(), StatusCode::OK);
        held_streams.push(extra);
    }
    let throttled = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/events")
                .header("X-Api-Key", &viewer_only_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(throttled.status(), StatusCode::TOO_MANY_REQUESTS);
    drop(held_streams);

    let collect_handle = tokio::spawn(res.into_body().collect());
    tokio::time::sleep(Duration::from_millis(25)).await;

    runtime.events.publish(DomainEvent::JobFailed {
        job_id: JobId::new(100),
        kind: "config_backup".to_string(),
        error: "sensitive system error".to_string(),
    });
    runtime.events.publish(DomainEvent::DownloadFailed {
        tracked_download_id: TrackedDownloadId::new(1),
        media_item_id: None,
        title: "SecretRelease".to_string(),
        reason: "queue detail".to_string(),
    });
    runtime.events.publish(DomainEvent::JobStarted {
        job_id: JobId::new(101),
        kind: "library_scan".to_string(),
        library_id: None,
    });
    tokio::time::sleep(Duration::from_millis(25)).await;
    runtime.shutdown.cancel();

    let bytes = tokio::time::timeout(Duration::from_secs(2), collect_handle)
        .await
        .expect("SSE collector completes on shutdown")
        .unwrap()
        .unwrap()
        .to_bytes();
    let sse_text = String::from_utf8_lossy(&bytes);
    assert!(sse_text.contains("library_scan"));
    assert!(!sse_text.contains("config_backup"));
    assert!(!sse_text.contains("sensitive system error"));
    assert!(!sse_text.contains("SecretRelease"));
}
