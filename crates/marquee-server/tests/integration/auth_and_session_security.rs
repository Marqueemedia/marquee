use std::sync::Arc;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use http_body_util::BodyExt;
use serde_json::json;
use tempfile::TempDir;
use tower::ServiceExt;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use marquee_core::{
    AppRuntime, ExternalAuthService, GeneralSettings, UpdateAuthSettingsInput, UpdateUserInput,
};
use marquee_server::{ProxyConfig, build_router};

use crate::common::{boot_admin_env, send, send_json};

async fn boot_env() -> (TempDir, Arc<AppRuntime>, axum::Router, marquee_core::AuthPrincipal, String) {
    let mut proxy = ProxyConfig::default();
    proxy.public_origin = Some("https://marquee.example.com".to_string());
    boot_admin_env("auth_session_security.sqlite", proxy).await
}

#[tokio::test]
async fn external_auth_and_session_security() {
    let (_dir, runtime, app, admin, _api_key) = boot_env().await;

    // 1. REV4-001: External auth with Admin's email + auto_provision=false MUST NOT link to Admin.
    let mut auth_settings = runtime.settings.get_auth().await.unwrap().settings;
    auth_settings.forward_auth.enabled = true;
    auth_settings.forward_auth.auto_provision = false;
    auth_settings.plex.enabled = true;
    auth_settings.plex.auto_provision = false;
    auth_settings.plex.require_server_access = true;
    auth_settings.plex.allowed_machine_ids = vec!["allowed-machine-1".to_string()];
    runtime
        .settings
        .update_auth(UpdateAuthSettingsInput {
            settings: auth_settings.clone(),
            oidc_client_secret: None,
        })
        .await
        .unwrap();

    let takeover_attempt = runtime
        .external_auth
        .authenticate_forward_auth(
            "attacker_sub",
            Some("admin@example.com"),
            &[],
            marquee_core::AuditContext::default(),
        )
        .await;
    assert!(
        takeover_attempt.is_err(),
        "Unlinked external identity must NOT auto-link to Admin by email"
    );

    // 2. REV4-002: Plex server access enforcement via /api/v2/resources.
    let plex_mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/pins"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": 9001,
            "code": "ABCD"
        })))
        .mount(&plex_mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/pins/9001"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "authToken": "plex-secret-token"
        })))
        .mount(&plex_mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/resources"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "clientIdentifier": "unauthorized-machine-9", "provides": "server" }
        ])))
        .mount(&plex_mock)
        .await;

    let ext_auth = ExternalAuthService::new(
        runtime.db.clone(),
        runtime.secret_key.clone(),
        runtime.auth.clone(),
        runtime.settings.clone(),
        runtime.http_factory.clone(),
    )
    .with_plex_api_base(plex_mock.uri());

    let pin = ext_auth.plex_start().await.expect("plex_start");
    let pin_nonce = pin.poll_nonce.as_deref().unwrap();
    let poll_err = ext_auth
        .plex_poll(pin.pin_id, pin_nonce, marquee_core::AuditContext::default())
        .await;
    assert!(
        matches!(poll_err, Err(marquee_core::CoreError::Forbidden(_))),
        "Plex poll must reject user without access to allowed_machine_ids, got: {poll_err:?}"
    );

    // 3. REV4-004: POST /api/v1/auth/login returns 403 when local_auth_enabled=false.
    let mut disabled_local = auth_settings.clone();
    disabled_local.local_auth_enabled = false;
    runtime
        .settings
        .update_auth(UpdateAuthSettingsInput {
            settings: disabled_local,
            oidc_client_secret: None,
        })
        .await
        .unwrap();

    let (login_status, login_err_body) = send_json(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        None,
        Some(json!({ "username": "admin", "password": "StrongPassword123!" })),
    )
    .await;
    assert_eq!(login_status, StatusCode::FORBIDDEN);
    // REV4-028: ErrorEnvelope includes request_id on 4xx JSON responses.
    assert!(
        login_err_body["request_id"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "ErrorEnvelope must include request_id: {login_err_body}"
    );

    // Re-enable local auth for session revocation test.
    runtime
        .settings
        .update_auth(UpdateAuthSettingsInput {
            settings: auth_settings,
            oidc_client_secret: None,
        })
        .await
        .unwrap();

    // 4. REV4-005 & Audit 07 #1: OIDC callback is POST-only with CSRF guard & state cookie check.
    let (oidc_get_status, _) = send_json(
        &app,
        Method::GET,
        "/api/v1/auth/oidc/callback?state=fake&code=abc",
        None,
        None,
    )
    .await;
    assert_eq!(oidc_get_status, StatusCode::METHOD_NOT_ALLOWED);

    let oidc_no_csrf = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/auth/oidc/callback")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "state": "fake", "code": "abc" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(oidc_no_csrf.status(), StatusCode::FORBIDDEN);

    let (oidc_cb_status, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/auth/oidc/callback",
        None,
        Some(json!({ "state": "fake", "code": "abc" })),
    )
    .await;
    assert_eq!(oidc_cb_status, StatusCode::UNAUTHORIZED);

    let (oidc_start_status, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/auth/oidc/start",
        None,
        Some(json!({ "redirect_uri": "https://evil.attacker.test/callback" })),
    )
    .await;
    assert_eq!(oidc_start_status, StatusCode::BAD_REQUEST);

    // 5. REV4-009: Password change revokes persisted DB sessions (not just cache).
    let (_p, raw_tok) = runtime
        .auth
        .login_local("admin", "StrongPassword123!", None, None)
        .await
        .expect("login_local");
    assert!(runtime.auth.authenticate_session(&raw_tok).await.is_ok());

    runtime
        .iam
        .update_user(
            admin.user_id,
            UpdateUserInput {
                username: None,
                email: None,
                password: Some(secrecy::SecretString::from("NewStrongPassword456!".to_string())),
                role_ids: None,
                disabled: None,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("update password");

    let post_change = runtime.auth.authenticate_session(&raw_tok).await;
    assert!(
        post_change.is_err(),
        "Old session token must be rejected from DB after password change"
    );

    // 6. REV4-008: Backup restore invalidates ConfigStore cache immediately.
    let orig_gen = GeneralSettings {
        instance_name: "Original Name".to_string(),
        ..Default::default()
    };
    runtime.settings.update_general(orig_gen).await.unwrap();
    let backup = runtime.system.create_backup(Some("pre")).await.unwrap();

    let mut changed_gen = runtime.settings.get_general().await.unwrap();
    changed_gen.instance_name = "Mutated Name".to_string();
    runtime.settings.update_general(changed_gen).await.unwrap();
    assert_eq!(
        runtime.settings.get_general().await.unwrap().instance_name,
        "Mutated Name"
    );

    runtime
        .system
        .restore_backup(&backup.filename)
        .await
        .expect("restore_backup");
    assert_eq!(
        runtime.settings.get_general().await.unwrap().instance_name,
        "Original Name",
        "ConfigStore cache must be invalidated after restore_backup"
    );
}


#[tokio::test]
async fn plex_pin_cookie_password_rate_limit_and_subpath_healthz() {
    let (_dir, runtime, app, _admin, _api_key) = boot_env().await;

    // 1. AUD-B1-001: POST /api/v1/auth/plex/poll must reject requests missing or mismatching marquee_plex_pin cookie.
    let res_no_cookie = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/auth/plex/poll")
                .header("X-Requested-With", "Marquee")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"pin_id": 12345}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res_no_cookie.status(), StatusCode::UNAUTHORIZED);

    let res_wrong_cookie = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/auth/plex/poll")
                .header("X-Requested-With", "Marquee")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::COOKIE, "marquee_plex_pin=99999")
                .body(Body::from(r#"{"pin_id": 12345}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res_wrong_cookie.status(), StatusCode::UNAUTHORIZED);

    // 2. AUD-B1-005: POST /api/v1/auth/change-password must be protected by auth_rate_limit_middleware.
    let (_p, session_tok) = runtime
        .auth
        .login_local("admin", "StrongPassword123!", None, None)
        .await
        .expect("login admin");
    let burst = futures::future::join_all((0..15).map(|_| {
        let app = app.clone();
        let cookie = format!("marquee_session={session_tok}");
        async move {
            app.oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/auth/change-password")
                    .header("X-Requested-With", "Marquee")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::COOKIE, cookie)
                    .body(Body::from(
                        r#"{"current_password":"WrongPassword1!","new_password":"AnotherPassword1!"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap()
        }
    }))
    .await;
    let saw_rate_limit = burst
        .iter()
        .any(|res| res.status() == StatusCode::TOO_MANY_REQUESTS);
    assert!(
        saw_rate_limit,
        "POST /api/v1/auth/change-password must be rate-limited"
    );

    // 3. AUD-B1-009: Root /healthz remains reachable when PUBLIC_URL has a subpath.
    let mut subpath_proxy = ProxyConfig::default();
    subpath_proxy.base_path = "/marquee".to_string();
    let subpath_app = build_router(runtime.clone(), subpath_proxy);

    let root_health = subpath_app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/healthz")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(root_health.status(), StatusCode::OK);

    let nested_health = subpath_app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/marquee/healthz")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(nested_health.status(), StatusCode::OK);
}

#[tokio::test]
async fn backup_restore_requires_interactive_admin_session_and_import_blocks_symlink_escape() {
    let (_dir, runtime, app, admin, admin_api_key) = boot_env().await;

    // Seed a valid backup snapshot on disk.
    let backup = runtime
        .system
        .create_backup(Some("rbac-check"))
        .await
        .expect("create backup");
    let backup_bytes = runtime
        .system
        .read_backup_bytes(&backup.filename)
        .await
        .expect("read backup");
    let backup_content = String::from_utf8(backup_bytes).unwrap();

    // 1. Admin API key MUST be rejected with 403 on both restore_backup and restore_backup_upload.
    let res_api_restore = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/v1/system/backups/{}/restore", backup.filename))
                .header("X-Api-Key", &admin_api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res_api_restore.status(), StatusCode::FORBIDDEN);

    let upload_body = serde_json::json!({
        "filename": "uploaded.json",
        "content": backup_content,
    })
    .to_string();
    let res_api_upload = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/system/backups/restore-upload")
                .header("X-Api-Key", &admin_api_key)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(upload_body.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res_api_upload.status(), StatusCode::FORBIDDEN);

    // 2. Interactive user with system.settings ONLY (missing system.users) MUST get 403 on restore.
    let settings_only_role = runtime
        .iam
        .create_role(
            marquee_core::SaveRoleInput {
                name: "SettingsOnly".to_string(),
                description: Some("Has system.settings but not system.users".to_string()),
                permissions: vec!["system.settings".to_string(), "library.view".to_string()],
            },
            None,
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create role");
    runtime
        .iam
        .create_user(
            marquee_core::CreateUserInput {
                username: "settings_op".to_string(),
                email: Some("op@example.com".to_string()),
                password: Some(secrecy::SecretString::from("StrongPassword123!".to_string())),
                role_ids: vec![settings_only_role.id],
                disabled: false,
            },
            None,
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create settings_op");
    let (_, op_session) = runtime
        .auth
        .login_local("settings_op", "StrongPassword123!", None, None)
        .await
        .expect("login settings_op");

    let res_op_restore = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/v1/system/backups/{}/restore", backup.filename))
                .header("X-Requested-With", "Marquee")
                .header(header::COOKIE, format!("marquee_v2_session={op_session}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res_op_restore.status(), StatusCode::FORBIDDEN);

    let res_op_upload = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/system/backups/restore-upload")
                .header("X-Requested-With", "Marquee")
                .header(header::COOKIE, format!("marquee_v2_session={op_session}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(upload_body.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res_op_upload.status(), StatusCode::FORBIDDEN);

    // 3. Interactive Admin session (has system.settings + system.users) succeeds with 200 OK.
    let (_, admin_session) = runtime
        .auth
        .login_local("admin", "StrongPassword123!", None, None)
        .await
        .expect("login admin");
    let res_admin_restore = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/v1/system/backups/{}/restore", backup.filename))
                .header("X-Requested-With", "Marquee")
                .header(header::COOKIE, format!("marquee_v2_session={admin_session}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res_admin_restore.status(), StatusCode::OK);

    let res_admin_upload = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/system/backups/restore-upload")
                .header("X-Requested-With", "Marquee")
                .header(header::COOKIE, format!("marquee_v2_session={admin_session}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(upload_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res_admin_upload.status(), StatusCode::OK);

    // 3b. SQLite database snapshot streaming download, live-restore rejection, and staged-restore RBAC.
    let db_snap = runtime
        .system
        .create_database_backup(Some("http-check"))
        .await
        .expect("create sqlite snapshot");

    // Admin API key MUST be rejected with 403 on backup download (interactive Admin session required).
    let res_dl_key = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/v1/system/backups/{}/download", db_snap.filename))
                .header("X-Api-Key", &admin_api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res_dl_key.status(), StatusCode::FORBIDDEN);

    // Streaming download via interactive Admin session returns application/vnd.sqlite3 + Content-Length + valid SQLite header.
    let res_dl = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/v1/system/backups/{}/download", db_snap.filename))
                .header(header::COOKIE, format!("marquee_v2_session={admin_session}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res_dl.status(), StatusCode::OK);
    assert_eq!(
        res_dl
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/vnd.sqlite3")
    );
    assert_eq!(
        res_dl
            .headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok()),
        Some(db_snap.size_bytes.to_string().as_str())
    );
    let dl_bytes = res_dl.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(dl_bytes.len() as u64, db_snap.size_bytes);
    assert!(dl_bytes.starts_with(b"SQLite format 3\0"));

    // Non-Admin `system.settings` delegate and `system.settings`-only API key MUST be rejected
    // with 403 on .sqlite snapshot download and deletion (prevents full-DB exfiltration/tampering).
    let (_, settings_only_key) = runtime
        .auth
        .create_api_key(
            admin.user_id,
            "SettingsOnlyBackupKey",
            Some(vec!["system.settings".to_string()]),
        )
        .await
        .unwrap();
    for (method, uri) in [
        (
            Method::GET,
            format!("/api/v1/system/backups/{}/download", db_snap.filename),
        ),
        (
            Method::DELETE,
            format!("/api/v1/system/backups/{}", db_snap.filename),
        ),
    ] {
        let res_op_sqlite = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method.clone())
                    .uri(&uri)
                    .header("X-Requested-With", "Marquee")
                    .header(header::COOKIE, format!("marquee_v2_session={op_session}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            res_op_sqlite.status(),
            StatusCode::FORBIDDEN,
            "non-Admin system.settings user must be blocked on {method} {uri}"
        );

        let res_scoped_key = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method.clone())
                    .uri(&uri)
                    .header("X-Api-Key", &settings_only_key)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            res_scoped_key.status(),
            StatusCode::FORBIDDEN,
            "system.settings-only API key must be blocked on {method} {uri}"
        );
    }

    // H-11: Non-Admin `system.settings` delegate cannot trigger full SQLite DB backups (which
    // also prune existing .sqlite snapshots), and omitted kind restricts to config_json only.
    let res_op_create_sqlite = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/system/backups")
                .header(header::CONTENT_TYPE, "application/json")
                .header("X-Requested-With", "Marquee")
                .header(header::COOKIE, format!("marquee_v2_session={op_session}"))
                .body(Body::from(r#"{"kind":"sqlite_database"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res_op_create_sqlite.status(), StatusCode::FORBIDDEN);

    let res_op_create_default = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/system/backups")
                .header(header::CONTENT_TYPE, "application/json")
                .header("X-Requested-With", "Marquee")
                .header(header::COOKIE, format!("marquee_v2_session={op_session}"))
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res_op_create_default.status(), StatusCode::ACCEPTED);
    let accepted_json: serde_json::Value =
        serde_json::from_slice(&res_op_create_default.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    let job_id = accepted_json["job_id"]
        .as_i64()
        .or_else(|| accepted_json["job_id"].as_str().and_then(|s| s.parse().ok()))
        .unwrap();
    let job_view = runtime
        .jobs
        .get(marquee_domain::JobId::new(job_id))
        .await
        .unwrap();
    assert_eq!(job_view.payload["kind"].as_str(), Some("config_json"));

    // Live JSON restore endpoint rejects .sqlite snapshots with 400.
    let res_live_sqlite = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/v1/system/backups/{}/restore", db_snap.filename))
                .header("X-Requested-With", "Marquee")
                .header(header::COOKIE, format!("marquee_v2_session={admin_session}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res_live_sqlite.status(), StatusCode::BAD_REQUEST);

    // Admin API key and SettingsOnly (non-Admin) session are rejected with 403 on stage/cancel.
    for (method, uri) in [
        (
            Method::POST,
            format!("/api/v1/system/backups/{}/stage-db-restore", db_snap.filename),
        ),
        (
            Method::DELETE,
            "/api/v1/system/backups/staged-db-restore".to_string(),
        ),
    ] {
        let res_key = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method.clone())
                    .uri(&uri)
                    .header("X-Api-Key", &admin_api_key)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res_key.status(), StatusCode::FORBIDDEN);

        let res_op = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(&uri)
                    .header("X-Requested-With", "Marquee")
                    .header(header::COOKIE, format!("marquee_v2_session={op_session}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res_op.status(), StatusCode::FORBIDDEN);
    }

    // Interactive Admin session stages, reads, and cancels pending SQLite restore.
    let res_stage = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!(
                    "/api/v1/system/backups/{}/stage-db-restore",
                    db_snap.filename
                ))
                .header("X-Requested-With", "Marquee")
                .header(header::COOKIE, format!("marquee_v2_session={admin_session}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res_stage.status(), StatusCode::OK);
    let staged_body: serde_json::Value =
        serde_json::from_slice(&res_stage.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(staged_body["source_filename"], db_snap.filename);

    let res_get_staged = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/system/backups/staged-db-restore")
                .header("X-Api-Key", &admin_api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res_get_staged.status(), StatusCode::OK);
    let get_staged_body: serde_json::Value =
        serde_json::from_slice(&res_get_staged.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(get_staged_body["source_filename"], db_snap.filename);

    let res_cancel = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri("/api/v1/system/backups/staged-db-restore")
                .header("X-Requested-With", "Marquee")
                .header(header::COOKIE, format!("marquee_v2_session={admin_session}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res_cancel.status(), StatusCode::NO_CONTENT);

    let res_get_cleared = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/system/backups/staged-db-restore")
                .header("X-Api-Key", &admin_api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res_get_cleared.status(), StatusCode::OK);
    let cleared_body: serde_json::Value =
        serde_json::from_slice(&res_get_cleared.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert!(cleared_body.is_null());

    // Delete .sqlite snapshot rejects Admin API key (403) and succeeds via interactive Admin session (204).
    let res_del_key = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri(format!("/api/v1/system/backups/{}", db_snap.filename))
                .header("X-Api-Key", &admin_api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res_del_key.status(), StatusCode::FORBIDDEN);

    let res_del_sqlite = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri(format!("/api/v1/system/backups/{}", db_snap.filename))
                .header("X-Requested-With", "Marquee")
                .header(header::COOKIE, format!("marquee_v2_session={admin_session}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res_del_sqlite.status(), StatusCode::NO_CONTENT);

    // 4. POST /api/v1/media-management/import blocks symlink confinement bypass for non-system.settings callers.
    #[cfg(unix)]
    {
        let media_tmp = tempfile::tempdir().unwrap();
        let allowed_root = media_tmp.path().join("movies");
        let outside_dir = media_tmp.path().join("outside");
        std::fs::create_dir_all(&allowed_root).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();
        let outside_video = outside_dir.join("Secret.2024.1080p.mkv");
        std::fs::write(&outside_video, b"secret-data").unwrap();
        let symlink_sub = allowed_root.join("escape");
        std::os::unix::fs::symlink(&outside_dir, &symlink_sub).unwrap();

        let _lib = runtime
            .libraries
            .create(marquee_core::CreateLibraryInput {
                name: "Scoped Movies".to_string(),
                media_type: marquee_domain::MediaType::Movie,
                default_quality_profile_id: None,
                default_daily_quality_profile_id: None,
                scan_quality_profile_mode: marquee_domain::ScanProfileMode::LibraryDefault,
                scan_quality_profile_id: None,
                scan_label_mode: marquee_domain::ScanLabelMode::Auto,
                scan_custom_label: None,
                default_monitor_preset: marquee_domain::MonitorPreset::All,
                default_minimum_availability: marquee_domain::MinimumAvailability::Released,
                default_use_season_folders: true,
                monitor_on_scan: false,
                enabled: true,
                is_default: false,
                root_folders: vec![allowed_root.to_string_lossy().to_string()],
                default_tag_ids: vec![],
            })
            .await
            .expect("create library");

        let mgr_role = runtime
            .iam
            .create_role(
                marquee_core::SaveRoleInput {
                    name: "LibImporter".to_string(),
                    description: None,
                    permissions: vec![
                        "library.view".to_string(),
                        "library.manage".to_string(),
                        "library.delete".to_string(),
                    ],
                },
                None,
                marquee_core::AuditContext::default(),
            )
            .await
            .expect("create mgr role");
        runtime
            .iam
            .create_user(
                marquee_core::CreateUserInput {
                    username: "lib_mgr".to_string(),
                    email: Some("mgr@example.com".to_string()),
                    password: Some(secrecy::SecretString::from("StrongPassword123!".to_string())),
                    role_ids: vec![mgr_role.id],
                    disabled: false,
                },
                None,
                marquee_core::AuditContext::default(),
            )
            .await
            .expect("create lib_mgr");
        let (_, mgr_session) = runtime
            .auth
            .login_local("lib_mgr", "StrongPassword123!", None, None)
            .await
            .expect("login lib_mgr");

        let escape_body = serde_json::json!({
            "source_path": symlink_sub.join("Secret.2024.1080p.mkv").to_string_lossy(),
            "version_target_id": 1,
            "mode": "copy",
            "replace_existing": false
        })
        .to_string();

        let res_escape = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/media-management/import")
                    .header("X-Requested-With", "Marquee")
                    .header(header::COOKIE, format!("marquee_v2_session={mgr_session}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(escape_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            res_escape.status(),
            StatusCode::FORBIDDEN,
            "intermediate symlink under allowed root must be rejected with 403"
        );
    }
}

#[tokio::test]
async fn wave_1b_iam_anti_escalation_over_http_for_delegated_users_and_scoped_keys() {
    let (_dir, runtime, app, admin, _admin_key) = boot_env().await;

    let roles = runtime.iam.list_roles().await.unwrap();
    let admin_role_id = roles.iter().find(|r| r.name == "Admin").unwrap().id.as_i64();

    // Create a scoped API key on the Admin account restricted to `system.users` ONLY.
    let (_, users_only_key) = runtime
        .auth
        .create_api_key(
            admin.user_id,
            "UsersOnlyKey",
            Some(vec!["system.users".to_string()]),
        )
        .await
        .unwrap();

    // API keys (even holding `system.users`) are strictly forbidden from mutating IAM (`F-03`/`IAM-01`).
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/iam/roles",
        Some(&users_only_key),
        Some(json!({
            "name": "ApiKeyBlockedRole",
            "permissions": ["system.users"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Create a delegated user with ONLY `system.users` and log in as them to obtain a session cookie.
    let delegated_role = runtime
        .iam
        .create_role(
            marquee_core::SaveRoleInput {
                name: "UserManagerOnly".to_string(),
                description: None,
                permissions: vec!["system.users".to_string()],
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .unwrap();
    let _delegated_user = runtime
        .iam
        .create_user(
            marquee_core::CreateUserInput {
                username: "delegated_mgr".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("DelegatedPass123!".to_string())),
                role_ids: vec![delegated_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .unwrap();
    let (_, delegated_session) = runtime
        .auth
        .login_local("delegated_mgr", "DelegatedPass123!", None, None)
        .await
        .unwrap();
    let delegated_cookie = format!("marquee_v2_session={delegated_session}");
    let delegated_headers = [
        ("Cookie", delegated_cookie.as_str()),
        ("X-Requested-With", "Marquee"),
    ];

    // Delegated user with only `system.users` CANNOT create a role with `system.settings`.
    let (st, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/iam/roles",
        &delegated_headers,
        Some(json!({
            "name": "EscalatedRole",
            "permissions": ["system.settings"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Delegated user with only `system.users` CANNOT create a user with the Admin role.
    let (st, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/iam/users",
        &delegated_headers,
        Some(json!({
            "username": "sneaky_admin",
            "password": "SneakyPassword123!",
            "role_ids": [admin_role_id],
            "disabled": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Delegated user with only `system.users` CANNOT reset Admin's password.
    let (st, _, _) = send(
        &app,
        Method::PATCH,
        &format!("/api/v1/iam/users/{}", admin.user_id),
        &delegated_headers,
        Some(json!({ "password": "HijackedPassword123!" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Delegated user CAN create a role with `system.users` (subset of its own permissions).
    let (st, _, created_role) = send(
        &app,
        Method::POST,
        "/api/v1/iam/roles",
        &delegated_headers,
        Some(json!({
            "name": "DelegatedHelper",
            "permissions": ["system.users"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let helper_role_id = created_role["id"].as_str().unwrap().parse::<i64>().unwrap();

    // Create a user with only `DelegatedHelper`, then verify delegated manager CANNOT grant `system.settings`.
    let (st, _, created_user) = send(
        &app,
        Method::POST,
        "/api/v1/iam/users",
        &delegated_headers,
        Some(json!({
            "username": "helper_user",
            "password": "HelperPassword123!",
            "role_ids": [helper_role_id],
            "disabled": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let helper_uid = created_user["id"].as_str().unwrap();

    let (st, _, _) = send(
        &app,
        Method::PUT,
        &format!("/api/v1/iam/users/{helper_uid}/overrides"),
        &delegated_headers,
        Some(json!({
            "overrides": [{ "permission": "system.settings", "effect": "grant" }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn security_audit_http_auth_settings_invites_sse_and_general_env_guard() {
    use std::collections::BTreeMap;
    use marquee_core::{AuditContext, CreateInviteInput, CreateUserInput, SaveRoleInput};
    use marquee_db::entities::sessions;
    use marquee_db::migration::sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
    use marquee_domain::QuotaOverrideSpec;

    // Boot with env-backed proxy/CSP defaults to verify Finding #9 (cannot wipe persisted DB
    // security fields when they happen to match env defaults!).
    let env_proxy = ProxyConfig::from_env_values_and_general(
        Some("https://env.marquee.example"),
        Some("10.0.0.0/8"),
        Some("'self' https://dash.example"),
        false,
        None,
    );
    let (_dir, runtime, app, admin, admin_key) =
        boot_admin_env("security_audit_http_18.sqlite", env_proxy).await;

    let (_, admin_session) = runtime
        .auth
        .login_local("admin", "StrongPassword123!", None, None)
        .await
        .unwrap();
    let admin_cookie = format!("marquee_v2_session={admin_session}");
    let admin_headers = [
        ("Cookie", admin_cookie.as_str()),
        ("X-Requested-With", "Marquee"),
    ];

    // 1. Finding #1 (HTTP): Delegated non-Admin with `system.settings` + `system.users` gets 403
    //    on `PUT /api/v1/settings/auth`.
    let del_role = runtime
        .iam
        .create_role(
            SaveRoleInput {
                name: "AuthSettingsDelegate".to_string(),
                description: None,
                permissions: vec!["system.settings".to_string(), "system.users".to_string()],
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let _del_user = runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "auth_settings_delegate".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("DelegatePass123!".to_string())),
                role_ids: vec![del_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let (_, del_session) = runtime
        .auth
        .login_local("auth_settings_delegate", "DelegatePass123!", None, None)
        .await
        .unwrap();
    let del_cookie = format!("marquee_v2_session={del_session}");
    let del_headers = [
        ("Cookie", del_cookie.as_str()),
        ("X-Requested-With", "Marquee"),
    ];
    let current_auth = runtime.settings.get_auth().await.unwrap().settings;
    let (st_del_auth, _, _) = send(
        &app,
        Method::PUT,
        "/api/v1/settings/auth",
        &del_headers,
        Some(json!({
            "local_auth_enabled": current_auth.local_auth_enabled,
            "session_lifetime_days": current_auth.session_lifetime_days,
            "oidc": current_auth.oidc,
            "plex": current_auth.plex,
            "jellyfin": current_auth.jellyfin,
            "forward_auth": current_auth.forward_auth
        })),
    )
    .await;
    assert_eq!(st_del_auth, StatusCode::FORBIDDEN);

    // 2. Finding #3 (HTTP): Updating `forward_auth.default_role` via `PUT /api/v1/settings/auth`
    //    revokes existing `forward_auth` sessions while keeping Admin's local session alive.
    let mut fa_auth = current_auth.clone();
    fa_auth.forward_auth.enabled = true;
    fa_auth.forward_auth.auto_provision = true;
    fa_auth.forward_auth.default_role = "Viewer".to_string();
    fa_auth.forward_auth.group_role_map =
        BTreeMap::from([("staff".to_string(), "AuthSettingsDelegate".to_string())]);
    let (st_fa_enable, _, _) = send(
        &app,
        Method::PUT,
        "/api/v1/settings/auth",
        &admin_headers,
        Some(json!({
            "local_auth_enabled": fa_auth.local_auth_enabled,
            "session_lifetime_days": fa_auth.session_lifetime_days,
            "oidc": fa_auth.oidc,
            "plex": fa_auth.plex,
            "jellyfin": fa_auth.jellyfin,
            "forward_auth": fa_auth.forward_auth
        })),
    )
    .await;
    assert_eq!(st_fa_enable, StatusCode::OK);
    let (_, fa_token) = runtime
        .external_auth
        .authenticate_forward_auth(
            "fa_http_user",
            Some("fa_http@example.com"),
            &["staff".to_string()],
            AuditContext::default(),
        )
        .await
        .unwrap();
    assert!(runtime.auth.authenticate_session(&fa_token).await.is_ok());

    // Change `default_role` -> must revoke `forward_auth` session!
    fa_auth.forward_auth.default_role = "Requester".to_string();
    let (st_fa_role_change, _, _) = send(
        &app,
        Method::PUT,
        "/api/v1/settings/auth",
        &admin_headers,
        Some(json!({
            "local_auth_enabled": fa_auth.local_auth_enabled,
            "session_lifetime_days": fa_auth.session_lifetime_days,
            "oidc": fa_auth.oidc,
            "plex": fa_auth.plex,
            "jellyfin": fa_auth.jellyfin,
            "forward_auth": fa_auth.forward_auth
        })),
    )
    .await;
    assert_eq!(st_fa_role_change, StatusCode::OK);
    assert!(
        runtime.auth.authenticate_session(&fa_token).await.is_err(),
        "forward_auth session must be revoked when forward_auth.default_role changes"
    );
    assert!(
        runtime.auth.authenticate_session(&admin_session).await.is_ok(),
        "local admin session must remain valid after forward_auth revocation"
    );

    // 3. Finding #9: Persisted general security fields matching env defaults CANNOT be wiped via
    //    API key or non-Admin session.
    let mut env_matched = runtime.settings.get_general().await.unwrap();
    env_matched.public_url = "https://env.marquee.example".to_string();
    env_matched.trusted_proxies = vec!["10.0.0.0/8".to_string()];
    env_matched.frame_ancestors = "'self' https://dash.example".to_string();
    let (st_save_sec, _, _) = send(
        &app,
        Method::PUT,
        "/api/v1/settings/general",
        &admin_headers,
        Some(serde_json::to_value(&env_matched).unwrap()),
    )
    .await;
    assert_eq!(st_save_sec, StatusCode::OK);

    // Attempt to wipe DB `public_url` to "" using Admin API key (effective proxy config stays
    // identical due to env fallback, but persisted DB value changed -> MUST be rejected 403!).
    let mut wipe_attempt = env_matched.clone();
    wipe_attempt.public_url = String::new();
    let (st_wipe_key, _) = send_json(
        &app,
        Method::PUT,
        "/api/v1/settings/general",
        Some(&admin_key),
        Some(serde_json::to_value(&wipe_attempt).unwrap()),
    )
    .await;
    assert_eq!(st_wipe_key, StatusCode::FORBIDDEN);
    assert_eq!(
        runtime.settings.get_general().await.unwrap().public_url,
        "https://env.marquee.example"
    );

    // 4. Finding #11a: `GET /api/v1/media-servers/plex/pin/{id}` is 405 Method Not Allowed, and
    //    `POST` without CSRF header is 403 Forbidden.
    let (st_pin_get, _, _) = send(
        &app,
        Method::GET,
        "/api/v1/media-servers/plex/pin/999999",
        &admin_headers,
        None,
    )
    .await;
    assert_eq!(st_pin_get, StatusCode::METHOD_NOT_ALLOWED);

    let (st_pin_no_csrf, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/media-servers/plex/pin/999999",
        &[("Cookie", admin_cookie.as_str())],
        None,
    )
    .await;
    assert_eq!(st_pin_no_csrf, StatusCode::FORBIDDEN);

    // 5. Finding #14: Accepting an invite while carrying an existing session cookie MUST revoke
    //    the prior browser session immediately.
    let roles = runtime.iam.list_roles().await.unwrap();
    let viewer_role = roles.iter().find(|r| r.name == "Viewer").unwrap();
    let created_invite = runtime
        .invites
        .create_invite(
            &admin,
            CreateInviteInput {
                label: Some("Session Switch Test".to_string()),
                role_id: Some(viewer_role.id),
                allow_local: true,
                allow_plex: false,
                profile_overrides: vec![],
                quota_override: QuotaOverrideSpec::default(),
                plex_auto_request_movies: false,
                plex_auto_request_tv: false,
                max_uses: Some(1),
                expires_in_hours: Some(24),
                target_plex_id: None,
                target_plex_username: None,
                target_plex_email: None,
                send_email: false,
                email: None,
            },
            AuditContext::default(),
        )
        .await
        .unwrap();
    let invite_code = created_invite.code.expect("invite code");
    let (_, old_del_session) = runtime
        .auth
        .login_local("auth_settings_delegate", "DelegatePass123!", None, None)
        .await
        .unwrap();
    let old_del_cookie = format!("marquee_v2_session={old_del_session}");
    let (st_accept, _, _) = send(
        &app,
        Method::POST,
        &format!("/api/v1/auth/invites/{invite_code}/accept-local"),
        &[
            ("Cookie", old_del_cookie.as_str()),
            ("X-Requested-With", "Marquee"),
        ],
        Some(json!({
            "username": "invited_user_1",
            "email": "invited1@example.com",
            "password": "InvitedPassword123!"
        })),
    )
    .await;
    assert_eq!(st_accept, StatusCode::CREATED);
    assert!(
        runtime
            .auth
            .authenticate_session(&old_del_session)
            .await
            .is_err(),
        "prior browser session cookie must be revoked upon invite redemption"
    );

    // 6. Finding #8: SSE `/api/v1/events` closes promptly when `credential_expires_at` elapses.
    let (_, short_sess) = runtime
        .auth
        .login_local("admin", "StrongPassword123!", None, None)
        .await
        .unwrap();
    let short_hash = marquee_core::crypto::sha256_hex(&short_sess);
    let soon = chrono::Utc::now() + chrono::Duration::milliseconds(250);
    runtime
        .db
        .write_tx(|tx| {
            let hash = short_hash.clone();
            Box::pin(async move {
                let row = sessions::Entity::find()
                    .filter(sessions::Column::TokenHash.eq(&hash))
                    .one(tx)
                    .await?
                    .expect("session row");
                let mut am: sessions::ActiveModel = row.into();
                am.expires_at = Set(soon.into());
                am.update(tx).await?;
                Ok::<(), marquee_core::CoreError>(())
            })
        })
        .await
        .unwrap();
    // Evict cached session so `AuthUser` reads the shortened `expires_at` from DB.
    runtime.auth.sessions().invalidate(&short_hash).await;
    let sse_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/events")
                .header(header::COOKIE, format!("marquee_v2_session={short_sess}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    // Stream must terminate cleanly on its own once `expires_at` elapses (~250ms).
    let drain_res = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        sse_resp.into_body().collect(),
    )
    .await;
    assert!(
        drain_res.is_ok(),
        "SSE stream must close automatically once session expires_at elapses"
    );
}

#[tokio::test]
async fn plex_pin_cookie_binds_cryptographic_nonce_for_login_and_invite_poll() {
    let plex_mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/pins"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": 777,
            "code": "ABCD",
            "expiresIn": 900
        })))
        .mount(&plex_mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/pins/777"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 777,
            "code": "ABCD",
            "authToken": null
        })))
        .mount(&plex_mock)
        .await;

    let (_dir, base_runtime, _app, _admin, _api_key) =
        boot_admin_env("plex_nonce.sqlite", ProxyConfig::default()).await;
    let mut runtime = (*base_runtime).clone();
    runtime.external_auth = runtime
        .external_auth
        .with_plex_api_base(plex_mock.uri());
    let mut auth_settings = runtime.settings.get_auth().await.unwrap().settings;
    auth_settings.plex.enabled = true;
    runtime
        .settings
        .update_auth(UpdateAuthSettingsInput {
            settings: auth_settings,
            oidc_client_secret: None,
        })
        .await
        .unwrap();

    let app = build_router(Arc::new(runtime), ProxyConfig::default());

    let start_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/auth/plex/start")
                .header("X-Requested-With", "Marquee")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(start_resp.status(), StatusCode::OK);
    let set_cookie = start_resp
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap()
        .to_string();
    let cookie_pair = set_cookie.split(';').next().unwrap().to_string();
    assert!(
        cookie_pair.starts_with("marquee_plex_pin=777."),
        "cookie must contain pin_id.nonce, got: {cookie_pair}"
    );

    // 1. Forged raw pin_id-only cookie must be rejected with 401.
    let forged_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/auth/plex/poll")
                .header(header::COOKIE, "marquee_plex_pin=777")
                .header(header::CONTENT_TYPE, "application/json")
                .header("X-Requested-With", "Marquee")
                .body(Body::from(r#"{"pin_id":777}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(forged_resp.status(), StatusCode::UNAUTHORIZED);

    // 2. Wrong nonce with matching pin_id must be rejected with 401.
    let wrong_nonce_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/auth/plex/poll")
                .header(header::COOKIE, "marquee_plex_pin=777.wrongnoncevalue")
                .header(header::CONTENT_TYPE, "application/json")
                .header("X-Requested-With", "Marquee")
                .body(Body::from(r#"{"pin_id":777}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(wrong_nonce_resp.status(), StatusCode::UNAUTHORIZED);

    // 3. Matching server-issued cookie succeeds (returns pending authorized=false).
    let valid_resp = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/auth/plex/poll")
                .header(header::COOKIE, cookie_pair)
                .header(header::CONTENT_TYPE, "application/json")
                .header("X-Requested-With", "Marquee")
                .body(Body::from(r#"{"pin_id":777}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(valid_resp.status(), StatusCode::OK);
    let body = valid_resp.into_body().collect().await.unwrap().to_bytes();
    let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(parsed["authorized"], false);
}

#[tokio::test]
async fn iam_http_blocks_request_policy_escalation_and_validates_role_ids_array() {
    use marquee_domain::{
        MediaType, PermissionEffect, QuotaOverrideSpec, RoleProfileGrantSpec,
        UserProfileGrantOverrideSpec,
    };

    let (_dir, runtime, app, admin, _api_key) = boot_env().await;

    // Interactive Admin session.
    let (st, admin_cookie, _) = send(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        &[("X-Requested-With", "Marquee")],
        Some(json!({ "username": "admin", "password": "StrongPassword123!" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let admin_cookie = admin_cookie.unwrap();
    let admin_headers = [
        ("Cookie", admin_cookie.as_str()),
        ("X-Requested-With", "Marquee"),
    ];

    let profiles: Vec<_> = runtime
        .quality
        .list_profiles()
        .await
        .unwrap()
        .into_iter()
        .filter(|p| {
            matches!(
                p.media_type,
                marquee_domain::VirtualMediaType::Movie | marquee_domain::VirtualMediaType::Any
            )
        })
        .collect();
    assert!(profiles.len() >= 2);
    let basic_pid = profiles[0].id;
    let vip_pid = profiles[1].id;

    // Tighten global request defaults to match HttpUserMgr so `role_ids: []` does not inherit
    // unlimited global defaults above the delegated manager's own cap.
    runtime
        .requests
        .update_settings(marquee_core::UpdateRequestSettingsInput {
            enabled: Some(true),
            movie_limit: Some(2),
            movie_window_days: Some(7),
            tv_limit: Some(2),
            tv_window_days: Some(7),
            tv_quota_mode: None,
            allow_requester_note: None,
            auto_search_on_approve: None,
        })
        .await
        .unwrap();

    // Create UserMgr (narrow request grants) and VIP (elevated request grants, same narrow RBAC).
    let (st, _, mgr_role_json) = send(
        &app,
        Method::POST,
        "/api/v1/iam/roles",
        &admin_headers,
        Some(json!({
            "name": "HttpUserMgr",
            "permissions": ["system.users", "library.view", "requests.create"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let mgr_role_id: i64 = mgr_role_json["id"].as_str().unwrap().parse().unwrap();

    let (st, _, vip_role_json) = send(
        &app,
        Method::POST,
        "/api/v1/iam/roles",
        &admin_headers,
        Some(json!({
            "name": "HttpVIP",
            "permissions": ["library.view", "requests.create"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let vip_role_id: i64 = vip_role_json["id"].as_str().unwrap().parse().unwrap();

    runtime
        .requests
        .put_role_policy_for_actor(
            &admin,
            marquee_domain::RoleId::new(mgr_role_id),
            marquee_core::UpdateRoleRequestPolicyInput {
                profile_grants: vec![RoleProfileGrantSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: basic_pid,
                    auto_approve: Some(false),
                }],
                quota: QuotaOverrideSpec {
                    movie_limit: Some(2),
                    movie_window_days: Some(7),
                    tv_limit: Some(2),
                    tv_window_days: Some(7),
                },
            },
            marquee_core::AuditContext::default(),
        )
        .await
        .unwrap();
    runtime
        .requests
        .put_role_policy_for_actor(
            &admin,
            marquee_domain::RoleId::new(vip_role_id),
            marquee_core::UpdateRoleRequestPolicyInput {
                profile_grants: vec![RoleProfileGrantSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: vip_pid,
                    auto_approve: Some(true),
                }],
                quota: QuotaOverrideSpec {
                    movie_limit: Some(0),
                    movie_window_days: Some(7),
                    tv_limit: Some(0),
                    tv_window_days: Some(7),
                },
            },
            marquee_core::AuditContext::default(),
        )
        .await
        .unwrap();

    // Create delegated manager `http_mgr` and elevated `http_victim`.
    let (st, _, mgr_user) = send(
        &app,
        Method::POST,
        "/api/v1/iam/users",
        &admin_headers,
        Some(json!({
            "username": "http_mgr",
            "password": "MgrPassword123!",
            "role_ids": [mgr_role_id.to_string()],
            "disabled": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let mgr_uid = mgr_user["id"].as_str().unwrap();

    let (st, _, victim_user) = send(
        &app,
        Method::POST,
        "/api/v1/iam/users",
        &admin_headers,
        Some(json!({
            "username": "http_victim",
            "password": "VictimPassword123!",
            "role_ids": [],
            "disabled": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let victim_uid_str = victim_user["id"].as_str().unwrap();
    let victim_uid: marquee_domain::UserId = victim_uid_str.parse().unwrap();
    runtime
        .requests
        .put_user_policy_for_actor(
            &admin,
            victim_uid,
            marquee_core::UpdateUserRequestPolicyInput {
                profile_overrides: vec![UserProfileGrantOverrideSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: vip_pid,
                    effect: PermissionEffect::Grant,
                    auto_approve: Some(true),
                }],
                quota_override: QuotaOverrideSpec {
                    movie_limit: Some(0),
                    movie_window_days: None,
                    tv_limit: None,
                    tv_window_days: None,
                },
                plex_auto_request_movies: None,
                plex_auto_request_tv: None,
            },
            marquee_core::AuditContext::default(),
        )
        .await
        .unwrap();

    // Log in as `http_mgr`.
    let (st, mgr_cookie, _) = send(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        &[("X-Requested-With", "Marquee")],
        Some(json!({ "username": "http_mgr", "password": "MgrPassword123!" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let mgr_cookie = mgr_cookie.unwrap();
    let mgr_headers = [
        ("Cookie", mgr_cookie.as_str()),
        ("X-Requested-With", "Marquee"),
    ];

    // Path A: Self-role assignment -> 403.
    let (st, _, _) = send(
        &app,
        Method::PATCH,
        &format!("/api/v1/iam/users/{mgr_uid}"),
        &mgr_headers,
        Some(json!({ "role_ids": [mgr_role_id.to_string(), vip_role_id.to_string()] })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Path B: Creating sockpuppet with VIP role -> 403.
    let (st, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/iam/users",
        &mgr_headers,
        Some(json!({
            "username": "http_sockpuppet",
            "password": "SockPassword123!",
            "role_ids": [vip_role_id.to_string()],
            "disabled": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Path C: Resetting password / overrides / deleting victim -> 403.
    let (st, _, _) = send(
        &app,
        Method::PATCH,
        &format!("/api/v1/iam/users/{victim_uid_str}"),
        &mgr_headers,
        Some(json!({ "password": "TakeoverPassword123!" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _, _) = send(
        &app,
        Method::PUT,
        &format!("/api/v1/iam/users/{victim_uid_str}/overrides"),
        &mgr_headers,
        Some(json!({ "overrides": [] })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _, _) = send(
        &app,
        Method::DELETE,
        &format!("/api/v1/iam/users/{victim_uid_str}"),
        &mgr_headers,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Negative + idempotency API array checks on `role_ids`:
    // 1. Non-existent ID -> 400 (never 500)
    let (st, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/iam/users",
        &mgr_headers,
        Some(json!({
            "username": "bad_role_user",
            "password": "BadPassword123!",
            "role_ids": ["999999999"],
            "disabled": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 2. Empty array -> 201 Created
    let (st, _, empty_user) = send(
        &app,
        Method::POST,
        "/api/v1/iam/users",
        &mgr_headers,
        Some(json!({
            "username": "empty_role_user",
            "password": "EmptyPassword123!",
            "role_ids": [],
            "disabled": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let empty_uid = empty_user["id"].as_str().unwrap();

    // 3. Invalid ID on PATCH -> 400 (never 500)
    let (st, _, _) = send(
        &app,
        Method::PATCH,
        &format!("/api/v1/iam/users/{empty_uid}"),
        &mgr_headers,
        Some(json!({ "role_ids": ["999999999"] })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 4. Duplicate valid role IDs -> idempotent dedupe 200 OK
    let (st, _, dup_user) = send(
        &app,
        Method::PATCH,
        &format!("/api/v1/iam/users/{empty_uid}"),
        &mgr_headers,
        Some(json!({ "role_ids": [mgr_role_id.to_string(), mgr_role_id.to_string()] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(dup_user["roles"].as_array().unwrap().len(), 1);
}

