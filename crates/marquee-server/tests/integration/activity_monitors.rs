//! End-to-end integration and RBAC tests for Tracearr + Tautulli activity monitors
//! (`/api/v1/activity-monitors*`, `/api/v1/activity/*`, and `handshake.activity_monitor_enabled`).

use axum::http::{Method, StatusCode};
use serde_json::json;
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use marquee_core::{AuditLogFilter, CreateUserInput};
use marquee_server::ProxyConfig;

use crate::common::{boot_admin_env, send_with_raw};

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

#[tokio::test]
async fn activity_monitors_crud_aggregation_terminate_ip_gating_and_rbac() {
    let tracearr = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/public/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "ok",
            "version": "3.5.0",
            "servers": [{ "id": "srv-1", "name": "Plex Main", "type": "plex", "online": true, "activeStreams": 1 }]
        })))
        .mount(&tracearr)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/public/streams"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{
                "id": "tr-1",
                "serverId": "srv-1",
                "serverName": "Plex Main",
                "username": "alice",
                "mediaTitle": "Dune",
                "mediaType": "movie",
                "durationMs": 9000000,
                "progressMs": 4500000,
                "state": "playing",
                "isTranscode": true,
                "videoDecision": "transcode",
                "bitrate": 8000
            }],
            "summary": { "total": 1, "transcodes": 1, "directStreams": 0, "directPlays": 0, "totalBitrate": 8000 }
        })))
        .mount(&tracearr)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/public/streams/tr-1/terminate"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true, "terminationLogId": "tl-1", "message": "Stopped"
        })))
        .mount(&tracearr)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/public/history"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{ "id": "h1", "mediaTitle": "Dune", "mediaType": "movie", "durationMs": 9000000, "watched": true, "user": { "username": "alice" } }],
            "meta": { "total": 1, "page": 1, "pageSize": 25 }
        })))
        .mount(&tracearr)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/public/stats"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "activeStreams": 1, "totalUsers": 3, "totalSessions": 12, "recentViolations": 1
        })))
        .mount(&tracearr)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/public/users"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{ "id": "u1", "username": "alice", "trustScore": 88, "totalViolations": 1, "sessionCount": 9 }],
            "meta": { "total": 1, "page": 1, "pageSize": 25 }
        })))
        .mount(&tracearr)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/public/violations"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{ "id": "v1", "severity": "high", "acknowledged": false, "createdAt": "2027-01-01T00:00:00Z", "rule": { "name": "Impossible Travel" } }],
            "meta": { "total": 1, "page": 1, "pageSize": 25 }
        })))
        .mount(&tracearr)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/images/p.jpg"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "image/jpeg")
                .set_body_bytes(b"\xff\xd8\xff\xe0".to_vec()),
        )
        .mount(&tracearr)
        .await;

    let tautulli = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2"))
        .and(body_string_contains("cmd=get_activity"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "response": {
                "result": "success",
                "data": {
                    "stream_count": 1,
                    "stream_count_direct_play": 1,
                    "stream_count_direct_stream": 0,
                    "stream_count_transcode": 0,
                    "total_bandwidth": 5000,
                    "lan_bandwidth": 5000,
                    "wan_bandwidth": 0,
                    "sessions": [{
                        "session_key": "9",
                        "user": "bob",
                        "title": "Severance",
                        "media_type": "episode",
                        "progress_percent": 30,
                        "transcode_decision": "direct play",
                        "bandwidth": 5000,
                        "ip_address": "10.0.0.42"
                    }]
                }
            }
        })))
        .mount(&tautulli)
        .await;

    let (_dir, runtime, app, admin, _api_key) =
        boot_admin_env("activity_monitors.sqlite", ProxyConfig::default()).await;
    let admin_cookie = web_login_cookie(&app, "admin", "StrongPassword123!").await;

    // 1. Handshake starts with activity_monitor_enabled = false.
    let (hs0_st, _, _, hs0) =
        send_with_raw(&app, Method::GET, "/api/v1/mobile/handshake", &[], None).await;
    assert_eq!(hs0_st, StatusCode::OK);
    assert_eq!(hs0["activity_monitor_enabled"], json!(false));

    // 2. Test unsaved Tracearr & create both Tracearr + Tautulli.
    let (test_st, _, _, test_body) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/activity-monitors/test",
        &[("cookie", &admin_cookie), ("x-requested-with", "Marquee")],
        Some(json!({
            "name": "Tracearr",
            "monitor_type": "tracearr",
            "base_url": tracearr.uri(),
            "api_token": "trr_tok_123"
        })),
    )
    .await;
    assert_eq!(test_st, StatusCode::OK, "test body: {test_body}");
    assert_eq!(test_body["server_version"], json!("3.5.0"));

    let (c1_st, _, _, c1) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/activity-monitors",
        &[("cookie", &admin_cookie), ("x-requested-with", "Marquee")],
        Some(json!({
            "name": "Main Tracearr",
            "monitor_type": "tracearr",
            "base_url": tracearr.uri(),
            "api_token": "trr_tok_123"
        })),
    )
    .await;
    assert_eq!(c1_st, StatusCode::CREATED, "create tracearr: {c1}");
    let tr_id = c1["id"].as_str().unwrap().to_string();
    assert_eq!(c1["has_api_token"], json!(true));
    assert!(c1.get("api_token").is_none());

    // Origin change without supplying a new API token must be rejected.
    let (bad_upd_st, _, _, _) = send_with_raw(
        &app,
        Method::PUT,
        &format!("/api/v1/activity-monitors/{tr_id}"),
        &[("cookie", &admin_cookie), ("x-requested-with", "Marquee")],
        Some(json!({
            "name": "Main Tracearr",
            "monitor_type": "tracearr",
            "base_url": "http://evil.example.com:3000"
        })),
    )
    .await;
    assert_eq!(bad_upd_st, StatusCode::BAD_REQUEST);

    let (c2_st, _, _, _) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/activity-monitors",
        &[("cookie", &admin_cookie), ("x-requested-with", "Marquee")],
        Some(json!({
            "name": "Main Tautulli",
            "monitor_type": "tautulli",
            "base_url": tautulli.uri(),
            "api_token": "tau_tok_456"
        })),
    )
    .await;
    assert_eq!(c2_st, StatusCode::CREATED);

    // 3. Handshake now reports activity_monitor_enabled = true.
    let (hs1_st, _, _, hs1) =
        send_with_raw(&app, Method::GET, "/api/v1/mobile/handshake", &[], None).await;
    assert_eq!(hs1_st, StatusCode::OK);
    assert_eq!(hs1["activity_monitor_enabled"], json!(true));

    // Create Viewer (no queue.view) and User (queue.view, no queue.manage).
    let roles = runtime.iam.list_roles().await.unwrap();
    let viewer_role = roles.iter().find(|r| r.name == "Viewer").unwrap().id;
    let user_role = roles.iter().find(|r| r.name == "User").unwrap().id;
    runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "viewer".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("ViewerPass123!".to_string())),
                role_ids: vec![viewer_role],
                disabled: false,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .unwrap();
    runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "member".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("MemberPass123!".to_string())),
                role_ids: vec![user_role],
                disabled: false,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .unwrap();
    let viewer_cookie = web_login_cookie(&app, "viewer", "ViewerPass123!").await;
    let member_cookie = web_login_cookie(&app, "member", "MemberPass123!").await;

    // 4. Negative RBAC checks.
    let (unauth_st, _, _, _) =
        send_with_raw(&app, Method::GET, "/api/v1/activity/status", &[], None).await;
    assert_eq!(unauth_st, StatusCode::UNAUTHORIZED);
    let (vw_st, _, _, _) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/activity/streams",
        &[("cookie", &viewer_cookie)],
        None,
    )
    .await;
    assert_eq!(vw_st, StatusCode::FORBIDDEN);
    let (mem_cfg_st, _, _, _) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/activity-monitors",
        &[("cookie", &member_cookie)],
        None,
    )
    .await;
    assert_eq!(mem_cfg_st, StatusCode::FORBIDDEN);
    let (mem_viol_st, _, _, _) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/activity/violations",
        &[("cookie", &member_cookie)],
        None,
    )
    .await;
    assert_eq!(mem_viol_st, StatusCode::FORBIDDEN);
    let (mem_term_st, _, _, _) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/activity/streams/terminate",
        &[("cookie", &member_cookie), ("x-requested-with", "Marquee")],
        Some(json!({ "monitor_id": tr_id, "stream_id": "tr-1" })),
    )
    .await;
    assert_eq!(mem_term_st, StatusCode::FORBIDDEN);

    // 5. Aggregated streams redact IP for `member` (queue.view only) and expose IP for `admin`.
    let (ms_st, _, _, ms_body) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/activity/streams",
        &[("cookie", &member_cookie)],
        None,
    )
    .await;
    assert_eq!(ms_st, StatusCode::OK);
    assert_eq!(ms_body["summary"]["total"], json!(2));
    assert_eq!(ms_body["summary"]["total_bandwidth_kbps"], json!(13000));
    let tau_stream_mem = ms_body["streams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["username"] == "bob")
        .unwrap();
    assert!(tau_stream_mem["ip_address"].is_null());

    let (as_st, _, _, as_body) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/activity/streams",
        &[("cookie", &admin_cookie)],
        None,
    )
    .await;
    assert_eq!(as_st, StatusCode::OK);
    let tau_stream_admin = as_body["streams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["username"] == "bob")
        .unwrap();
    assert_eq!(tau_stream_admin["ip_address"], json!("10.0.0.42"));

    // 6. Mobile mqd_ Bearer token can terminate stream + fetch proxied artwork; SSRF path rejected.
    let (login_st, _, _, login_body) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/auth/device/login",
        &[],
        Some(json!({
            "username": "admin",
            "password": "StrongPassword123!",
            "platform": "android",
            "device_name": "Pixel 9"
        })),
    )
    .await;
    assert_eq!(login_st, StatusCode::OK);
    let bearer = format!("Bearer {}", login_body["access_token"].as_str().unwrap());

    let (term_st, _, _, term_body) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/activity/streams/terminate",
        &[("authorization", &bearer), ("x-requested-with", "Marquee")],
        Some(json!({ "monitor_id": tr_id, "stream_id": "tr-1", "reason": "Restarting" })),
    )
    .await;
    assert_eq!(term_st, StatusCode::OK, "terminate body: {term_body}");
    assert_eq!(term_body["success"], json!(true));

    let audit = runtime
        .iam
        .list_audit_logs(AuditLogFilter {
            event_type: Some("activity.stream_terminated".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(audit.items.len(), 1);
    assert_eq!(audit.items[0].provider.as_deref(), Some("tracearr"));

    let (viol_st, _, _, viol_body) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/activity/violations",
        &[("authorization", &bearer)],
        None,
    )
    .await;
    assert_eq!(viol_st, StatusCode::OK);
    assert_eq!(viol_body["supported"], json!(true));

    let (bad_art_st, _, _, _) = send_with_raw(
        &app,
        Method::GET,
        &format!("/api/v1/activity/monitors/{tr_id}/artwork?path=http%3A%2F%2F169.254.169.254%2Fmeta"),
        &[("authorization", &bearer)],
        None,
    )
    .await;
    assert_eq!(bad_art_st, StatusCode::BAD_REQUEST);

    let (art_st, _, _, _) = send_with_raw(
        &app,
        Method::GET,
        &format!("/api/v1/activity/monitors/{tr_id}/artwork?path=%2Fapi%2Fv1%2Fimages%2Fp.jpg"),
        &[("authorization", &bearer)],
        None,
    )
    .await;
    assert_eq!(art_st, StatusCode::OK);

    // 7. History, stats, users, and status endpoints.
    let (h_st, _, _, h_body) = send_with_raw(
        &app,
        Method::GET,
        &format!("/api/v1/activity/history?monitor_id={tr_id}"),
        &[("authorization", &bearer)],
        None,
    )
    .await;
    assert_eq!(h_st, StatusCode::OK);
    assert_eq!(h_body["items"].as_array().unwrap().len(), 1);

    let (s_st, _, _, s_body) = send_with_raw(
        &app,
        Method::GET,
        &format!("/api/v1/activity/stats?monitor_id={tr_id}"),
        &[("authorization", &bearer)],
        None,
    )
    .await;
    assert_eq!(s_st, StatusCode::OK);
    assert_eq!(s_body["total_sessions"], json!(12));

    let (u_st, _, _, u_body) = send_with_raw(
        &app,
        Method::GET,
        &format!("/api/v1/activity/users?monitor_id={tr_id}"),
        &[("authorization", &bearer)],
        None,
    )
    .await;
    assert_eq!(u_st, StatusCode::OK);
    assert_eq!(u_body["items"][0]["trust_score"], json!(88));

    // 8. Delete monitor.
    let (del_st, _, _, _) = send_with_raw(
        &app,
        Method::DELETE,
        &format!("/api/v1/activity-monitors/{tr_id}"),
        &[("cookie", &admin_cookie), ("x-requested-with", "Marquee")],
        None,
    )
    .await;
    assert_eq!(del_st, StatusCode::NO_CONTENT);
}
