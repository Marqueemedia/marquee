use std::sync::Arc;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use serde_json::json;
use tempfile::TempDir;
use tower::ServiceExt;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use marquee_core::{
    AppRuntime, ExternalAuthService, GeneralSettings, UpdateAuthSettingsInput, UpdateUserInput,
};
use marquee_server::{ProxyConfig, build_router};

use crate::common::{boot_admin_env, send_json};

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
        runtime.auth.clone(),
        runtime.settings.clone(),
        runtime.http_factory.clone(),
    )
    .with_plex_api_base(plex_mock.uri());

    let pin = ext_auth.plex_start().await.expect("plex_start");
    let poll_err = ext_auth
        .plex_poll(pin.pin_id, marquee_core::AuditContext::default())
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

    // 4. REV4-005: OIDC Login CSRF (missing cookie) & redirect_uri origin validation.
    let (oidc_cb_status, _) = send_json(
        &app,
        Method::GET,
        "/api/v1/auth/oidc/callback?state=fake&code=abc",
        None,
        None,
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
                password: Some("NewStrongPassword456!".to_string()),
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
    let mut saw_rate_limit = false;
    for _ in 0..30 {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/auth/change-password")
                    .header("X-Requested-With", "Marquee")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::COOKIE, format!("marquee_session={session_tok}"))
                    .body(Body::from(
                        r#"{"current_password":"WrongPassword1!","new_password":"AnotherPassword1!"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        if res.status() == StatusCode::TOO_MANY_REQUESTS {
            saw_rate_limit = true;
            break;
        }
    }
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

