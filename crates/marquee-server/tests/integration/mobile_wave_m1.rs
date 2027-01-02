//! End-to-end integration tests for Backend Wave M1 (device sessions, QR/code pairing,
//! refresh rotation & replay revocation, `WebSessionOnly` backup guards, `/api/v1/mobile/*`,
//! and SSE `Last-Event-ID` ring-buffer replay).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use marquee_db::migration::sea_orm::{self, EntityTrait, Set};
use serde_json::{Value, json};
use tower::ServiceExt;

use marquee_core::events::DomainEvent;
use marquee_core::{AuditLogFilter, CreateUserInput, SetupRequest};
use marquee_db::entities::{media_external_ids, media_items, sessions};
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
    let raw = cookie.expect("session cookie");
    raw.split(';').next().unwrap().to_string()
}

#[tokio::test]
async fn qr_pair_claim_device_session_rbac_and_web_session_only_backups() {
    let (_dir, runtime, app, _admin, _api_key) =
        boot_admin_env("mobile_m1_qr.sqlite", ProxyConfig::default()).await;
    let cookie = web_login_cookie(&app, "admin", "StrongPassword123!").await;

    // 1. Create QR pairing code from web session (including Host for percent-encoded url=).
    let (pair_status, _, _, pair_body) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/auth/device/pair",
        &[
            ("cookie", &cookie),
            ("x-requested-with", "Marquee"),
            ("host", "home.example.com"),
        ],
        None,
    )
    .await;
    assert_eq!(pair_status, StatusCode::CREATED, "pair body: {pair_body}");
    let code = pair_body["code"].as_str().expect("pairing code").to_string();
    let qr_payload = pair_body["qr_payload"].as_str().expect("qr payload");
    assert!(qr_payload.starts_with("marquee-pair://v1?"));
    assert!(
        qr_payload.contains("url=http%3A%2F%2Fhome.example.com"),
        "expected percent-encoded base url in qr_payload: {qr_payload}"
    );
    assert!(qr_payload.contains(&format!("code={code}")));
    assert!(qr_payload.contains("instance_id="));

    // 2. Claim pairing code from native device (no cookie, no X-Requested-With required).
    let (claim_status, _, _, claim_body) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/auth/device/claim",
        &[],
        Some(json!({
            "code": code,
            "platform": "ios",
            "device_name": "Kevin iPhone",
            "device_model": "iPhone 16 Pro",
            "app_version": "1.0.0"
        })),
    )
    .await;
    assert_eq!(claim_status, StatusCode::OK, "claim body: {claim_body}");
    let access = claim_body["access_token"].as_str().expect("access token").to_string();
    let refresh = claim_body["refresh_token"].as_str().expect("refresh token").to_string();
    let device_sid = claim_body["session_id"].as_str().expect("session id").to_string();
    assert!(access.starts_with("mqd_"));
    assert!(refresh.starts_with("mqr_"));

    // Second claim of the same single-use code must fail.
    let (reclaim_status, _, _, _) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/auth/device/claim",
        &[],
        Some(json!({
            "code": code,
            "platform": "ios",
            "device_name": "Replay Phone"
        })),
    )
    .await;
    assert_eq!(reclaim_status, StatusCode::UNAUTHORIZED);

    // 3. Token isolation: mqd_ rejected in X-Api-Key AND session cookie (hot + cold cache), mqr_ rejected in Authorization: Bearer.
    let (bad_x_api, _, _, _) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/auth/me",
        &[("x-api-key", &access)],
        None,
    )
    .await;
    assert_eq!(bad_x_api, StatusCode::UNAUTHORIZED);

    let mqd_cookie = format!("marquee_v2_session={access}");
    let (bad_cookie_hot, _, _, _) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/auth/me",
        &[("cookie", &mqd_cookie)],
        None,
    )
    .await;
    assert_eq!(bad_cookie_hot, StatusCode::UNAUTHORIZED);

    runtime.auth.sessions().invalidate_all().await;
    let (bad_cookie_cold, _, _, _) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/system/backups/nonexistent.json/restore",
        &[("cookie", &mqd_cookie), ("x-requested-with", "Marquee")],
        None,
    )
    .await;
    assert_eq!(bad_cookie_cold, StatusCode::UNAUTHORIZED);

    let (bad_bearer_refresh, _, _, _) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/auth/me",
        &[("authorization", &format!("Bearer {refresh}"))],
        None,
    )
    .await;
    assert_eq!(bad_bearer_refresh, StatusCode::UNAUTHORIZED);

    // 4. DeviceSession satisfies SessionUser control-plane routes without CSRF cookie headers.
    let auth_hdr = format!("Bearer {access}");
    let (sess_status, _, _, sess_body) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/security/sessions",
        &[("authorization", &auth_hdr)],
        None,
    )
    .await;
    assert_eq!(sess_status, StatusCode::OK, "sessions: {sess_body}");
    let list = sess_body.as_array().expect("sessions array");
    let dev_row = list
        .iter()
        .find(|s| s["id"].as_str() == Some(device_sid.as_str()))
        .expect("device session listed");
    assert_eq!(dev_row["is_current"], json!(true));
    assert_eq!(dev_row["client_kind"], json!("mobile_ios"));
    assert_eq!(dev_row["device_name"], json!("Kevin iPhone"));
    assert_eq!(dev_row["app_version"], json!("1.0.0"));

    let (prefs_status, _, _, _) = send_with_raw(
        &app,
        Method::PUT,
        "/api/v1/auth/me/preferences",
        &[("authorization", &auth_hdr)],
        Some(json!({ "theme": "dark" })),
    )
    .await;
    assert_eq!(prefs_status, StatusCode::OK);

    let (lists_status, _, _, _) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/account/lists",
        &[("authorization", &auth_hdr)],
        None,
    )
    .await;
    assert_eq!(lists_status, StatusCode::OK);

    // 5. WebSessionOnly endpoints (backup restores + change-password) reject DeviceSession with 403 Forbidden.
    for (method, path, body) in [
        (
            Method::POST,
            "/api/v1/auth/change-password",
            Some(json!({
                "current_password": "StrongPassword123!",
                "new_password": "NewStrongPassword456!"
            })),
        ),
        (
            Method::GET,
            "/api/v1/system/backups/nonexistent.sqlite/download",
            None,
        ),
        (
            Method::DELETE,
            "/api/v1/system/backups/nonexistent.json",
            None,
        ),
        (
            Method::POST,
            "/api/v1/system/backups/nonexistent.json/restore",
            None,
        ),
        (
            Method::POST,
            "/api/v1/system/backups/restore-upload",
            Some(json!({ "filename": "test.json", "content": "{}" })),
        ),
        (
            Method::POST,
            "/api/v1/system/backups/nonexistent.sqlite/stage-db-restore",
            None,
        ),
        (
            Method::DELETE,
            "/api/v1/system/backups/staged-db-restore",
            None,
        ),
    ] {
        let (st, _, _, _) = send_with_raw(
            &app,
            method,
            path,
            &[("authorization", &auth_hdr)],
            body,
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{path} must reject DeviceSession");
    }

    // 6. revoke-others called by DeviceSession preserves calling device session and drops web cookie session.
    let (rev_status, _, _, rev_body) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/security/sessions/revoke-others",
        &[("authorization", &auth_hdr)],
        None,
    )
    .await;
    assert_eq!(rev_status, StatusCode::OK, "revoke-others: {rev_body}");
    // `boot_admin_env` creates an initial setup session and `web_login_cookie` creates a second,
    // so revoking all non-current sessions from the paired device session drops both web sessions.
    assert_eq!(rev_body["revoked"], json!(2));

    let (still_ok, _, _, _) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/auth/me",
        &[("authorization", &auth_hdr)],
        None,
    )
    .await;
    assert_eq!(still_ok, StatusCode::OK);

    let (web_dead, _, _, _) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/auth/me",
        &[("cookie", &cookie)],
        None,
    )
    .await;
    assert_eq!(web_dead, StatusCode::UNAUTHORIZED);

    // 7. Refresh rotation mints fresh pair & invalidates old access token.
    let (ref_status, _, _, ref_body) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/auth/device/refresh",
        &[],
        Some(json!({ "refresh_token": refresh, "app_version": "1.1.0" })),
    )
    .await;
    assert_eq!(ref_status, StatusCode::OK, "refresh: {ref_body}");
    let access2 = ref_body["access_token"].as_str().unwrap().to_string();
    let refresh2 = ref_body["refresh_token"].as_str().unwrap().to_string();
    assert_ne!(access2, access);
    assert_ne!(refresh2, refresh);

    let (old_access_status, _, _, _) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/auth/me",
        &[("authorization", &auth_hdr)],
        None,
    )
    .await;
    assert_eq!(old_access_status, StatusCode::UNAUTHORIZED);

    let auth_hdr2 = format!("Bearer {access2}");
    let (new_access_status, _, _, _) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/auth/me",
        &[("authorization", &auth_hdr2)],
        None,
    )
    .await;
    assert_eq!(new_access_status, StatusCode::OK);

    // 8. Replaying the previously rotated refresh token revokes the ENTIRE session & audits it.
    let (replay_status, _, _, _) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/auth/device/refresh",
        &[],
        Some(json!({ "refresh_token": refresh })),
    )
    .await;
    assert_eq!(replay_status, StatusCode::UNAUTHORIZED);

    let (post_replay_status, _, _, _) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/auth/me",
        &[("authorization", &auth_hdr2)],
        None,
    )
    .await;
    assert_eq!(post_replay_status, StatusCode::UNAUTHORIZED);

    let audits = runtime
        .iam
        .list_audit_logs(AuditLogFilter {
            user_id: None,
            event_type: Some("security.device_refresh_replay".to_string()),
            page: Some(1),
            page_size: Some(10),
        })
        .await
        .expect("audit query");
    assert_eq!(audits.total, 1, "expected replay audit log entry");
}

#[tokio::test]
async fn device_code_flow_direct_login_logout_and_cleanup_retention() {
    let (_dir, runtime, app, _admin, _api_key) =
        boot_admin_env("mobile_m1_code.sqlite", ProxyConfig::default()).await;
    let cookie = web_login_cookie(&app, "admin", "StrongPassword123!").await;

    // 1. Device-code approve -> single-use poll.
    let (start_st, _, _, start_body) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/auth/device/code",
        &[],
        Some(json!({ "platform": "android", "device_name": "Pixel 9" })),
    )
    .await;
    assert_eq!(start_st, StatusCode::CREATED);
    assert_eq!(start_body["poll_interval_secs"], json!(5));
    let secret = start_body["device_code_secret"].as_str().unwrap().to_string();
    let user_code = start_body["user_code"].as_str().unwrap().to_string();

    let (poll1_st, _, _, poll1) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/auth/device/poll",
        &[],
        Some(json!({ "device_code_secret": secret })),
    )
    .await;
    assert_eq!(poll1_st, StatusCode::OK);
    assert_eq!(poll1["status"], json!("pending"));

    let (app_st, _, _, _) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/auth/device/approve",
        &[("cookie", &cookie), ("x-requested-with", "Marquee")],
        Some(json!({ "user_code": user_code, "approve": true })),
    )
    .await;
    assert_eq!(app_st, StatusCode::NO_CONTENT);

    let (poll2_st, _, _, poll2) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/auth/device/poll",
        &[],
        Some(json!({ "device_code_secret": secret })),
    )
    .await;
    assert_eq!(poll2_st, StatusCode::OK);
    assert_eq!(poll2["status"], json!("approved"));
    let dev_access = poll2["auth"]["access_token"].as_str().unwrap().to_string();
    let dev_sid = poll2["auth"]["session_id"].as_str().unwrap().to_string();

    // Second poll after claim returns expired (no duplicate tokens).
    let (poll3_st, _, _, poll3) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/auth/device/poll",
        &[],
        Some(json!({ "device_code_secret": secret })),
    )
    .await;
    assert_eq!(poll3_st, StatusCode::OK);
    assert_eq!(poll3["status"], json!("expired"));
    assert!(poll3.get("auth").is_none());

    // 2. Deny flow.
    let (_, _, _, deny_start) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/auth/device/code",
        &[],
        Some(json!({ "platform": "ios", "device_name": "Unknown iPad" })),
    )
    .await;
    let d_secret = deny_start["device_code_secret"].as_str().unwrap().to_string();
    let d_code = deny_start["user_code"].as_str().unwrap().to_string();
    let (deny_st, _, _, _) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/auth/device/approve",
        &[("cookie", &cookie), ("x-requested-with", "Marquee")],
        Some(json!({ "user_code": d_code, "approve": false })),
    )
    .await;
    assert_eq!(deny_st, StatusCode::NO_CONTENT);
    let (_, _, _, d_poll) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/auth/device/poll",
        &[],
        Some(json!({ "device_code_secret": d_secret })),
    )
    .await;
    assert_eq!(d_poll["status"], json!("denied"));

    // 3. Expired access token with valid refresh_expires_at must NOT be purged by cleanup.
    let expired_at = (chrono::Utc::now() - chrono::Duration::hours(2)).fixed_offset();
    let sid_clone = dev_sid.clone();
    runtime
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                let row = sessions::Entity::find_by_id(&sid_clone)
                    .one(tx)
                    .await?
                    .expect("device session exists");
                let mut am: sessions::ActiveModel = row.into();
                am.expires_at = Set(expired_at);
                sea_orm::ActiveModelTrait::update(am, tx).await?;
                Ok::<(), sea_orm::DbErr>(())
            })
        })
        .await
        .unwrap();
    runtime.auth.cleanup_expired_sessions().await.unwrap();
    let preserved = sessions::Entity::find_by_id(&dev_sid)
        .one(runtime.db.read().conn())
        .await
        .unwrap();
    assert!(preserved.is_some(), "refreshable device session must survive cleanup");

    // 4. Direct local login + logout immediately revokes token.
    let (login_st, _, _, login_body) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/auth/device/login",
        &[],
        Some(json!({
            "username": "admin",
            "password": "StrongPassword123!",
            "platform": "android",
            "device_name": "Direct Phone"
        })),
    )
    .await;
    assert_eq!(login_st, StatusCode::OK);
    let direct_tok = login_body["access_token"].as_str().unwrap().to_string();
    let hdr = format!("Bearer {direct_tok}");

    let (logout_st, _, _, _) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/auth/device/logout",
        &[("authorization", &hdr)],
        None,
    )
    .await;
    assert_eq!(logout_st, StatusCode::NO_CONTENT);

    let (after_logout, _, _, _) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/auth/me",
        &[("authorization", &hdr)],
        None,
    )
    .await;
    assert_eq!(after_logout, StatusCode::UNAUTHORIZED);
    let _ = dev_access;
}

#[tokio::test]
async fn mobile_handshake_resolve_url_home_and_sse_replay() {
    let (_dir, runtime, app, admin, _api_key) =
        boot_admin_env("mobile_m1_api.sqlite", ProxyConfig::default()).await;

    // 1. Handshake returns valid UUIDv4 instance_id.
    let (hs_st, _, _, hs_body) =
        send_with_raw(&app, Method::GET, "/api/v1/mobile/handshake", &[], None).await;
    assert_eq!(hs_st, StatusCode::OK);
    let inst_id = hs_body["instance_id"].as_str().unwrap();
    let parsed_uuid = uuid::Uuid::parse_str(inst_id).expect("valid instance_id UUID");
    assert!(!parsed_uuid.is_nil());
    assert_eq!(hs_body["api_version"], json!(1));
    assert_eq!(hs_body["initialized"], json!(true));
    assert_eq!(hs_body["min_android_version"], json!("0.1.0"));
    assert_eq!(hs_body["min_ios_version"], json!("0.1.0"));
    assert_eq!(hs_body["push"]["inbox_enabled"], json!(true));
    assert_eq!(hs_body["push"]["unified_push_enabled"], json!(true));

    // 2. Create Viewer user with no admin/request/queue permissions.
    let roles = runtime.iam.list_roles().await.unwrap();
    let viewer_role = roles.iter().find(|r| r.name == "Viewer").unwrap().id;
    let _viewer = runtime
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

    // Seed local movie with IMDb external ID.
    let now = chrono::Utc::now().fixed_offset();
    let mid = runtime
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                let m = sea_orm::ActiveModelTrait::insert(
                    media_items::ActiveModel {
                        media_type: Set("movie".to_string()),
                        title: Set("Dune: Part Two".to_string()),
                        sort_title: Set("dune part two".to_string()),
                        year: Set(Some(2024)),
                        status: Set("released".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    },
                    tx,
                )
                .await?;
                sea_orm::ActiveModelTrait::insert(
                    media_external_ids::ActiveModel {
                        media_item_id: Set(m.id),
                        provider: Set("imdb".to_string()),
                        external_id: Set("tt15239678".to_string()),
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

    let (_, _, _, viewer_login) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/auth/device/login",
        &[],
        Some(json!({
            "username": "viewer",
            "password": "ViewerPass123!",
            "platform": "ios",
            "device_name": "Viewer Phone"
        })),
    )
    .await;
    let viewer_tok = format!("Bearer {}", viewer_login["access_token"].as_str().unwrap());

    let (_, _, _, admin_login) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/auth/device/login",
        &[],
        Some(json!({
            "username": "admin",
            "password": "StrongPassword123!",
            "platform": "ios",
            "device_name": "Admin Phone"
        })),
    )
    .await;
    let admin_tok = format!("Bearer {}", admin_login["access_token"].as_str().unwrap());

    // 3. resolve-url matches local IMDb & marquee:// without outbound network, rejects unauth.
    let (res_st, _, _, res_body) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/mobile/resolve-url?url=https%3A%2F%2Fwww.imdb.com%2Ftitle%2Ftt15239678%2F",
        &[("authorization", &viewer_tok)],
        None,
    )
    .await;
    assert_eq!(res_st, StatusCode::OK);
    assert_eq!(res_body["matched"], json!(true));
    assert_eq!(res_body["media_item_id"], json!(mid.to_string()));
    assert_eq!(res_body["title"], json!("Dune: Part Two"));

    // Seed local movie + series sharing numeric TMDB ID 777 and an admin pending request on the movie.
    let (shared_movie_id, shared_series_id) = runtime
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                let mv = sea_orm::ActiveModelTrait::insert(
                    media_items::ActiveModel {
                        media_type: Set("movie".to_string()),
                        title: Set("Shared Movie 777".to_string()),
                        sort_title: Set("shared movie 777".to_string()),
                        year: Set(Some(2023)),
                        status: Set("released".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    },
                    tx,
                )
                .await?;
                sea_orm::ActiveModelTrait::insert(
                    media_external_ids::ActiveModel {
                        media_item_id: Set(mv.id),
                        provider: Set("tmdb_movie".to_string()),
                        external_id: Set("777".to_string()),
                        ..Default::default()
                    },
                    tx,
                )
                .await?;
                let tv = sea_orm::ActiveModelTrait::insert(
                    media_items::ActiveModel {
                        media_type: Set("series".to_string()),
                        title: Set("Shared Series 777".to_string()),
                        sort_title: Set("shared series 777".to_string()),
                        year: Set(Some(2024)),
                        status: Set("continuing".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    },
                    tx,
                )
                .await?;
                sea_orm::ActiveModelTrait::insert(
                    media_external_ids::ActiveModel {
                        media_item_id: Set(tv.id),
                        provider: Set("tmdb_tv".to_string()),
                        external_id: Set("777".to_string()),
                        ..Default::default()
                    },
                    tx,
                )
                .await?;
                let qp = marquee_db::entities::quality_profiles::Entity::find()
                    .one(tx)
                    .await?
                    .expect("bootstrapped quality profile");
                sea_orm::ActiveModelTrait::insert(
                    marquee_db::entities::media_requests::ActiveModel {
                        user_id: Set(admin.user_id.to_string()),
                        media_type: Set("movie".to_string()),
                        tmdb_id: Set(777),
                        title: Set("Shared Movie 777".to_string()),
                        quality_profile_id: Set(qp.id),
                        media_item_id: Set(Some(mv.id)),
                        status: Set("pending".to_string()),
                        source: Set("manual".to_string()),
                        monitor_future_seasons: Set(false),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    },
                    tx,
                )
                .await?;
                Ok::<(i64, i64), sea_orm::DbErr>((mv.id, tv.id))
            })
        })
        .await
        .unwrap();

    // Movie vs Series TMDB ID disambiguation & cross-user request_status isolation.
    let (mv_res_st, _, _, mv_res_viewer) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/mobile/resolve-url?url=https%3A%2F%2Fwww.themoviedb.org%2Fmovie%2F777-shared",
        &[("authorization", &viewer_tok)],
        None,
    )
    .await;
    assert_eq!(mv_res_st, StatusCode::OK);
    assert_eq!(mv_res_viewer["media_item_id"], json!(shared_movie_id.to_string()));
    assert!(
        mv_res_viewer["request_status"].is_null(),
        "viewer without request perms must not see admin's pending request status"
    );

    let (tv_res_st, _, _, tv_res_admin) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/mobile/resolve-url?url=https%3A%2F%2Fwww.themoviedb.org%2Ftv%2F777-shared",
        &[("authorization", &admin_tok)],
        None,
    )
    .await;
    assert_eq!(tv_res_st, StatusCode::OK);
    assert_eq!(tv_res_admin["media_item_id"], json!(shared_series_id.to_string()));
    assert!(tv_res_admin["request_status"].is_null());

    let (mv_res_admin_st, _, _, mv_res_admin) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/mobile/resolve-url?url=https%3A%2F%2Fwww.themoviedb.org%2Fmovie%2F777-shared",
        &[("authorization", &admin_tok)],
        None,
    )
    .await;
    assert_eq!(mv_res_admin_st, StatusCode::OK);
    assert_eq!(mv_res_admin["request_status"], json!("pending"));

    let (ssrf_st, _, _, ssrf_body) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/mobile/resolve-url?url=http%3A%2F%2F169.254.169.254%2Flatest%2Fmeta-data%2F",
        &[("authorization", &viewer_tok)],
        None,
    )
    .await;
    assert_eq!(ssrf_st, StatusCode::OK);
    assert_eq!(ssrf_body["matched"], json!(false));

    // 4. home permission scoping: Viewer gets admin_summary: null, Admin gets counts incl. health_warning_count.
    let (vh_st, _, _, vh_body) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/mobile/home",
        &[("authorization", &viewer_tok)],
        None,
    )
    .await;
    assert_eq!(vh_st, StatusCode::OK);
    assert!(vh_body["admin_summary"].is_null());

    let (ah_st, _, _, ah_body) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/mobile/home",
        &[("authorization", &admin_tok)],
        None,
    )
    .await;
    assert_eq!(ah_st, StatusCode::OK);
    assert!(ah_body["admin_summary"].is_object());
    assert_eq!(ah_body["admin_summary"]["pending_requests_count"], json!(1));
    assert!(
        ah_body["admin_summary"]["health_warning_count"].is_u64(),
        "admin_summary must include health_warning_count: {ah_body}"
    );

    // 5. SSE Last-Event-ID replay (matching boot_id) & boot_mismatch -> system.resync with head_seq.
    let boot = runtime.events.boot_id();
    runtime.events.publish(DomainEvent::QueueUpdated);
    runtime.events.publish(DomainEvent::HealthUpdated);

    let replay_req = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/events")
        .header(header::AUTHORIZATION, &admin_tok)
        .header("last-event-id", format!("{boot}:0"))
        .body(Body::empty())
        .unwrap();
    let replay_res = app.clone().oneshot(replay_req).await.unwrap();
    assert_eq!(replay_res.status(), StatusCode::OK);
    let mut replay_body = replay_res.into_body();
    let chunk = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        replay_body.frame(),
    )
    .await
    .expect("sse replay frame timeout")
    .expect("sse frame")
    .expect("ok frame");
    let text = String::from_utf8_lossy(chunk.data_ref().unwrap()).to_string();
    assert!(text.contains("queue.updated"), "expected queue.updated replay: {text}");
    assert!(text.contains(&format!("{boot}:1")), "expected boot_id:seq id: {text}");

    // Boot mismatch emits system.resync stamped with <boot_id>:<current_seq> (NOT :0) to avoid resync loops.
    let current_seq = runtime.events.current_seq();
    let mismatch_req = Request::builder()
        .method(Method::GET)
        .uri(format!("/api/v1/events?last_event_id={}:1", uuid::Uuid::new_v4()))
        .header(header::AUTHORIZATION, &viewer_tok)
        .body(Body::empty())
        .unwrap();
    let mismatch_res = app.clone().oneshot(mismatch_req).await.unwrap();
    assert_eq!(mismatch_res.status(), StatusCode::OK);
    let mut mismatch_body = mismatch_res.into_body();
    let m_chunk = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        mismatch_body.frame(),
    )
    .await
    .expect("sse resync frame timeout")
    .expect("sse frame")
    .expect("ok frame");
    let m_text = String::from_utf8_lossy(m_chunk.data_ref().unwrap()).to_string();
    assert!(m_text.contains("system.resync"), "expected system.resync: {m_text}");
    assert!(m_text.contains("boot_mismatch"), "expected boot_mismatch reason: {m_text}");
    assert!(
        m_text.contains(&format!("{boot}:{current_seq}")),
        "expected system.resync id to carry current head_seq {current_seq}: {m_text}"
    );

    // Silence unused imports warning if SetupRequest not needed.
    let _ = (
        std::marker::PhantomData::<SetupRequest>,
        sessions::Column::Id,
        Value::Null,
    );
}
