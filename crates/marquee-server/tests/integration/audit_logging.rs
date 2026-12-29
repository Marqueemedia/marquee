use std::sync::Arc;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

use marquee_core::{AppRuntime, CreateLibraryInput};
use marquee_domain::{MediaType, MinimumAvailability, MonitorPreset, ScanProfileMode};
use marquee_server::ProxyConfig;

use crate::common::boot_admin_env;

async fn boot_env() -> (TempDir, Arc<AppRuntime>, axum::Router, marquee_core::AuthPrincipal, String) {
    let mut proxy = ProxyConfig::default();
    proxy.public_origin = Some("https://marquee.example.com".to_string());
    boot_admin_env("audit_logging.sqlite", proxy).await
}

#[tokio::test]
async fn audit_logging_covers_iam_settings_integrations_deletes_and_security_rejections() {
    let (_dir, runtime, app, admin, api_key) = boot_env().await;

    // 1. IAM mutations reject API keys (require interactive session) and record IP/User-Agent.
    let (_sess_principal, admin_session_token) = runtime
        .auth
        .issue_session_for_user(
            admin.user_id,
            "local",
            None,
            Some("AuditTestAgent/2.0".to_string()),
            None,
        )
        .await
        .unwrap();
    let api_key_role_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/iam/roles")
                .header("x-api-key", &api_key)
                .header(header::USER_AGENT, "AuditTestAgent/1.0")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "name": "Auditor",
                        "description": "Read-only audit role",
                        "permissions": ["system.audit"]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(api_key_role_resp.status(), StatusCode::FORBIDDEN);

    let role_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/iam/roles")
                .header(
                    header::COOKIE,
                    format!("marquee_v2_session={admin_session_token}"),
                )
                .header("X-Requested-With", "Marquee")
                .header(header::USER_AGENT, "AuditTestAgent/1.0")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "name": "Auditor",
                        "description": "Read-only audit role",
                        "permissions": ["system.audit"]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(role_resp.status(), StatusCode::CREATED);

    let iam_logs = runtime
        .iam
        .list_audit_logs(marquee_core::AuditLogFilter {
            event_type: Some("iam.role_created".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(iam_logs.items.len(), 1);
    assert_eq!(
        iam_logs.items[0].user_agent.as_deref(),
        Some("AuditTestAgent/1.0")
    );
    assert_eq!(
        iam_logs.items[0].user_id.as_deref(),
        Some(admin.user_id.to_string().as_str())
    );

    // 2. Auth settings update requires interactive session + system.users and records
    //    settings.auth_updated without leaking client secret.
    let mut auth_cfg = runtime.settings.get_auth().await.unwrap().settings;
    auth_cfg.forward_auth.enabled = true;
    auth_cfg.forward_auth.auto_provision = true;
    let auth_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri("/api/v1/settings/auth")
                .header(
                    header::COOKIE,
                    format!("marquee_v2_session={admin_session_token}"),
                )
                .header("X-Requested-With", "Marquee")
                .header(header::USER_AGENT, "AuditTestAgent/2.0")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "local_auth_enabled": auth_cfg.local_auth_enabled,
                        "session_lifetime_days": auth_cfg.session_lifetime_days,
                        "oidc": auth_cfg.oidc,
                        "plex": auth_cfg.plex,
                        "jellyfin": auth_cfg.jellyfin,
                        "forward_auth": auth_cfg.forward_auth,
                        "oidc_client_secret": "super-secret-oidc-value-never-log"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(auth_resp.status(), StatusCode::OK);

    let settings_logs = runtime
        .iam
        .list_audit_logs(marquee_core::AuditLogFilter {
            event_type: Some("settings.auth_updated".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(settings_logs.items.len(), 1);
    assert_eq!(
        settings_logs.items[0].user_agent.as_deref(),
        Some("AuditTestAgent/2.0")
    );
    let details_str = settings_logs.items[0]
        .details
        .as_ref()
        .map(Value::to_string)
        .unwrap_or_default();
    assert!(
        !details_str.contains("super-secret-oidc-value-never-log"),
        "audit log must never persist plaintext secrets"
    );
    assert!(details_str.contains("\"oidc_secret_updated\":true"));

    // 1b. Forward-Auth auto-provisioning records IP and User-Agent on auth.auto_provisioned.
    let _ = runtime
        .external_auth
        .authenticate_forward_auth(
            "auto_user",
            Some("auto@example.com"),
            &[],
            marquee_core::AuditContext::new(
                Some("198.51.100.42".to_string()),
                Some("ProxyBrowser/3.0".to_string()),
            ),
        )
        .await
        .expect("forward auth auto-provision");
    let prov_logs = runtime
        .iam
        .list_audit_logs(marquee_core::AuditLogFilter {
            event_type: Some("auth.auto_provisioned".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(prov_logs.items.len(), 1);
    assert_eq!(
        prov_logs.items[0].ip_address.as_deref(),
        Some("198.51.100.42")
    );
    assert_eq!(
        prov_logs.items[0].user_agent.as_deref(),
        Some("ProxyBrowser/3.0")
    );

    // 2b. Integration create + delete records integration.notification_* without webhook secret.
    let notif_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/notifications")
                .header("x-api-key", &api_key)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "name": "Ops Discord",
                        "channel_type": "discord",
                        "enabled": true,
                        "webhook_url": "https://discord.com/api/webhooks/123/secret-token-xyz"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(notif_resp.status(), StatusCode::CREATED);
    let notif_body: Value = serde_json::from_slice(
        &notif_resp.into_body().collect().await.unwrap().to_bytes(),
    )
    .unwrap();
    let notif_id = notif_body["id"].as_str().unwrap();

    let notif_del = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri(format!("/api/v1/notifications/{notif_id}"))
                .header("x-api-key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(notif_del.status(), StatusCode::NO_CONTENT);

    let integ_logs = runtime
        .iam
        .list_audit_logs(marquee_core::AuditLogFilter {
            event_type: Some("integration.".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    let integ_types: Vec<&str> = integ_logs
        .items
        .iter()
        .map(|l| l.event_type.as_str())
        .collect();
    assert!(integ_types.contains(&"integration.notification_created"));
    assert!(integ_types.contains(&"integration.notification_deleted"));
    for ev in &integ_logs.items {
        let s = ev.details.as_ref().map(Value::to_string).unwrap_or_default();
        assert!(!s.contains("secret-token-xyz"));
    }

    // 3. Destructive library deletion records library.deleted.
    let lib = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "Temp Movies".to_string(),
            media_type: MediaType::Movie,
            root_folders: vec![],
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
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
    let lib_del = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri(format!("/api/v1/libraries/{}", lib.id.as_i64()))
                .header("x-api-key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(lib_del.status(), StatusCode::NO_CONTENT);

    let lib_logs = runtime
        .iam
        .list_audit_logs(marquee_core::AuditLogFilter {
            event_type: Some("library.deleted".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(lib_logs.items.len(), 1);

    // 4a. CSRF rejection records security.csrf_rejected and is rate-limited on flood (burst 3).
    let wait_for_event = |event_type: &'static str| {
        let iam = runtime.iam.clone();
        async move {
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
            loop {
                let logs = iam
                    .list_audit_logs(marquee_core::AuditLogFilter {
                        event_type: Some(event_type.to_string()),
                        ..Default::default()
                    })
                    .await
                    .unwrap();
                if !logs.items.is_empty() || tokio::time::Instant::now() >= deadline {
                    return logs;
                }
                tokio::time::sleep(std::time::Duration::from_millis(15)).await;
            }
        }
    };

    for _ in 0..8 {
        let csrf_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/auth/logout")
                    .header(header::USER_AGENT, "CsrfFlood/1.0")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(csrf_resp.status(), StatusCode::FORBIDDEN);
    }
    let csrf_logs = wait_for_event("security.csrf_rejected").await;
    assert!(
        (1..=3).contains(&csrf_logs.items.len()),
        "expected 1..=3 rate-limited CSRF audit entries, got {}",
        csrf_logs.items.len()
    );

    // 4b. RBAC 403 denial records security.permission_denied with actor user_id.
    let (_summary, scoped_key) = runtime
        .auth
        .create_api_key(
            admin.user_id,
            "ReadOnly",
            Some(vec!["library.view".to_string()]),
        )
        .await
        .unwrap();
    let denied_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/iam/users")
                .header("x-api-key", &scoped_key)
                .header(header::USER_AGENT, "ScopedClient/1.0")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(denied_resp.status(), StatusCode::FORBIDDEN);

    let perm_logs = wait_for_event("security.permission_denied").await;
    assert_eq!(perm_logs.items.len(), 1);
    assert_eq!(
        perm_logs.items[0].user_id.as_deref(),
        Some(admin.user_id.to_string().as_str())
    );
    assert_eq!(
        perm_logs.items[0].user_agent.as_deref(),
        Some("ScopedClient/1.0")
    );

    // 4c. Auth rate-limit trigger records security.rate_limited.
    //     Send minimal JSON so the auth rate-limit middleware runs before Argon2id,
    //     avoiding slow debug hashing letting the GCRA token bucket refill on loaded CI runners.
    let mut saw_429 = false;
    for _ in 0..15 {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/auth/login")
                    .header("x-requested-with", "Marquee")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        if resp.status() == StatusCode::TOO_MANY_REQUESTS {
            saw_429 = true;
            break;
        }
    }
    assert!(saw_429, "expected auth rate limiter to return 429");

    let rl_logs = wait_for_event("security.rate_limited").await;
    assert_eq!(rl_logs.items.len(), 1);
}

