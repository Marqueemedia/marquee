//! End-to-end integration and RBAC tests for Tracearr + Tautulli activity monitors
//! (`/api/v1/activity-monitors*`, `/api/v1/activity/*`, and `handshake.activity_monitor_enabled`).

use axum::http::{Method, StatusCode};
use serde_json::json;
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use marquee_core::{AuditLogFilter, CreateUserInput};
use marquee_db::entities::{media_external_ids, media_items};
use marquee_db::migration::sea_orm::{self, Set};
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
            "summary": { "total": 1, "transcodes": 1, "directStreams": 0, "directPlays": 0, "totalBitrate": "8.0 Mbps" }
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
            "data": [
                { "id": "h1", "mediaTitle": "Dune", "mediaType": "movie", "durationMs": 9000000, "watched": true, "posterUrl": "/api/v1/images/p.jpg", "user": { "username": "alice" } },
                { "id": "h2", "mediaTitle": "Viewer Movie", "mediaType": "movie", "durationMs": 5400000, "watched": true, "posterUrl": "http://192.168.1.99:3000/secret", "user": { "username": "viewer" } }
            ],
            "meta": { "total": 2, "page": 1, "pageSize": 25 }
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
    Mock::given(method("GET"))
        .and(path("/api/v1/images/missing.jpg"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&tracearr)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/images/svg.svg"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "image/svg+xml")
                .set_body_string("<svg/>"),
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

    // Seed local library movie "Dune" with TMDB external ID to verify stream/history cross-linking.
    let seed_now = chrono::Utc::now().fixed_offset();
    let dune_media_id = runtime
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                let m = sea_orm::ActiveModelTrait::insert(
                    media_items::ActiveModel {
                        media_type: Set("movie".to_string()),
                        title: Set("Dune".to_string()),
                        sort_title: Set("dune".to_string()),
                        year: Set(Some(2021)),
                        status: Set("released".to_string()),
                        created_at: Set(seed_now),
                        updated_at: Set(seed_now),
                        ..Default::default()
                    },
                    tx,
                )
                .await?;
                sea_orm::ActiveModelTrait::insert(
                    media_external_ids::ActiveModel {
                        media_item_id: Set(m.id),
                        provider: Set("tmdb_movie".to_string()),
                        external_id: Set("438631".to_string()),
                        ..Default::default()
                    },
                    tx,
                )
                .await?;
                Ok::<i64, sea_orm::DbErr>(m.id)
            })
        })
        .await
        .unwrap();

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

    // Subpath change, TLS downgrade, and monitor_type switch without fresh token must be rejected.
    for payload in [
        json!({
            "name": "Main Tracearr",
            "monitor_type": "tracearr",
            "base_url": format!("{}/other", tracearr.uri())
        }),
        json!({
            "name": "Main Tracearr",
            "monitor_type": "tracearr",
            "base_url": tracearr.uri(),
            "allow_insecure_tls": true
        }),
        json!({
            "name": "Main Tracearr",
            "monitor_type": "tautulli",
            "base_url": tracearr.uri()
        }),
    ] {
        let (st, _, _, _) = send_with_raw(
            &app,
            Method::PUT,
            &format!("/api/v1/activity-monitors/{tr_id}"),
            &[("cookie", &admin_cookie), ("x-requested-with", "Marquee")],
            Some(payload.clone()),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "update payload should fail: {payload}");

        let mut test_payload = payload.clone();
        test_payload["id"] = json!(tr_id);
        let (tst, _, _, _) = send_with_raw(
            &app,
            Method::POST,
            "/api/v1/activity-monitors/test",
            &[("cookie", &admin_cookie), ("x-requested-with", "Marquee")],
            Some(test_payload),
        )
        .await;
        assert_eq!(tst, StatusCode::BAD_REQUEST, "test payload should fail: {payload}");
    }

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
    let viewer_created = runtime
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
    assert_eq!(tau_stream_admin["media_server_type"], json!("plex"));
    let tr_stream_admin = as_body["streams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["username"] == "alice")
        .unwrap();
    assert_eq!(tr_stream_admin["media_item_id"], json!(dune_media_id.to_string()));
    assert_eq!(tr_stream_admin["tmdb_id"], json!(438631));
    assert_eq!(tr_stream_admin["media_server_type"], json!("plex"));
    assert_eq!(tr_stream_admin["position_secs"], json!(4500));
    assert_eq!(tr_stream_admin["duration_secs"], json!(9000));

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
        &format!(
            "/api/v1/activity/monitors/{tr_id}/artwork?path=http%3A%2F%2F169.254.169.254%2Fmeta&sig=deadbeef"
        ),
        &[("authorization", &bearer)],
        None,
    )
    .await;
    assert_eq!(bad_art_st, StatusCode::BAD_REQUEST);

    for bad_path in ["%2F..%3Fx%3D1", "%2F%252e%252e%2Fsecret"] {
        let (st, _, _, _) = send_with_raw(
            &app,
            Method::GET,
            &format!("/api/v1/activity/monitors/{tr_id}/artwork?path={bad_path}&sig=deadbeef"),
            &[("authorization", &bearer)],
            None,
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "bad artwork path: {bad_path}");
    }

    let tr_mid = marquee_domain::ActivityMonitorId::new(tr_id.parse::<i64>().unwrap());
    let miss_sig = runtime
        .activity_monitors
        .sign_artwork_path(tr_mid, "/api/v1/images/missing.jpg");
    let svg_sig = runtime
        .activity_monitors
        .sign_artwork_path(tr_mid, "/api/v1/images/svg.svg");
    let ok_sig = runtime
        .activity_monitors
        .sign_artwork_path(tr_mid, "/api/v1/images/p.jpg");

    // Unsigned or tampered HMAC signature must be rejected with 403 Forbidden.
    let (tampered_st, _, _, _) = send_with_raw(
        &app,
        Method::GET,
        &format!(
            "/api/v1/activity/monitors/{tr_id}/artwork?path=%2Fapi%2Fv1%2Fimages%2Fp.jpg&sig=0000000000000000"
        ),
        &[("authorization", &bearer)],
        None,
    )
    .await;
    assert_eq!(tampered_st, StatusCode::FORBIDDEN);

    let (miss_art_st, _, _, _) = send_with_raw(
        &app,
        Method::GET,
        &format!(
            "/api/v1/activity/monitors/{tr_id}/artwork?path=%2Fapi%2Fv1%2Fimages%2Fmissing.jpg&sig={miss_sig}"
        ),
        &[("authorization", &bearer)],
        None,
    )
    .await;
    assert_eq!(miss_art_st, StatusCode::NOT_FOUND);

    let (svg_art_st, _, _, svg_art_body) = send_with_raw(
        &app,
        Method::GET,
        &format!(
            "/api/v1/activity/monitors/{tr_id}/artwork?path=%2Fapi%2Fv1%2Fimages%2Fsvg.svg&sig={svg_sig}"
        ),
        &[("authorization", &bearer)],
        None,
    )
    .await;
    assert_eq!(svg_art_st, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(svg_art_body["error"], json!("Failed to fetch monitor artwork"));

    // Invalid stream_id & overlong/control-char reason must return 400 (not 503).
    let (bad_sid_st, _, _, _) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/activity/streams/terminate",
        &[("authorization", &bearer), ("x-requested-with", "Marquee")],
        Some(json!({ "monitor_id": tr_id, "stream_id": "../bad" })),
    )
    .await;
    assert_eq!(bad_sid_st, StatusCode::BAD_REQUEST);

    let (bad_rsn_st, _, _, _) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/activity/streams/terminate",
        &[("authorization", &bearer), ("x-requested-with", "Marquee")],
        Some(json!({ "monitor_id": tr_id, "stream_id": "tr-1", "reason": "bad\nreason" })),
    )
    .await;
    assert_eq!(bad_rsn_st, StatusCode::BAD_REQUEST);

    let (long_rsn_st, _, _, _) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/activity/streams/terminate",
        &[("authorization", &bearer), ("x-requested-with", "Marquee")],
        Some(json!({ "monitor_id": tr_id, "stream_id": "tr-1", "reason": "a".repeat(501) })),
    )
    .await;
    assert_eq!(long_rsn_st, StatusCode::BAD_REQUEST);

    let (art_st, _, _, _) = send_with_raw(
        &app,
        Method::GET,
        &format!(
            "/api/v1/activity/monitors/{tr_id}/artwork?path=%2Fapi%2Fv1%2Fimages%2Fp.jpg&sig={ok_sig}"
        ),
        &[("authorization", &bearer)],
        None,
    )
    .await;
    assert_eq!(art_st, StatusCode::OK);

    // 7. History, mine=true scoping, summary, mobile/home integration, stats, users, and push category.
    let (h_st, _, _, h_body) = send_with_raw(
        &app,
        Method::GET,
        &format!("/api/v1/activity/history?monitor_id={tr_id}"),
        &[("authorization", &bearer)],
        None,
    )
    .await;
    assert_eq!(h_st, StatusCode::OK);
    assert_eq!(h_body["items"].as_array().unwrap().len(), 2);
    assert_eq!(h_body["has_more"], json!(false));
    assert_eq!(h_body["monitor_type"], json!("tracearr"));
    let h_dune = h_body["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|it| it["id"] == "h1")
        .unwrap();
    assert_eq!(h_dune["media_item_id"], json!(dune_media_id.to_string()));
    assert_eq!(h_dune["tmdb_id"], json!(438631));
    assert!(
        h_dune["poster_url"]
            .as_str()
            .unwrap()
            .starts_with(&format!("/api/v1/activity/monitors/{tr_id}/artwork?path="))
    );
    assert!(
        h_dune["poster_url"].as_str().unwrap().contains("&sig="),
        "emitted monitor artwork URL must include HMAC sig"
    );
    // Raw LAN URL on unmatched history entry must be dropped (never leaked to mobile).
    let h_viewer = h_body["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|it| it["id"] == "h2")
        .unwrap();
    assert!(h_viewer["poster_url"].is_null());

    // Viewer cannot read global history, but CAN read `?mine=true` (forged `?user=alice` ignored).
    let (vh_all_st, _, _, _) = send_with_raw(
        &app,
        Method::GET,
        &format!("/api/v1/activity/history?monitor_id={tr_id}"),
        &[("cookie", &viewer_cookie)],
        None,
    )
    .await;
    assert_eq!(vh_all_st, StatusCode::FORBIDDEN);
    // Local-only user without a linked plex/jellyfin/silo identity MUST fail closed (0 rows)
    // to prevent horizontal watch-history IDOR via self-chosen local usernames.
    let (vh_unlinked_st, _, _, vh_unlinked) = send_with_raw(
        &app,
        Method::GET,
        &format!("/api/v1/activity/history?monitor_id={tr_id}&mine=true&user=alice"),
        &[("cookie", &viewer_cookie)],
        None,
    )
    .await;
    assert_eq!(vh_unlinked_st, StatusCode::OK, "mine=true unlinked body: {vh_unlinked}");
    assert_eq!(vh_unlinked["items"].as_array().unwrap().len(), 0);

    // Once a verified media-server identity is linked, `?mine=true` returns that user's rows
    // (still ignoring any forged `?user=alice` query param).
    {
        use marquee_db::entities::user_identities;
        use sea_orm::{ActiveModelTrait, Set};
        let now_fx = chrono::Utc::now().fixed_offset();
        let viewer_uid = viewer_created.id.to_string();
        runtime
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    user_identities::ActiveModel {
                        user_id: Set(viewer_uid),
                        provider: Set("plex".to_string()),
                        provider_subject: Set("plex-sub-viewer".to_string()),
                        metadata_json: Set(Some(json!({ "username": "viewer" }).to_string())),
                        created_at: Set(now_fx),
                        updated_at: Set(now_fx),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    Ok::<_, sea_orm::DbErr>(())
                })
            })
            .await
            .unwrap();
    }
    let (vh_mine_st, _, _, vh_mine) = send_with_raw(
        &app,
        Method::GET,
        &format!("/api/v1/activity/history?monitor_id={tr_id}&mine=true&user=alice"),
        &[("cookie", &viewer_cookie)],
        None,
    )
    .await;
    assert_eq!(vh_mine_st, StatusCode::OK, "mine=true body: {vh_mine}");
    assert_eq!(vh_mine["items"].as_array().unwrap().len(), 1);
    assert_eq!(vh_mine["items"][0]["username"], json!("viewer"));

    // Summary gates recent_violations_count on queue.manage.
    let (sum_adm_st, _, _, sum_adm) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/activity/summary",
        &[("authorization", &bearer)],
        None,
    )
    .await;
    assert_eq!(sum_adm_st, StatusCode::OK);
    assert_eq!(sum_adm["enabled"], json!(true));
    assert_eq!(sum_adm["active_streams_count"], json!(2));
    assert_eq!(sum_adm["transcode_count"], json!(1));
    assert_eq!(sum_adm["recent_violations_count"], json!(1));

    let (sum_mem_st, _, _, sum_mem) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/activity/summary",
        &[("cookie", &member_cookie)],
        None,
    )
    .await;
    assert_eq!(sum_mem_st, StatusCode::OK);
    assert!(sum_mem["recent_violations_count"].is_null());

    // Mobile home folds cached active_streams_count / active_transcode_count for queue.view callers.
    let (mh_adm_st, _, _, mh_adm) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/mobile/home",
        &[("authorization", &bearer)],
        None,
    )
    .await;
    assert_eq!(mh_adm_st, StatusCode::OK);
    assert_eq!(mh_adm["admin_summary"]["active_streams_count"], json!(2));
    assert_eq!(mh_adm["admin_summary"]["active_transcode_count"], json!(1));

    let (mh_vw_st, _, _, mh_vw) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/mobile/home",
        &[("cookie", &viewer_cookie)],
        None,
    )
    .await;
    assert_eq!(mh_vw_st, StatusCode::OK);
    assert!(mh_vw["admin_summary"].is_null());

    // Push preferences exposes `activity_violation` category.
    let (prefs_st, _, _, prefs_body) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/mobile/preferences",
        &[("authorization", &bearer)],
        None,
    )
    .await;
    assert_eq!(prefs_st, StatusCode::OK);
    assert_eq!(prefs_body["categories"]["activity_violation"], json!(true));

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
    assert_eq!(s_body["recent_violations"], json!(1));

    let (sm_st, _, _, sm_body) = send_with_raw(
        &app,
        Method::GET,
        &format!("/api/v1/activity/stats?monitor_id={tr_id}"),
        &[("cookie", &member_cookie)],
        None,
    )
    .await;
    assert_eq!(sm_st, StatusCode::OK);
    assert!(sm_body["recent_violations"].is_null());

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
    assert_eq!(u_body["items"][0]["total_violations"], json!(1));

    let (um_st, _, _, um_body) = send_with_raw(
        &app,
        Method::GET,
        &format!("/api/v1/activity/users?monitor_id={tr_id}"),
        &[("cookie", &member_cookie)],
        None,
    )
    .await;
    assert_eq!(um_st, StatusCode::OK);
    assert!(um_body["items"][0]["trust_score"].is_null());
    assert!(um_body["items"][0]["total_violations"].is_null());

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
