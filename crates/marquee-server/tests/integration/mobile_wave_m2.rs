//! End-to-end HTTP integration tests for Backend Wave M2 (`/api/v1/settings/mobile`,
//! `/api/v1/mobile/{inbox,devices,preferences,live-activities}`, handshake push capabilities,
//! UnifiedPush SSRF allowlist + wiremock `aes128gcm` delivery + `410 Gone` auto-prune,
//! 4-case inbox ID-array validation, and `settings.mobile` backup round-trip).

use axum::http::{Method, StatusCode};
use marquee_db::entities::{
    episodes, libraries, media_items, quality_profiles, root_folders, seasons, user_notifications,
    user_push_devices, version_targets,
};
use marquee_db::migration::sea_orm::{ActiveModelTrait, EntityTrait, Set};
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use marquee_core::CreateUserInput;
use marquee_server::ProxyConfig;

use crate::common::{boot_admin_env, send_with_raw};

const RFC8291_UA_PUB_B64: &str =
    "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4";
const RFC8291_AUTH_B64: &str = "BTBZMqHH6r4Tts7J_aSIgg";
const VALID_APNS_TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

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

async fn device_login_bearer(
    app: &axum::Router,
    username: &str,
    password: &str,
    platform: &str,
    name: &str,
) -> String {
    let (status, _, _, body) = send_with_raw(
        app,
        Method::POST,
        "/api/v1/auth/device/login",
        &[],
        Some(json!({
            "username": username,
            "password": password,
            "platform": platform,
            "device_name": name
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "device login failed: {body}");
    format!("Bearer {}", body["access_token"].as_str().expect("access token"))
}

#[tokio::test]
async fn mobile_settings_csrf_apikey_isolation_handshake_and_backup_roundtrip() {
    let (_dir, runtime, app, _admin, api_key) =
        boot_admin_env("mobile_m2_settings.sqlite", ProxyConfig::default()).await;
    let cookie = web_login_cookie(&app, "admin", "StrongPassword123!").await;
    let device_auth =
        device_login_bearer(&app, "admin", "StrongPassword123!", "ios", "Admin iPhone").await;

    // 1. Handshake advertises live inbox + unified_push capabilities.
    let (hs_st, _, _, hs) =
        send_with_raw(&app, Method::GET, "/api/v1/mobile/handshake", &[], None).await;
    assert_eq!(hs_st, StatusCode::OK);
    assert_eq!(hs["push"]["inbox_enabled"], json!(true));
    assert_eq!(hs["push"]["unified_push_enabled"], json!(true));

    // 2. Admin API key is rejected even when sending X-Requested-With: Marquee.
    for (m, body) in [
        (Method::GET, None),
        (
            Method::PUT,
            Some(json!({ "push_relay_enabled": false, "unified_push_allowed_origins": [] })),
        ),
    ] {
        let (st, _, _, _) = send_with_raw(
            &app,
            m,
            "/api/v1/settings/mobile",
            &[("x-api-key", &api_key), ("x-requested-with", "Marquee")],
            body,
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);
    }

    // 3. Browser cookie PUT without X-Requested-With is rejected by CSRF guard.
    let (csrf_st, _, _, _) = send_with_raw(
        &app,
        Method::PUT,
        "/api/v1/settings/mobile",
        &[("cookie", &cookie)],
        Some(json!({ "push_relay_enabled": false })),
    )
    .await;
    assert_eq!(csrf_st, StatusCode::FORBIDDEN);

    // 4. Rejects invalid allowlist entries (path or cloud metadata IP).
    for bad_origin in [
        "https://ntfy.lan/topic",
        "http://169.254.169.254",
    ] {
        let (bad_st, _, _, _) = send_with_raw(
            &app,
            Method::PUT,
            "/api/v1/settings/mobile",
            &[("cookie", &cookie), ("x-requested-with", "Marquee")],
            Some(json!({
                "push_relay_enabled": true,
                "unified_push_allowed_origins": [bad_origin]
            })),
        )
        .await;
        assert_eq!(bad_st, StatusCode::BAD_REQUEST, "expected 400 for {bad_origin}");
    }

    // 5. DeviceSession (no CSRF header) updates settings.mobile and handshake reflects it live.
    let (put_st, _, _, updated) = send_with_raw(
        &app,
        Method::PUT,
        "/api/v1/settings/mobile",
        &[("authorization", &device_auth)],
        Some(json!({
            "push_relay_enabled": false,
            "unified_push_allowed_origins": ["HTTPS://Ntfy.Lan:8443/"],
            "include_mobile_deep_links": true
        })),
    )
    .await;
    assert_eq!(put_st, StatusCode::OK, "updated: {updated}");
    assert_eq!(updated["push_relay_enabled"], json!(false));
    assert_eq!(updated["relay_effective_enabled"], json!(false));
    assert_eq!(updated["include_mobile_deep_links"], json!(true));
    assert_eq!(
        updated["unified_push_allowed_origins"],
        json!(["https://ntfy.lan:8443"])
    );

    let (hs2_st, _, _, hs2) =
        send_with_raw(&app, Method::GET, "/api/v1/mobile/handshake", &[], None).await;
    assert_eq!(hs2_st, StatusCode::OK);
    assert_eq!(hs2["push"]["relay_enabled"], json!(false));

    // 6. Backup + restore round-trip preserves settings.mobile.
    let backup = runtime
        .system
        .create_backup(Some("m2c test"))
        .await
        .expect("create backup");
    let (reset_st, _, _, _) = send_with_raw(
        &app,
        Method::PUT,
        "/api/v1/settings/mobile",
        &[("authorization", &device_auth)],
        Some(json!({
            "push_relay_enabled": true,
            "unified_push_allowed_origins": [],
            "include_mobile_deep_links": false
        })),
    )
    .await;
    assert_eq!(reset_st, StatusCode::OK);

    runtime
        .system
        .restore_backup(&backup.filename)
        .await
        .expect("restore backup");
    let (get_st, _, _, restored) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/settings/mobile",
        &[("cookie", &cookie)],
        None,
    )
    .await;
    assert_eq!(get_st, StatusCode::OK);
    assert_eq!(restored["push_relay_enabled"], json!(false));
    assert_eq!(restored["include_mobile_deep_links"], json!(true));
    assert_eq!(
        restored["unified_push_allowed_origins"],
        json!(["https://ntfy.lan:8443"])
    );
}

#[tokio::test]
async fn push_devices_ssrf_allowlist_test_push_cooldown_and_wiremock_410_prune() {
    let (_dir, runtime, app, admin, _api_key) =
        boot_admin_env("mobile_m2_devices.sqlite", ProxyConfig::default()).await;
    let roles = runtime.iam.list_roles().await.unwrap();
    let viewer_role = roles.iter().find(|r| r.name == "Viewer").unwrap().id;
    let _other = runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "other_user".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("OtherPass123!".to_string())),
                role_ids: vec![viewer_role],
                disabled: false,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .unwrap();

    let admin_auth =
        device_login_bearer(&app, "admin", "StrongPassword123!", "android", "Admin Pixel").await;
    let other_auth =
        device_login_bearer(&app, "other_user", "OtherPass123!", "android", "Other Pixel").await;

    let mock_server = MockServer::start().await;
    let up_origin = mock_server.uri();
    let up_endpoint = format!("{up_origin}/up-topic-1");

    // 1. Loopback UnifiedPush endpoint rejected before admin allowlists origin.
    let (ssrf_st, _, _, _) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/mobile/devices",
        &[("authorization", &admin_auth)],
        Some(json!({
            "platform": "android",
            "transport": "unified_push",
            "endpoint_or_token": up_endpoint,
            "e2e_p256dh_b64": RFC8291_UA_PUB_B64,
            "e2e_auth_secret": RFC8291_AUTH_B64,
            "app_version": "1.0.0"
        })),
    )
    .await;
    assert_eq!(ssrf_st, StatusCode::BAD_REQUEST);

    // Allowlist the mock server origin.
    let (allow_st, _, _, _) = send_with_raw(
        &app,
        Method::PUT,
        "/api/v1/settings/mobile",
        &[("authorization", &admin_auth)],
        Some(json!({
            "push_relay_enabled": true,
            "unified_push_allowed_origins": [up_origin],
            "include_mobile_deep_links": false
        })),
    )
    .await;
    assert_eq!(allow_st, StatusCode::OK);

    // 2. Register allowlisted UnifiedPush device -> 201 Created.
    let (reg_st, _, _, dev) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/mobile/devices",
        &[("authorization", &admin_auth)],
        Some(json!({
            "platform": "android",
            "transport": "unified_push",
            "endpoint_or_token": up_endpoint,
            "e2e_p256dh_b64": RFC8291_UA_PUB_B64,
            "e2e_auth_secret": RFC8291_AUTH_B64,
            "app_version": "1.0.0"
        })),
    )
    .await;
    assert_eq!(reg_st, StatusCode::CREATED, "register dev: {dev}");
    let dev_id = dev["id"].as_i64().expect("device id");
    assert_eq!(dev["is_current_session"], json!(true));
    assert_eq!(dev["has_e2e_key"], json!(true));

    // 3. PATCH updates app_version while preserving secrets.
    let (patch_st, _, _, patched) = send_with_raw(
        &app,
        Method::PATCH,
        &format!("/api/v1/mobile/devices/{dev_id}"),
        &[("authorization", &admin_auth)],
        Some(json!({ "app_version": "1.0.1" })),
    )
    .await;
    assert_eq!(patch_st, StatusCode::OK);
    assert_eq!(patched["app_version"], json!("1.0.1"));
    assert_eq!(patched["has_endpoint_or_token"], json!(true));

    // 4. Cross-user isolation -> 404 on foreign PATCH/DELETE/test.
    for (m, suffix, body) in [
        (Method::PATCH, "", Some(json!({ "app_version": "9.9.9" }))),
        (Method::POST, "/test", None),
        (Method::DELETE, "", None),
    ] {
        let (st, _, _, _) = send_with_raw(
            &app,
            m,
            &format!("/api/v1/mobile/devices/{dev_id}{suffix}"),
            &[("authorization", &other_auth)],
            body,
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND);
    }

    // 5. Test push returns 202 Accepted, then 429 on immediate repeat cooldown.
    let (t1_st, _, _, t1) = send_with_raw(
        &app,
        Method::POST,
        &format!("/api/v1/mobile/devices/{dev_id}/test"),
        &[("authorization", &admin_auth)],
        None,
    )
    .await;
    assert_eq!(t1_st, StatusCode::ACCEPTED, "test push: {t1}");
    assert_eq!(t1["queued"], json!(true));

    let (t2_st, _, _, _) = send_with_raw(
        &app,
        Method::POST,
        &format!("/api/v1/mobile/devices/{dev_id}/test"),
        &[("authorization", &admin_auth)],
        None,
    )
    .await;
    assert_eq!(t2_st, StatusCode::TOO_MANY_REQUESTS);

    // 6. Wiremock receives RFC 8291 aes128gcm POST and returns 410 Gone -> device auto-pruned.
    Mock::given(method("POST"))
        .and(path("/up-topic-1"))
        .respond_with(ResponseTemplate::new(410))
        .expect(1)
        .mount(&mock_server)
        .await;

    let handler = marquee_core::MobilePushOutboxHandler::new(runtime.mobile_push.clone());
    let summary = runtime
        .outbox
        .process_batch(&handler)
        .await
        .expect("process outbox batch");
    assert!(summary.sent >= 1, "expected sent outbox event: {summary:?}");

    let remaining = user_push_devices::Entity::find_by_id(dev_id)
        .one(runtime.db.read().conn())
        .await
        .unwrap();
    assert!(remaining.is_none(), "410 Gone must auto-prune stale push device");

    // 7. Register 10 direct_poll devices, verify 11th is rejected with 400.
    for i in 0..10 {
        let (st, _, _, _) = send_with_raw(
            &app,
            Method::POST,
            "/api/v1/mobile/devices",
            &[("authorization", &admin_auth)],
            Some(json!({
                "platform": "android",
                "transport": "direct_poll",
                "app_version": format!("1.0.{i}")
            })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED, "device #{i}");
    }
    let (cap_st, _, _, _) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/mobile/devices",
        &[("authorization", &admin_auth)],
        Some(json!({ "platform": "android", "transport": "direct_poll" })),
    )
    .await;
    assert_eq!(cap_st, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn preferences_inbox_4case_ids_and_live_activities_rbac() {
    let (_dir, runtime, app, admin, api_key) =
        boot_admin_env("mobile_m2_inbox_la.sqlite", ProxyConfig::default()).await;
    let empty_role = runtime
        .iam
        .create_role(
            marquee_core::SaveRoleInput {
                name: "NoPerm".to_string(),
                description: None,
                permissions: Vec::new(),
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .unwrap();
    let other_user = runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "noperm_user".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("NoPermPass123!".to_string())),
                role_ids: vec![empty_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .unwrap();

    let admin_auth =
        device_login_bearer(&app, "admin", "StrongPassword123!", "ios", "Admin iPhone").await;
    let noperm_auth =
        device_login_bearer(&app, "noperm_user", "NoPermPass123!", "ios", "NoPerm iPhone").await;

    // 1. Preferences validation & round-trip.
    for bad in [
        json!({ "enabled": true, "categories": { "not_real": false } }),
        json!({ "enabled": true, "quiet_hours_start_min": 60, "quiet_hours_end_min": 60, "quiet_hours_tz": "UTC" }),
        json!({ "enabled": true, "quiet_hours_start_min": 60, "quiet_hours_end_min": 120, "quiet_hours_tz": "Mars/Olympus" }),
    ] {
        let (st, _, _, _) = send_with_raw(
            &app,
            Method::PUT,
            "/api/v1/mobile/preferences",
            &[("authorization", &admin_auth)],
            Some(bad),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }

    let (pref_st, _, _, saved_pref) = send_with_raw(
        &app,
        Method::PUT,
        "/api/v1/mobile/preferences",
        &[("authorization", &admin_auth)],
        Some(json!({
            "enabled": true,
            "categories": { "request_pending": false },
            "quiet_hours_start_min": 1320,
            "quiet_hours_end_min": 420,
            "quiet_hours_tz": "America/New_York"
        })),
    )
    .await;
    assert_eq!(pref_st, StatusCode::OK, "saved_pref: {saved_pref}");
    assert_eq!(saved_pref["categories"]["request_pending"], json!(false));
    assert_eq!(saved_pref["quiet_hours_tz"], json!("America/New_York"));

    // 2. Seed inbox notifications for admin and other_user.
    let now = chrono::Utc::now().fixed_offset();
    let admin_uid = admin.user_id.to_string();
    let other_uid = other_user.id.to_string();
    let (admin_n1, admin_n2, other_n1) = runtime
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                let n1 = user_notifications::ActiveModel {
                    user_id: Set(admin_uid.clone()),
                    category: Set("request_approved".to_string()),
                    title: Set("Approved 1".to_string()),
                    body: Set("Body 1".to_string()),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let n2 = user_notifications::ActiveModel {
                    user_id: Set(admin_uid),
                    category: Set("request_available".to_string()),
                    title: Set("Available 2".to_string()),
                    body: Set("Body 2".to_string()),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let o1 = user_notifications::ActiveModel {
                    user_id: Set(other_uid),
                    category: Set("request_approved".to_string()),
                    title: Set("Other".to_string()),
                    body: Set("Private".to_string()),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<(i64, i64, i64), marquee_db::migration::sea_orm::DbErr>((n1.id, n2.id, o1.id))
            })
        })
        .await
        .unwrap();

    // GET /mobile/inbox works with API key (SelfServiceRead) and home shows live unread count.
    let (inbox_st, _, _, inbox) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/mobile/inbox?unread_only=true&limit=10",
        &[("x-api-key", &api_key)],
        None,
    )
    .await;
    assert_eq!(inbox_st, StatusCode::OK, "inbox: {inbox}");
    assert_eq!(inbox["unread_count"], json!(2));
    assert_eq!(inbox["items"].as_array().unwrap().len(), 2);

    let (home_st, _, _, home) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/mobile/home",
        &[("authorization", &admin_auth)],
        None,
    )
    .await;
    assert_eq!(home_st, StatusCode::OK);
    assert_eq!(home["unread_notifications_count"], json!(2));

    // POST /mobile/inbox/read rejects API key (403) and enforces 4-case ID-array contract.
    let (api_mark_st, _, _, _) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/mobile/inbox/read",
        &[("x-api-key", &api_key), ("x-requested-with", "Marquee")],
        Some(json!({ "all": true })),
    )
    .await;
    assert_eq!(api_mark_st, StatusCode::FORBIDDEN);

    for (body, expected) in [
        (json!({ "ids": [] }), StatusCode::BAD_REQUEST),
        (json!({ "all": true, "ids": [admin_n1] }), StatusCode::BAD_REQUEST),
        (json!({ "ids": [999_999_999] }), StatusCode::NOT_FOUND),
        (json!({ "ids": [other_n1] }), StatusCode::NOT_FOUND),
    ] {
        let (st, _, _, resp) = send_with_raw(
            &app,
            Method::POST,
            "/api/v1/mobile/inbox/read",
            &[("authorization", &admin_auth)],
            Some(body),
        )
        .await;
        assert_eq!(st, expected, "unexpected status for resp={resp}");
    }

    let (dup_st, _, _, dup_resp) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/mobile/inbox/read",
        &[("authorization", &admin_auth)],
        Some(json!({ "ids": [admin_n1, admin_n1] })),
    )
    .await;
    assert_eq!(dup_st, StatusCode::OK);
    assert_eq!(dup_resp["marked_count"], json!(1));

    let (all_st, _, _, all_resp) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/mobile/inbox/read",
        &[("authorization", &admin_auth)],
        Some(json!({ "all": true })),
    )
    .await;
    assert_eq!(all_st, StatusCode::OK);
    assert_eq!(all_resp["marked_count"], json!(1));
    assert!(admin_n2 > 0);

    // 3. Live Activities RBAC & validation.
    let (target_id, foreign_ep_id) = runtime
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                let qp = quality_profiles::Entity::find()
                    .one(tx)
                    .await?
                    .expect("quality profile");
                let lib = libraries::ActiveModel {
                    name: Set("TV".to_string()),
                    media_type: Set("series".to_string()),
                    default_quality_profile_id: Set(Some(qp.id)),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let rf = root_folders::ActiveModel {
                    library_id: Set(lib.id),
                    path: Set("/tmp/tv".to_string()),
                    is_default: Set(true),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let m1 = media_items::ActiveModel {
                    media_type: Set("series".to_string()),
                    title: Set("Show A".to_string()),
                    sort_title: Set("show a".to_string()),
                    status: Set("continuing".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let m2 = media_items::ActiveModel {
                    media_type: Set("series".to_string()),
                    title: Set("Show B".to_string()),
                    sort_title: Set("show b".to_string()),
                    status: Set("continuing".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let vt = version_targets::ActiveModel {
                    media_item_id: Set(m1.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    folder_path: Set("/tmp/tv/show-a".to_string()),
                    quality_profile_id: Set(Some(qp.id)),
                    label: Set("Default".to_string()),
                    monitored: Set(true),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let s2 = seasons::ActiveModel {
                    media_item_id: Set(m2.id),
                    season_number: Set(1),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let ep2 = episodes::ActiveModel {
                    media_item_id: Set(m2.id),
                    season_id: Set(s2.id),
                    season_number: Set(1),
                    episode_number: Set(1),
                    title: Set(Some("Foreign Ep".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<(i64, i64), marquee_db::migration::sea_orm::DbErr>((vt.id, ep2.id))
            })
        })
        .await
        .unwrap();

    // Register iOS APNs relay device for admin.
    let (dev_st, _, _, ios_dev) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/mobile/devices",
        &[("authorization", &admin_auth)],
        Some(json!({
            "platform": "ios",
            "transport": "relay",
            "push_provider": "apns",
            "apns_environment": "sandbox",
            "endpoint_or_token": VALID_APNS_TOKEN,
            "e2e_p256dh_b64": RFC8291_UA_PUB_B64,
            "e2e_auth_secret": RFC8291_AUTH_B64,
            "app_version": "1.0.0"
        })),
    )
    .await;
    assert_eq!(dev_st, StatusCode::CREATED, "ios_dev: {ios_dev}");
    let ios_dev_id = ios_dev["id"].as_i64().unwrap();

    // Zero-perm user and API key rejected with 403.
    let (zp_st, _, _, _) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/mobile/live-activities",
        &[("authorization", &noperm_auth)],
        Some(json!({
            "device_id": ios_dev_id,
            "version_target_id": target_id,
            "push_token": VALID_APNS_TOKEN
        })),
    )
    .await;
    assert_eq!(zp_st, StatusCode::FORBIDDEN);

    let (ak_st, _, _, _) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/mobile/live-activities",
        &[("x-api-key", &api_key), ("x-requested-with", "Marquee")],
        Some(json!({
            "device_id": ios_dev_id,
            "version_target_id": target_id,
            "push_token": VALID_APNS_TOKEN
        })),
    )
    .await;
    assert_eq!(ak_st, StatusCode::FORBIDDEN);

    // Foreign episode rejected with 400.
    let (fe_st, _, _, _) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/mobile/live-activities",
        &[("authorization", &admin_auth)],
        Some(json!({
            "device_id": ios_dev_id,
            "version_target_id": target_id,
            "episode_id": foreign_ep_id,
            "push_token": VALID_APNS_TOKEN
        })),
    )
    .await;
    assert_eq!(fe_st, StatusCode::BAD_REQUEST);

    // Valid Live Activity -> 201 Created, foreign delete -> 404, owner delete -> 204.
    let (la_st, _, _, la) = send_with_raw(
        &app,
        Method::POST,
        "/api/v1/mobile/live-activities",
        &[("authorization", &admin_auth)],
        Some(json!({
            "device_id": ios_dev_id,
            "version_target_id": target_id,
            "push_token": VALID_APNS_TOKEN
        })),
    )
    .await;
    assert_eq!(la_st, StatusCode::CREATED, "la: {la}");
    let la_id = la["id"].as_i64().unwrap();
    let _ = Value::Null;

    let (fdel_st, _, _, _) = send_with_raw(
        &app,
        Method::DELETE,
        &format!("/api/v1/mobile/live-activities/{la_id}"),
        &[("authorization", &noperm_auth)],
        None,
    )
    .await;
    assert_eq!(fdel_st, StatusCode::NOT_FOUND);

    let (del_st, _, _, _) = send_with_raw(
        &app,
        Method::DELETE,
        &format!("/api/v1/mobile/live-activities/{la_id}"),
        &[("authorization", &admin_auth)],
        None,
    )
    .await;
    assert_eq!(del_st, StatusCode::NO_CONTENT);
}
