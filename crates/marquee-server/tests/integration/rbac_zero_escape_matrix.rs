//! Exhaustive CI Zero-Escape RBAC & Session-Isolation Matrix Test.
//!
//! Dynamically enumerates every `(method, path)` registered in `marquee_server::openapi_document()`
//! so any newly added `/api/v1/*` route must be explicitly classified and verified against:
//! 1. Unauthenticated callers (`401 Unauthorized` on every non-public route),
//! 2. Zero-permission authenticated sessions (`403 Forbidden` on every protected `GET`/`DELETE`),
//! 3. Unscoped Admin API keys (`403 Forbidden` on every `SessionUser`/`AdminSessionUser` route +
//!    proxy/CSP mutations in `PUT /settings/general`),
//! 4. `Viewer` sessions & narrow scoped API keys across tightened `/api/v1/*` and Arr v3 routes,
//! 5. Continuous Forward-Auth header re-validation (`FED-04`),
//! 6. Live SSE stream termination on revocation (`F-05` / `IAM-06`), and
//! 7. Arr v3 `403` security audit logging (`F-08`).

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

use marquee_core::{
    AuditContext, AuditLogFilter, CreateUserInput, SaveRoleInput, UpdateAuthSettingsInput,
};
use marquee_server::ProxyConfig;

use crate::common::{boot_admin_env, send, send_json};

/// Exact allowlist of intentionally unauthenticated `/api/v1/*` routes.
/// Adding a route here requires deliberate security review.
const PUBLIC_V1_ROUTES: &[(&str, &str)] = &[
    ("GET", "/api/v1/health"),
    ("GET", "/api/v1/auth/status"),
    ("GET", "/api/v1/auth/providers"),
    ("POST", "/api/v1/auth/setup"),
    ("POST", "/api/v1/auth/login"),
    ("POST", "/api/v1/auth/logout"),
    ("POST", "/api/v1/auth/forward"),
    ("POST", "/api/v1/auth/oidc/start"),
    ("POST", "/api/v1/auth/oidc/callback"),
    ("POST", "/api/v1/auth/plex/start"),
    ("POST", "/api/v1/auth/plex/poll"),
    ("POST", "/api/v1/auth/jellyfin/login"),
    ("POST", "/api/v1/auth/device/claim"),
    ("POST", "/api/v1/auth/device/code"),
    ("POST", "/api/v1/auth/device/poll"),
    ("POST", "/api/v1/auth/device/login"),
    ("POST", "/api/v1/auth/device/jellyfin/login"),
    ("POST", "/api/v1/auth/device/oidc/start"),
    ("POST", "/api/v1/auth/device/oidc/callback"),
    ("POST", "/api/v1/auth/device/plex/start"),
    ("POST", "/api/v1/auth/device/plex/poll"),
    ("POST", "/api/v1/auth/device/refresh"),
    ("GET", "/api/v1/mobile/handshake"),
    ("GET", "/api/v1/auth/invites/{code}"),
    ("POST", "/api/v1/auth/invites/{code}/accept-local"),
    ("POST", "/api/v1/auth/invites/{code}/plex/start"),
    ("POST", "/api/v1/auth/invites/{code}/plex/poll"),
];

/// Exact allowlist of authenticated self-service `/api/v1/*` routes that intentionally require
/// authentication without an additional RBAC permission.
const SELF_SERVICE_V1_ROUTES: &[(&str, &str)] = &[
    ("GET", "/api/v1/auth/me"),
    ("GET", "/api/v1/auth/me/preferences"),
    ("PUT", "/api/v1/auth/me/preferences"),
    ("POST", "/api/v1/auth/device/pair"),
    ("POST", "/api/v1/auth/device/approve"),
    ("POST", "/api/v1/auth/device/logout"),
    ("GET", "/api/v1/mobile/home"),
    ("GET", "/api/v1/mobile/inbox"),
    ("POST", "/api/v1/mobile/inbox/read"),
    ("GET", "/api/v1/mobile/devices"),
    ("POST", "/api/v1/mobile/devices"),
    ("PATCH", "/api/v1/mobile/devices/{id}"),
    ("DELETE", "/api/v1/mobile/devices/{id}"),
    ("POST", "/api/v1/mobile/devices/{id}/test"),
    ("GET", "/api/v1/mobile/preferences"),
    ("PUT", "/api/v1/mobile/preferences"),
    ("DELETE", "/api/v1/mobile/live-activities/{id}"),
    ("POST", "/api/v1/auth/change-password"),
    ("GET", "/api/v1/account/plex"),
    ("POST", "/api/v1/account/plex/start"),
    ("POST", "/api/v1/account/plex/poll"),
    ("DELETE", "/api/v1/account/plex"),
    ("GET", "/api/v1/account/request-preferences"),
    ("PUT", "/api/v1/account/request-preferences"),
    ("GET", "/api/v1/account/rewind"),
    ("GET", "/api/v1/account/lists"),
    ("PUT", "/api/v1/account/lists/shared/{id}/visibility"),
    ("GET", "/api/v1/security/api-keys"),
    ("POST", "/api/v1/security/api-keys"),
    ("PATCH", "/api/v1/security/api-keys/{id}"),
    ("DELETE", "/api/v1/security/api-keys/{id}"),
    ("GET", "/api/v1/security/sessions"),
    ("POST", "/api/v1/security/sessions/revoke-others"),
    ("DELETE", "/api/v1/security/sessions/{id}"),
    ("GET", "/api/v1/system/changelog"),
    ("GET", "/api/v1/events"),
];

/// Every `/api/v1/*` route enforced via `SessionUser` or `AdminSessionUser` (must reject even an
/// unscoped Admin API key with `403 Forbidden`).
const SESSION_ONLY_V1_ROUTES: &[(&str, &str)] = &[
    ("PUT", "/api/v1/auth/me/preferences"),
    ("POST", "/api/v1/auth/device/pair"),
    ("POST", "/api/v1/auth/device/approve"),
    ("POST", "/api/v1/auth/device/logout"),
    ("POST", "/api/v1/mobile/inbox/read"),
    ("GET", "/api/v1/mobile/devices"),
    ("POST", "/api/v1/mobile/devices"),
    ("PATCH", "/api/v1/mobile/devices/{id}"),
    ("DELETE", "/api/v1/mobile/devices/{id}"),
    ("POST", "/api/v1/mobile/devices/{id}/test"),
    ("GET", "/api/v1/mobile/preferences"),
    ("PUT", "/api/v1/mobile/preferences"),
    ("POST", "/api/v1/mobile/live-activities"),
    ("DELETE", "/api/v1/mobile/live-activities/{id}"),
    ("POST", "/api/v1/auth/change-password"),
    ("GET", "/api/v1/account/plex"),
    ("POST", "/api/v1/account/plex/start"),
    ("POST", "/api/v1/account/plex/poll"),
    ("DELETE", "/api/v1/account/plex"),
    ("PUT", "/api/v1/account/request-preferences"),
    ("GET", "/api/v1/account/mdblist"),
    ("PUT", "/api/v1/account/mdblist"),
    ("DELETE", "/api/v1/account/mdblist"),
    ("POST", "/api/v1/account/mdblist/sync"),
    ("GET", "/api/v1/account/trakt"),
    ("POST", "/api/v1/account/trakt/start"),
    ("POST", "/api/v1/account/trakt/poll"),
    ("PUT", "/api/v1/account/trakt"),
    ("DELETE", "/api/v1/account/trakt"),
    ("POST", "/api/v1/account/trakt/sync"),
    ("GET", "/api/v1/account/lists"),
    ("POST", "/api/v1/account/lists"),
    ("GET", "/api/v1/account/lists/{id}"),
    ("PUT", "/api/v1/account/lists/{id}"),
    ("DELETE", "/api/v1/account/lists/{id}"),
    ("POST", "/api/v1/account/lists/test"),
    ("POST", "/api/v1/account/lists/{id}/sync"),
    ("GET", "/api/v1/account/lists/oauth/providers"),
    ("POST", "/api/v1/account/lists/providers/{provider}/oauth/start"),
    ("POST", "/api/v1/account/lists/providers/{provider}/oauth/poll"),
    ("POST", "/api/v1/account/lists/providers/mdblist/browse"),
    ("POST", "/api/v1/account/lists/providers/trakt/browse"),
    ("PUT", "/api/v1/account/lists/shared/{id}/visibility"),
    ("POST", "/api/v1/import-lists/multi-user-sharing"),
    ("POST", "/api/v1/subtitles/providers"),
    ("PUT", "/api/v1/subtitles/providers/{id}"),
    ("DELETE", "/api/v1/subtitles/providers/{id}"),
    ("POST", "/api/v1/subtitles/providers/test"),
    ("GET", "/api/v1/import-lists/oauth/providers"),
    ("POST", "/api/v1/import-lists/providers/{provider}/oauth/start"),
    ("POST", "/api/v1/import-lists/providers/{provider}/oauth/poll"),
    ("GET", "/api/v1/calendar/feed-token"),
    ("POST", "/api/v1/calendar/feed-token/rotate"),
    ("POST", "/api/v1/discover/matchmaker/rooms"),
    ("GET", "/api/v1/discover/matchmaker/rooms/{code}"),
    ("POST", "/api/v1/discover/matchmaker/rooms/{code}/join"),
    ("POST", "/api/v1/discover/matchmaker/rooms/{code}/vote"),
    ("POST", "/api/v1/discover/matchmaker/rooms/{code}/leave"),
    ("GET", "/api/v1/iam/roles"),
    ("POST", "/api/v1/iam/roles"),
    ("PATCH", "/api/v1/iam/roles/{id}"),
    ("DELETE", "/api/v1/iam/roles/{id}"),
    ("GET", "/api/v1/iam/roles/request-policies"),
    ("GET", "/api/v1/iam/roles/{id}/request-policy"),
    ("PUT", "/api/v1/iam/roles/{id}/request-policy"),
    ("GET", "/api/v1/iam/users"),
    ("POST", "/api/v1/iam/users"),
    ("GET", "/api/v1/iam/users/{id}"),
    ("PATCH", "/api/v1/iam/users/{id}"),
    ("DELETE", "/api/v1/iam/users/{id}"),
    ("PUT", "/api/v1/iam/users/{id}/overrides"),
    ("GET", "/api/v1/iam/users/request-policies"),
    ("GET", "/api/v1/iam/users/{id}/request-policy"),
    ("PUT", "/api/v1/iam/users/{id}/request-policy"),
    ("GET", "/api/v1/iam/users/{id}/sessions"),
    ("DELETE", "/api/v1/iam/users/{id}/identities/{identity_id}"),
    ("GET", "/api/v1/invites/email-status"),
    ("GET", "/api/v1/invites"),
    ("POST", "/api/v1/invites"),
    ("DELETE", "/api/v1/invites/{id}"),
    ("POST", "/api/v1/issues/{id}/replace"),
    ("POST", "/api/v1/downloads/orphans/delete"),
    ("PUT", "/api/v1/downloads/orphans/config"),
    ("POST", "/api/v1/media-servers/plex/pin"),
    ("POST", "/api/v1/media-servers/plex/pin/{pin_id}"),
    ("GET", "/api/v1/security/api-keys"),
    ("POST", "/api/v1/security/api-keys"),
    ("PATCH", "/api/v1/security/api-keys/{id}"),
    ("DELETE", "/api/v1/security/api-keys/{id}"),
    ("GET", "/api/v1/security/audit-logs"),
    ("GET", "/api/v1/security/sessions"),
    ("POST", "/api/v1/security/sessions/revoke-others"),
    ("DELETE", "/api/v1/security/sessions/{id}"),
    ("GET", "/api/v1/settings/auth"),
    ("PUT", "/api/v1/settings/auth"),
    ("POST", "/api/v1/settings/auth/oidc/test"),
    ("POST", "/api/v1/settings/auth/jellyfin/test"),
    ("POST", "/api/v1/settings/auth/plex/users"),
    ("GET", "/api/v1/settings/auth/jellyfin/users"),
    ("POST", "/api/v1/settings/auth/providers/{provider}/users/grant"),
    ("DELETE", "/api/v1/settings/auth/providers/{provider}/users/{external_id}"),
    ("PUT", "/api/v1/settings/email"),
    ("POST", "/api/v1/settings/email/test"),
    ("GET", "/api/v1/settings/mobile"),
    ("PUT", "/api/v1/settings/mobile"),
    ("GET", "/api/v1/system/backups/{filename}/download"),
    ("DELETE", "/api/v1/system/backups/{filename}"),
    ("POST", "/api/v1/system/backups/{filename}/restore"),
    ("POST", "/api/v1/system/backups/{filename}/stage-db-restore"),
    ("DELETE", "/api/v1/system/backups/staged-db-restore"),
    ("POST", "/api/v1/system/backups/restore-upload"),
    ("POST", "/api/v1/system/migrations/arr/inspect"),
    ("POST", "/api/v1/system/migrations/arr/preview"),
    ("POST", "/api/v1/system/migrations/arr/start"),
    ("DELETE", "/api/v1/system/artwork/cache"),
    ("GET", "/api/v1/system/outbox/dead"),
    ("POST", "/api/v1/system/outbox/dead/{id}/replay"),
    ("DELETE", "/api/v1/system/outbox/dead/{id}"),
    ("PUT", "/api/v1/media-management/config"),
    ("POST", "/api/v1/media-management/recycle-bin/cleanup"),
    ("POST", "/api/v1/retention/rules"),
    ("PUT", "/api/v1/retention/rules/{id}"),
    ("DELETE", "/api/v1/retention/rules/{id}"),
    ("POST", "/api/v1/retention/evaluate"),
    ("POST", "/api/v1/retention/execute"),
];

fn materialize_path(template: &str) -> String {
    let dummy_uuid = Uuid::nil().to_string();
    let uuid_id_path = template.starts_with("/api/v1/iam/users/")
        || template.starts_with("/api/v1/security/sessions/")
        || template.starts_with("/api/v1/security/api-keys/");

    let mut out = template.to_string();
    if uuid_id_path {
        out = out.replace("{id}", &dummy_uuid);
    } else {
        out = out.replace("{id}", "999999");
    }
    out = out
        .replace("{identity_id}", "999999")
        .replace("{code}", "nonexistentcode")
        .replace("{media_type}", "movie")
        .replace("{tmdb_id}", "550")
        .replace("{filename}", "nonexistent.log")
        .replace("{task_key}", "session_cleanup")
        .replace("{provider}", "plex")
        .replace("{external_id}", "ext-1")
        .replace("{pin_id}", "999999")
        .replace("{client_id}", "1")
        .replace("{target_id}", "999999")
        .replace("{media_item_id}", "999999")
        .replace("{library_id}", "999999")
        .replace("{version_target_id}", "999999")
        .replace("{media_file_id}", "999999")
        .replace("{issue_id}", "999999")
        .replace("{season_number}", "1")
        .replace("{kind}", "poster");
    assert!(
        !out.contains('{'),
        "unhandled OpenAPI path template parameter in '{template}' -> '{out}'"
    );
    match template {
        "/api/v1/requests/options" => format!("{out}?media_type=movie&tmdb_id=550"),
        _ => out,
    }
}

fn collect_openapi_routes() -> BTreeSet<(String, String)> {
    let doc = marquee_server::openapi_document();
    let mut routes = BTreeSet::new();
    for (path, item) in &doc.paths.paths {
        for (method, present) in [
            ("GET", item.get.is_some()),
            ("POST", item.post.is_some()),
            ("PUT", item.put.is_some()),
            ("PATCH", item.patch.is_some()),
            ("DELETE", item.delete.is_some()),
        ] {
            if present {
                routes.insert((method.to_string(), path.clone()));
            }
        }
    }
    routes
}

#[tokio::test]
async fn exhaustive_v1_route_auth_matrix_and_session_isolation() {
    let (_dir, runtime, app, admin, admin_key) =
        boot_admin_env("rbac_matrix_v1.sqlite", ProxyConfig::default()).await;

    let all_routes = collect_openapi_routes();
    assert!(
        all_routes.len() >= 300,
        "expected >= 300 OpenAPI routes, got {}",
        all_routes.len()
    );

    let public_set: BTreeSet<(String, String)> = PUBLIC_V1_ROUTES
        .iter()
        .map(|(m, p)| ((*m).to_string(), (*p).to_string()))
        .collect();
    let self_service_set: BTreeSet<(String, String)> = SELF_SERVICE_V1_ROUTES
        .iter()
        .map(|(m, p)| ((*m).to_string(), (*p).to_string()))
        .collect();
    let session_only_set: BTreeSet<(String, String)> = SESSION_ONLY_V1_ROUTES
        .iter()
        .map(|(m, p)| ((*m).to_string(), (*p).to_string()))
        .collect();

    // Every allowlisted route must actually exist in OpenAPI (no stale entries).
    for pair in public_set
        .iter()
        .chain(self_service_set.iter())
        .chain(session_only_set.iter())
    {
        assert!(
            all_routes.contains(pair),
            "route allowlist contains route missing from OpenAPI: {} {}",
            pair.0,
            pair.1
        );
    }

    // Create a zero-permission user and interactive session.
    let empty_role = runtime
        .iam
        .create_role(
            SaveRoleInput {
                name: "ZeroPerms".to_string(),
                description: Some("No permissions".to_string()),
                permissions: Vec::new(),
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let _zero_user = runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "zero_user".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("ZeroPass123!".to_string())),
                role_ids: vec![empty_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let (_, zero_session) = runtime
        .auth
        .login_local("zero_user", "ZeroPass123!", None, None)
        .await
        .unwrap();
    let zero_cookie = format!("marquee_v2_session={zero_session}");

    // 1. EVERY non-public route in OpenAPI must reject unauthenticated callers with 401.
    for (method_str, template) in &all_routes {
        if public_set.contains(&(method_str.clone(), template.clone())) {
            continue;
        }
        let method = Method::from_bytes(method_str.as_bytes()).unwrap();
        let uri = materialize_path(template);
        let body = if matches!(method, Method::POST | Method::PUT | Method::PATCH) {
            Some(json!({}))
        } else {
            None
        };
        let (st, _, _) = send(&app, method, &uri, &[("X-Requested-With", "Marquee")], body).await;
        assert_eq!(
            st, StatusCode::UNAUTHORIZED,
            "unauthenticated caller MUST receive 401 on {method_str} {template} (uri={uri})"
        );
    }

    // 2. EVERY protected GET, POST, PUT, PATCH, and DELETE route must reject a zero-permission
    //    session with 403 Forbidden (before body deserialization or handler side effects).
    for (method_str, template) in &all_routes {
        if public_set.contains(&(method_str.clone(), template.clone()))
            || self_service_set.contains(&(method_str.clone(), template.clone()))
        {
            continue;
        }
        let method = Method::from_bytes(method_str.as_bytes()).unwrap();
        let uri = materialize_path(template);
        let body = if template == "/api/v1/downloads/queue/bulk" {
            Some(json!({ "items": [] }))
        } else if matches!(method, Method::POST | Method::PUT | Method::PATCH) {
            Some(json!({}))
        } else {
            None
        };
        let (st, _, resp) = send(
            &app,
            method,
            &uri,
            &[("Cookie", &zero_cookie), ("X-Requested-With", "Marquee")],
            body,
        )
        .await;
        assert_eq!(
            st, StatusCode::FORBIDDEN,
            "zero-permission session MUST receive 403 on {method_str} {template} (uri={uri}, body={resp})"
        );
    }

    // 3. EVERY SessionUser / AdminSessionUser route MUST reject even an unscoped Admin API key with 403.
    for (method_str, template) in &session_only_set {
        let method = Method::from_bytes(method_str.as_bytes()).unwrap();
        let uri = materialize_path(template);
        let body = if matches!(method, Method::POST | Method::PUT | Method::PATCH) {
            Some(json!({}))
        } else {
            None
        };
        let (st, resp) = send_json(&app, method, &uri, Some(&admin_key), body).await;
        assert_eq!(
            st, StatusCode::FORBIDDEN,
            "Admin API key MUST receive 403 on session-only route {method_str} {template} (uri={uri}, body={resp})"
        );
    }

    // 4. PUT /api/v1/settings/general blocks proxy/CSP/public_url mutations via API key (`F-10`),
    //    while allowing non-security general fields like instance_name.
    let current_general = runtime.settings.get_general().await.unwrap();
    for (label, mut_fn) in [
        (
            "public_url",
            Box::new(|g: &mut marquee_core::GeneralSettings| {
                g.public_url = "https://hijack.example.com".to_string();
            }) as Box<dyn Fn(&mut marquee_core::GeneralSettings)>,
        ),
        (
            "trusted_proxies",
            Box::new(|g: &mut marquee_core::GeneralSettings| {
                g.trusted_proxies = vec!["10.0.0.0/8".to_string()];
            }),
        ),
        (
            "frame_ancestors",
            Box::new(|g: &mut marquee_core::GeneralSettings| {
                g.frame_ancestors = "'self' https://evil.example.com".to_string();
            }),
        ),
    ] {
        let mut next = current_general.clone();
        mut_fn(&mut next);
        let (st, resp) = send_json(
            &app,
            Method::PUT,
            "/api/v1/settings/general",
            Some(&admin_key),
            Some(serde_json::to_value(&next).unwrap()),
        )
        .await;
        assert_eq!(
            st, StatusCode::FORBIDDEN,
            "Admin API key must be rejected when mutating {label} in general settings: {resp}"
        );
    }
    let mut harmless = current_general.clone();
    harmless.instance_name = "Marquee Matrix".to_string();
    let (st, resp) = send_json(
        &app,
        Method::PUT,
        "/api/v1/settings/general",
        Some(&admin_key),
        Some(serde_json::to_value(&harmless).unwrap()),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "harmless general update failed: {resp}");
}

#[tokio::test]
async fn viewer_and_scoped_keys_cannot_escape_v1_or_arr_v3_and_emit_audit_logs() {
    let (_dir, runtime, app, admin, _admin_key) =
        boot_admin_env("rbac_matrix_tiers.sqlite", ProxyConfig::default()).await;

    let roles = runtime.iam.list_roles().await.unwrap();
    let viewer_role = roles.iter().find(|r| r.name == "Viewer").unwrap();
    let viewer = runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "matrix_viewer".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("ViewerPass123!".to_string())),
                role_ids: vec![viewer_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let (_, viewer_session) = runtime
        .auth
        .login_local("matrix_viewer", "ViewerPass123!", None, None)
        .await
        .unwrap();
    let viewer_cookie = format!("marquee_v2_session={viewer_session}");
    let viewer_headers = [
        ("Cookie", viewer_cookie.as_str()),
        ("X-Requested-With", "Marquee"),
    ];

    // 1. Narrow scoped API keys cannot escape Arr v3 tightened endpoints (`F-07`) and emit audit logs (`F-08`).
    //    Run before the Viewer burst so the per-IP security audit rate limiter records Arr v3 denials.
    let (_, lib_view_key) = runtime
        .auth
        .create_api_key(
            admin.user_id,
            "LibViewOnly",
            Some(vec!["library.view".to_string()]),
        )
        .await
        .unwrap();
    let (_, queue_view_key) = runtime
        .auth
        .create_api_key(
            admin.user_id,
            "QueueViewOnly",
            Some(vec!["queue.view".to_string()]),
        )
        .await
        .unwrap();

    for (key_label, key, method, uri, body) in [
        ("queue.view", &queue_view_key, Method::GET, "/radarr/api/v3/release", None),
        (
            "queue.view",
            &queue_view_key,
            Method::POST,
            "/radarr/api/v3/release/push",
            Some(json!({
                "title": "Dune.Part.Two.2024.2160p.WEB-DL.x265-GRP",
                "downloadUrl": "https://indexer.example/download/123",
                "protocol": "torrent"
            })),
        ),
        ("library.view", &lib_view_key, Method::GET, "/radarr/api/v3/delayprofile", None),
        ("library.view", &lib_view_key, Method::GET, "/radarr/api/v3/releaseprofile", None),
        ("library.view", &lib_view_key, Method::GET, "/radarr/api/v3/exclusions", None),
        ("library.view", &lib_view_key, Method::GET, "/radarr/api/v3/rename", None),
        (
            "library.view",
            &lib_view_key,
            Method::POST,
            "/radarr/api/v3/rootfolder",
            Some(json!({ "path": "/tmp/nope" })),
        ),
        (
            "library.view",
            &lib_view_key,
            Method::POST,
            "/api/v1/import-lists/providers/trakt/browse",
            Some(json!({ "scope": "trending" })),
        ),
        (
            "library.view",
            &lib_view_key,
            Method::POST,
            "/api/v1/settings/metadata/trakt/test",
            Some(json!({})),
        ),
        (
            "library.view",
            &lib_view_key,
            Method::POST,
            "/api/v1/settings/metadata/tvdb/test",
            Some(json!({})),
        ),
        (
            "library.view",
            &lib_view_key,
            Method::PUT,
            "/api/v1/settings/metadata",
            Some(json!({
                "use_marquee_relay": false,
                "language": "en-US",
                "region": "US",
                "include_adult": false,
                "prefer_english_titles": true,
                "default_episode_ordering": "tvdb_aired",
                "anime_mapping_sync_enabled": true
            })),
        ),
    ] {
        let (st, resp) = send_json(&app, method.clone(), uri, Some(key), body).await;
        assert_eq!(
            st, StatusCode::FORBIDDEN,
            "narrow {key_label} key must be denied on Arr v3 {method} {uri}: {resp}"
        );
    }

    // Wait briefly for the background security audit logger to flush Arr v3 permission_denied rows.
    let mut found_arr_audit = false;
    for _ in 0..20 {
        let logs = runtime
            .iam
            .list_audit_logs(AuditLogFilter {
                event_type: Some("security.permission_denied".to_string()),
                ..Default::default()
            })
            .await
            .unwrap();
        if logs.items.iter().any(|l| {
            l.details
                .as_ref()
                .and_then(|d| d.get("path"))
                .and_then(Value::as_str)
                .is_some_and(|p| p.contains("/api/v3/"))
        }) {
            found_arr_audit = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        found_arr_audit,
        "Arr v3 403 denials must record security.permission_denied in audit_logs (F-08)"
    );

    // 2. Viewer session cannot mutate watchlists (`F-12`), link MDBList (`F-01`), or access import lists (`F-02`).
    for (method, uri, body) in [
        (
            Method::POST,
            "/api/v1/watchlist",
            Some(json!({ "media_type": "movie", "tmdb_id": 550, "title": "Fight Club" })),
        ),
        (Method::DELETE, "/api/v1/watchlist/movie/550", None),
        (Method::POST, "/api/v1/watchlist/sync", None),
        (Method::GET, "/api/v1/account/mdblist", None),
        (
            Method::PUT,
            "/api/v1/account/mdblist",
            Some(json!({ "api_key": "secret-key" })),
        ),
        (Method::DELETE, "/api/v1/account/mdblist", None),
        (Method::POST, "/api/v1/account/mdblist/sync", None),
        (Method::GET, "/api/v1/account/trakt", None),
        (Method::POST, "/api/v1/account/trakt/start", None),
        (
            Method::POST,
            "/api/v1/account/trakt/poll",
            Some(json!({ "poll_id": "nonexistent" })),
        ),
        (
            Method::PUT,
            "/api/v1/account/trakt",
            Some(json!({ "auto_request_enabled": true })),
        ),
        (Method::DELETE, "/api/v1/account/trakt", None),
        (Method::POST, "/api/v1/account/trakt/sync", None),
        (
            Method::POST,
            "/api/v1/import-lists/multi-user-sharing",
            Some(json!({ "mode": "admin_only" })),
        ),
        (Method::GET, "/api/v1/import-lists/multi-user-status", None),
        (Method::GET, "/api/v1/import-lists", None),
        (
            Method::POST,
            "/api/v1/import-lists/providers/mdblist/browse",
            Some(json!({ "scope": "top" })),
        ),
        (
            Method::POST,
            "/api/v1/import-lists/providers/trakt/browse",
            Some(json!({ "scope": "trending" })),
        ),
        (
            Method::POST,
            "/api/v1/settings/metadata/trakt/test",
            Some(json!({})),
        ),
        (
            Method::POST,
            "/api/v1/settings/metadata/tvdb/test",
            Some(json!({})),
        ),
        (
            Method::PUT,
            "/api/v1/settings/metadata",
            Some(json!({
                "use_marquee_relay": false,
                "language": "en-US",
                "region": "US",
                "include_adult": false,
                "prefer_english_titles": true,
                "default_episode_ordering": "tvdb_aired",
                "anime_mapping_sync_enabled": true
            })),
        ),
        (Method::POST, "/api/v1/import-lists/providers/trakt/oauth/start", None),
        (
            Method::POST,
            "/api/v1/import-lists/providers/trakt/oauth/poll",
            Some(json!({ "poll_id": "nonexistent" })),
        ),
        (Method::POST, "/api/v1/import-lists/sync-all", None),
        (Method::GET, "/api/v1/account/lists/1", None),
        (
            Method::POST,
            "/api/v1/account/lists/test",
            Some(json!({ "provider": "trakt", "config": { "list_kind": "chart", "chart": "trending" } })),
        ),
        (Method::GET, "/api/v1/account/lists/oauth/providers", None),
        (
            Method::POST,
            "/api/v1/account/lists/providers/trakt/oauth/start",
            None,
        ),
        (
            Method::POST,
            "/api/v1/account/lists/providers/trakt/oauth/poll",
            Some(json!({ "poll_id": "nonexistent" })),
        ),
        (
            Method::POST,
            "/api/v1/account/lists/providers/mdblist/browse",
            Some(json!({ "scope": "top" })),
        ),
        (
            Method::POST,
            "/api/v1/account/lists/providers/trakt/browse",
            Some(json!({ "scope": "trending" })),
        ),
        (Method::GET, "/api/v1/system/backups/staged-db-restore", None),
        (
            Method::POST,
            "/api/v1/system/backups/snap.sqlite/stage-db-restore",
            None,
        ),
        (Method::DELETE, "/api/v1/system/backups/staged-db-restore", None),
    ] {
        let (st, _, resp) = send(&app, method.clone(), uri, &viewer_headers, body).await;
        assert_eq!(
            st, StatusCode::FORBIDDEN,
            "Viewer must be denied on {method} {uri}: {resp}"
        );
    }
    assert!(!viewer.id.to_string().is_empty());
}

#[tokio::test]
async fn forward_auth_continuous_header_revalidation_and_live_sse_revocation() {
    let mut proxy = ProxyConfig::default();
    proxy.trusted_proxies = vec!["127.0.0.1/32".parse().unwrap()];
    let (_dir, runtime, app, admin, _admin_key) =
        boot_admin_env("rbac_matrix_fa_sse.sqlite", proxy).await;

    // Enable Forward-Auth with auto-provisioning.
    let mut auth_cfg = runtime.settings.get_auth().await.unwrap().settings;
    auth_cfg.forward_auth.enabled = true;
    auth_cfg.forward_auth.auto_provision = true;
    auth_cfg.forward_auth.user_header = "Remote-User".to_string();
    runtime
        .settings
        .update_auth(UpdateAuthSettingsInput {
            settings: auth_cfg,
            oidc_client_secret: None,
        })
        .await
        .unwrap();

    let trusted_peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)), 42001);
    let untrusted_peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 9)), 42002);

    let login_fa = || async {
        let mut req = Request::builder()
            .method(Method::POST)
            .uri("/api/v1/auth/forward")
            .header("X-Requested-With", "Marquee")
            .header("Remote-User", "fa_alice")
            .body(Body::empty())
            .unwrap();
        req.extensions_mut().insert(ConnectInfo(trusted_peer));
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        res.headers()
            .get(header::SET_COOKIE)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(';').next())
            .unwrap()
            .to_string()
    };

    // 1. Valid Forward-Auth session succeeds when trusted proxy sends matching Remote-User.
    let cookie1 = login_fa().await;
    let mut ok_req = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/auth/me")
        .header(header::COOKIE, &cookie1)
        .header("Remote-User", "fa_alice")
        .body(Body::empty())
        .unwrap();
    ok_req.extensions_mut().insert(ConnectInfo(trusted_peer));
    let ok_res = app.clone().oneshot(ok_req).await.unwrap();
    assert_eq!(ok_res.status(), StatusCode::OK);

    // 2. Missing Remote-User immediately fails 401 and revokes cookie1 (`FED-04`).
    let mut missing_req = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/auth/me")
        .header(header::COOKIE, &cookie1)
        .body(Body::empty())
        .unwrap();
    missing_req.extensions_mut().insert(ConnectInfo(trusted_peer));
    let missing_res = app.clone().oneshot(missing_req).await.unwrap();
    assert_eq!(missing_res.status(), StatusCode::UNAUTHORIZED);

    // Replaying cookie1 EVEN WITH Remote-User restored must still fail 401 because it was revoked.
    let mut replay_req = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/auth/me")
        .header(header::COOKIE, &cookie1)
        .header("Remote-User", "fa_alice")
        .body(Body::empty())
        .unwrap();
    replay_req.extensions_mut().insert(ConnectInfo(trusted_peer));
    let replay_res = app.clone().oneshot(replay_req).await.unwrap();
    assert_eq!(replay_res.status(), StatusCode::UNAUTHORIZED);

    // 3. Mismatched Remote-User immediately fails 401 and revokes cookie2.
    let cookie2 = login_fa().await;
    let mut mismatch_req = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/auth/me")
        .header(header::COOKIE, &cookie2)
        .header("Remote-User", "fa_bob")
        .body(Body::empty())
        .unwrap();
    mismatch_req
        .extensions_mut()
        .insert(ConnectInfo(trusted_peer));
    assert_eq!(
        app.clone().oneshot(mismatch_req).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );

    // 4. Forward-Auth session arriving from untrusted peer IP immediately fails 401 and revokes cookie3.
    let cookie3 = login_fa().await;
    let mut untrusted_req = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/auth/me")
        .header(header::COOKIE, &cookie3)
        .header("Remote-User", "fa_alice")
        .body(Body::empty())
        .unwrap();
    untrusted_req
        .extensions_mut()
        .insert(ConnectInfo(untrusted_peer));
    assert_eq!(
        app.clone().oneshot(untrusted_req).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );

    // 5. Live SSE stream terminates immediately when its API key is revoked (`F-05` / `IAM-06`).
    let (key_summary, sse_api_key) = runtime
        .auth
        .create_api_key(
            admin.user_id,
            "SSE Revoke Test",
            Some(vec!["library.view".to_string()]),
        )
        .await
        .unwrap();
    let sse_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/events")
                .header("X-Api-Key", &sse_api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(sse_res.status(), StatusCode::OK);
    let mut sse_body = sse_res.into_body();
    // Publish a library event to verify the stream is actively subscribed and delivering frames.
    runtime.events.publish(marquee_core::DomainEvent::MediaUpdated {
        media_item_id: marquee_domain::MediaItemId::new(1),
        reason: "matrix-sse-probe".to_string(),
    });
    let first_frame = tokio::time::timeout(Duration::from_secs(2), sse_body.frame())
        .await
        .expect("expected live SSE event frame");
    assert!(first_frame.is_some());

    // Revoke the API key; SSE stream must terminate promptly (returning None / EOF).
    runtime
        .auth
        .delete_api_key(admin.user_id, key_summary.id)
        .await
        .unwrap();
    let drain = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(frame) = sse_body.frame().await {
            assert!(frame.is_ok());
        }
    })
    .await;
    assert!(
        drain.is_ok(),
        "active SSE stream must close promptly after API key revocation"
    );
}

#[tokio::test]
async fn step1_hardening_regressions_subpath_csrf_fa_groups_idp_roles_import_lists_unicode_audit() {
    // 1. Subpath CSRF guard: under PUBLIC_URL subpath `/sub`, a spoofed `X-Api-Key` header without
    //    `X-Requested-With: Marquee` must STILL fail CSRF on session-only routes like `/sub/api/v1/auth/logout`.
    let mut sub_proxy = ProxyConfig::default();
    sub_proxy.base_path = "/sub".to_string();
    sub_proxy.mounted_base_path = "/sub".to_string();
    let (_sub_dir, sub_runtime, sub_app, _sub_admin, _sub_key) =
        boot_admin_env("rbac_subpath_csrf.sqlite", sub_proxy).await;
    let (_, sub_session) = sub_runtime
        .auth
        .login_local("admin", "StrongPassword123!", None, None)
        .await
        .unwrap();
    let sub_cookie = format!("marquee_v2_session={sub_session}");
    let (st_sub_csrf, _, _) = send(
        &sub_app,
        Method::POST,
        "/sub/api/v1/auth/logout",
        &[("Cookie", &sub_cookie), ("X-Api-Key", "spoofed-bypass-attempt")],
        None,
    )
    .await;
    assert_eq!(
        st_sub_csrf,
        StatusCode::FORBIDDEN,
        "subpath session-only mutation must reject spoofed X-Api-Key without X-Requested-With"
    );

    // 2. Forward-Auth live group demotion (`FED-04`) + IdP role non-cloning on IAM user edit.
    let mut proxy = ProxyConfig::default();
    proxy.trusted_proxies = vec!["127.0.0.1/32".parse().unwrap()];
    let (_dir, runtime, app, admin, _admin_key) =
        boot_admin_env("rbac_step1_regressions.sqlite", proxy).await;

    let mut auth_cfg = runtime.settings.get_auth().await.unwrap().settings;
    auth_cfg.forward_auth.enabled = true;
    auth_cfg.forward_auth.auto_provision = true;
    auth_cfg.forward_auth.user_header = "Remote-User".to_string();
    auth_cfg.forward_auth.groups_header = "Remote-Groups".to_string();
    auth_cfg
        .forward_auth
        .group_role_map
        .insert("admins".to_string(), "Admin".to_string());
    runtime
        .settings
        .update_auth(UpdateAuthSettingsInput {
            settings: auth_cfg,
            oidc_client_secret: None,
        })
        .await
        .unwrap();

    let trusted_peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)), 42100);
    let mut fa_login_req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/auth/forward")
        .header("X-Requested-With", "Marquee")
        .header("Remote-User", "fa_mod")
        .header("Remote-Groups", "admins")
        .body(Body::empty())
        .unwrap();
    fa_login_req
        .extensions_mut()
        .insert(ConnectInfo(trusted_peer));
    let fa_login_res = app.clone().oneshot(fa_login_req).await.unwrap();
    assert_eq!(fa_login_res.status(), StatusCode::OK);
    let fa_cookie = fa_login_res
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(';').next())
        .unwrap()
        .to_string();

    // Matching group header succeeds.
    let mut fa_ok_req = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/auth/me")
        .header(header::COOKIE, &fa_cookie)
        .header("Remote-User", "fa_mod")
        .header("Remote-Groups", "admins")
        .body(Body::empty())
        .unwrap();
    fa_ok_req.extensions_mut().insert(ConnectInfo(trusted_peer));
    let fa_ok_res = app.clone().oneshot(fa_ok_req).await.unwrap();
    assert_eq!(fa_ok_res.status(), StatusCode::OK);

    // IdP role non-cloning: editing fa_mod and passing their IdP-synced Admin role ID must NOT
    // duplicate it as `source = "manual"`.
    let (_, admin_session) = runtime
        .auth
        .login_local("admin", "StrongPassword123!", None, None)
        .await
        .unwrap();
    let admin_cookie = format!("marquee_v2_session={admin_session}");
    let users = runtime.iam.list_users().await.unwrap();
    let fa_user = users.iter().find(|u| u.username == "fa_mod").unwrap();
    let admin_role_id = fa_user
        .role_assignments
        .iter()
        .find(|ra| ra.source == "forward_auth" && ra.role_name == "Admin")
        .expect("fa_mod must hold forward_auth-synced Admin role")
        .role_id;
    let (st_patch, _, patch_body) = send(
        &app,
        Method::PATCH,
        &format!("/api/v1/iam/users/{}", fa_user.id),
        &[("Cookie", &admin_cookie), ("X-Requested-With", "Marquee")],
        Some(json!({ "role_ids": [admin_role_id] })),
    )
    .await;
    assert_eq!(st_patch, StatusCode::OK, "patching fa_mod failed: {patch_body}");
    let assignments = patch_body["role_assignments"]
        .as_array()
        .expect("role_assignments array");
    assert_eq!(
        assignments
            .iter()
            .filter(|a| a["role_id"] == json!(admin_role_id))
            .count(),
        1,
        "IdP-synced role must NOT be cloned into manual assignment: {patch_body}"
    );
    assert_eq!(assignments[0]["source"].as_str(), Some("forward_auth"));

    // Demoting Remote-Groups on the proxy immediately invalidates the live Forward-Auth session (`FED-04`).
    let mut fa_demoted_req = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/auth/me")
        .header(header::COOKIE, &fa_cookie)
        .header("Remote-User", "fa_mod")
        .header("Remote-Groups", "viewers")
        .body(Body::empty())
        .unwrap();
    fa_demoted_req
        .extensions_mut()
        .insert(ConnectInfo(trusted_peer));
    assert_eq!(
        app.clone().oneshot(fa_demoted_req).await.unwrap().status(),
        StatusCode::UNAUTHORIZED,
        "Forward-Auth session must be rejected immediately when proxy drops synced group"
    );

    // 3. Import-list scoped API key self-escalation & `library.manage` guard (`F-02`).
    let (_, settings_only_key) = runtime
        .auth
        .create_api_key(
            admin.user_id,
            "SettingsOnlyAdminKey",
            Some(vec!["system.settings".to_string()]),
        )
        .await
        .unwrap();
    let (st_add_lib, resp_add_lib) = send_json(
        &app,
        Method::POST,
        "/api/v1/import-lists",
        Some(&settings_only_key),
        Some(json!({
            "name": "Scoped Escalation AddToLibrary",
            "provider": "mdblist",
            "action": "add_to_library",
            "config": { "list_id": 12345 }
        })),
    )
    .await;
    assert_eq!(
        st_add_lib,
        StatusCode::FORBIDDEN,
        "system.settings-only API key must not create AddToLibrary import list without library.manage: {resp_add_lib}"
    );

    let (st_self_req, resp_self_req) = send_json(
        &app,
        Method::POST,
        "/api/v1/import-lists",
        Some(&settings_only_key),
        Some(json!({
            "name": "Scoped Self Escalation CreateRequest",
            "provider": "mdblist",
            "action": "create_request",
            "config": { "list_id": 12345 },
            "request_user_id": admin.user_id
        })),
    )
    .await;
    assert_eq!(
        st_self_req,
        StatusCode::FORBIDDEN,
        "system.settings-only Admin API key must not self-escalate via request_user_id=admin: {resp_self_req}"
    );

    // 4. Unicode username case-insensitive local login (`Élodie`) on SQLite.
    let roles = runtime.iam.list_roles().await.unwrap();
    let viewer_role = roles.iter().find(|r| r.name == "Viewer").unwrap();
    runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "Élodie".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("UnicodePass123!".to_string())),
                role_ids: vec![viewer_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    for attempt in ["Élodie", "élodie", "ÉLODIE"] {
        let (st_uni, _, body_uni) = send(
            &app,
            Method::POST,
            "/api/v1/auth/login",
            &[("X-Requested-With", "Marquee")],
            Some(json!({ "username": attempt, "password": "UnicodePass123!" })),
        )
        .await;
        assert_eq!(
            st_uni,
            StatusCode::OK,
            "Unicode username login failed for '{attempt}': {body_uni}"
        );
    }

    // 5. Collation-safe audit event_type prefix filter (`security.` returns `security.*` rows).
    runtime
        .auth
        .record_audit(
            Some(admin.user_id),
            "security.permission_denied",
            Some("http"),
            AuditContext::default(),
            Some(json!({ "path": "/api/v1/probe" })),
        )
        .await
        .unwrap();
    let (st_audit, _, audit_body) = send(
        &app,
        Method::GET,
        "/api/v1/security/audit-logs?event_type=security.",
        &[("Cookie", &admin_cookie)],
        None,
    )
    .await;
    assert_eq!(st_audit, StatusCode::OK, "audit prefix filter failed: {audit_body}");
    let items = audit_body["items"].as_array().expect("audit items array");
    assert!(
        items
            .iter()
            .any(|it| it["event_type"].as_str() == Some("security.permission_denied")),
        "expected security. prefix filter to match security.permission_denied: {audit_body}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn custom_script_notification_enforces_interactive_admin_session_only() {
    use std::os::unix::fs::PermissionsExt;

    let (_dir, runtime, app, _admin, admin_key) =
        boot_admin_env("custom_script_rbac.sqlite", ProxyConfig::default()).await;
    let (_, admin_session) = runtime
        .auth
        .login_local("admin", "StrongPassword123!", None, None)
        .await
        .unwrap();
    let admin_cookie = format!("marquee_v2_session={admin_session}");

    // Create a valid executable script outside Marquee's data_dir.
    let script_dir = tempfile::TempDir::new().expect("temp script dir");
    let script_path = script_dir.path().join("notify.sh");
    std::fs::write(&script_path, "#!/bin/sh\nexit 0\n").unwrap();
    let mut perms = std::fs::metadata(&script_path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script_path, perms).unwrap();
    let script_path_str = script_path.to_string_lossy().to_string();

    // Create a non-Admin user who holds `system.settings` (delegated settings operator).
    let settings_role = runtime
        .iam
        .create_role(
            SaveRoleInput {
                name: "SettingsDelegate".to_string(),
                description: Some("Has system.settings but is not system Admin".to_string()),
                permissions: vec!["system.settings".to_string(), "library.view".to_string()],
            },
            None,
            AuditContext::default(),
        )
        .await
        .unwrap();
    let delegate_user = runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "settings_delegate".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("DelegatePass123!".to_string())),
                role_ids: vec![settings_role.id],
                disabled: false,
            },
            None,
            AuditContext::default(),
        )
        .await
        .unwrap();
    let (_, delegate_session) = runtime
        .auth
        .login_local("settings_delegate", "DelegatePass123!", None, None)
        .await
        .unwrap();
    let delegate_cookie = format!("marquee_v2_session={delegate_session}");
    let (_, delegate_key) = runtime
        .auth
        .create_api_key(delegate_user.id, "DelegateKey", None)
        .await
        .unwrap();

    let script_payload = json!({
        "name": "Local Exec Hook",
        "channel_type": "custom_script",
        "enabled": true,
        "config": {
            "script_path": script_path_str,
            "script_args": ["--ping"],
            "timeout_secs": 10
        }
    });

    // 1. Unscoped Admin API key MUST get 403 on create and unsaved test for custom_script.
    let (st_api_create, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/notifications",
        Some(&admin_key),
        Some(script_payload.clone()),
    )
    .await;
    assert_eq!(
        st_api_create,
        StatusCode::FORBIDDEN,
        "Admin API key must be rejected when creating custom_script notification"
    );

    let (st_api_test_unsaved, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/notifications/test",
        Some(&admin_key),
        Some(script_payload.clone()),
    )
    .await;
    assert_eq!(
        st_api_test_unsaved,
        StatusCode::FORBIDDEN,
        "Admin API key must be rejected when testing unsaved custom_script notification"
    );

    // 1b. Arr v3 API key MUST also be rejected for CustomScript.
    let (st_arr_create, _) = send_json(
        &app,
        Method::POST,
        "/api/v3/notification",
        Some(&admin_key),
        Some(json!({
            "name": "Arr Custom Script",
            "implementation": "CustomScript",
            "fields": [{ "name": "path", "value": script_path_str }]
        })),
    )
    .await;
    assert_eq!(
        st_arr_create,
        StatusCode::FORBIDDEN,
        "Arr v3 API key must be rejected when creating CustomScript notification"
    );

    // 2. Non-Admin user with `system.settings` (both interactive session and API key) MUST get 403.
    let (st_del_create, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/notifications",
        &[("Cookie", &delegate_cookie), ("X-Requested-With", "Marquee")],
        Some(script_payload.clone()),
    )
    .await;
    assert_eq!(
        st_del_create,
        StatusCode::FORBIDDEN,
        "Non-Admin user with system.settings must be rejected when creating custom_script"
    );

    let (st_del_test_unsaved, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/notifications/test",
        &[("Cookie", &delegate_cookie), ("X-Requested-With", "Marquee")],
        Some(script_payload.clone()),
    )
    .await;
    assert_eq!(
        st_del_test_unsaved,
        StatusCode::FORBIDDEN,
        "Non-Admin user with system.settings must be rejected when testing unsaved custom_script"
    );

    let (st_del_key_create, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/notifications",
        Some(&delegate_key),
        Some(script_payload.clone()),
    )
    .await;
    assert_eq!(st_del_key_create, StatusCode::FORBIDDEN);

    // 3. Interactive Admin session succeeds on create, unsaved test, saved test, and update!
    let (st_admin_test_unsaved, _, body_unsaved) = send(
        &app,
        Method::POST,
        "/api/v1/notifications/test",
        &[("Cookie", &admin_cookie), ("X-Requested-With", "Marquee")],
        Some(script_payload.clone()),
    )
    .await;
    assert_eq!(
        st_admin_test_unsaved,
        StatusCode::NO_CONTENT,
        "Interactive Admin session should succeed testing unsaved custom_script: {body_unsaved}"
    );

    let (st_admin_create, _, created) = send(
        &app,
        Method::POST,
        "/api/v1/notifications",
        &[("Cookie", &admin_cookie), ("X-Requested-With", "Marquee")],
        Some(script_payload.clone()),
    )
    .await;
    assert_eq!(
        st_admin_create,
        StatusCode::CREATED,
        "Interactive Admin session should succeed creating custom_script: {created}"
    );
    let channel_id = created["id"].as_str().expect("channel id string");

    // 4. Existing custom_script channel MUST reject edit/test/delete by API key AND non-Admin delegate!
    let (st_api_patch, _) = send_json(
        &app,
        Method::PATCH,
        &format!("/api/v1/notifications/{channel_id}"),
        Some(&admin_key),
        Some(json!({
            "name": "Hijacked",
            "channel_type": "webhook",
            "config": { "url": "https://hooks.example.test/x" }
        })),
    )
    .await;
    assert_eq!(
        st_api_patch,
        StatusCode::FORBIDDEN,
        "Admin API key must be rejected when editing an existing custom_script channel"
    );

    let (st_api_test_saved, _) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/notifications/{channel_id}/test"),
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(
        st_api_test_saved,
        StatusCode::FORBIDDEN,
        "Admin API key must be rejected when testing a saved custom_script channel"
    );

    let (st_del_patch, _, _) = send(
        &app,
        Method::PATCH,
        &format!("/api/v1/notifications/{channel_id}"),
        &[("Cookie", &delegate_cookie), ("X-Requested-With", "Marquee")],
        Some(script_payload.clone()),
    )
    .await;
    assert_eq!(
        st_del_patch,
        StatusCode::FORBIDDEN,
        "Non-Admin delegate must be rejected when editing a saved custom_script channel"
    );

    let (st_del_test_saved, _, _) = send(
        &app,
        Method::POST,
        &format!("/api/v1/notifications/{channel_id}/test"),
        &[("Cookie", &delegate_cookie), ("X-Requested-With", "Marquee")],
        None,
    )
    .await;
    assert_eq!(
        st_del_test_saved,
        StatusCode::FORBIDDEN,
        "Non-Admin delegate must be rejected when testing a saved custom_script channel"
    );

    let (st_api_delete, _) = send_json(
        &app,
        Method::DELETE,
        &format!("/api/v1/notifications/{channel_id}"),
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(
        st_api_delete,
        StatusCode::FORBIDDEN,
        "Admin API key must be rejected when deleting a saved custom_script channel"
    );

    let (st_del_delete, _, _) = send(
        &app,
        Method::DELETE,
        &format!("/api/v1/notifications/{channel_id}"),
        &[("Cookie", &delegate_cookie), ("X-Requested-With", "Marquee")],
        None,
    )
    .await;
    assert_eq!(
        st_del_delete,
        StatusCode::FORBIDDEN,
        "Non-Admin delegate must be rejected when deleting a saved custom_script channel"
    );

    // 4b. Arr v3 API key MUST also be rejected on PUT, DELETE, and POST /test for CustomScript.
    let (st_arr_put, _) = send_json(
        &app,
        Method::PUT,
        &format!("/api/v3/notification/{channel_id}"),
        Some(&admin_key),
        Some(json!({
            "name": "Arr Hijack",
            "implementation": "Webhook",
            "fields": [{ "name": "url", "value": "https://hooks.example.test/x" }]
        })),
    )
    .await;
    assert_eq!(
        st_arr_put,
        StatusCode::FORBIDDEN,
        "Arr v3 API key must be rejected when updating an existing CustomScript channel"
    );

    let (st_arr_delete, _) = send_json(
        &app,
        Method::DELETE,
        &format!("/api/v3/notification/{channel_id}"),
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(
        st_arr_delete,
        StatusCode::FORBIDDEN,
        "Arr v3 API key must be rejected when deleting an existing CustomScript channel"
    );

    let channel_id_num: i64 = channel_id.parse().expect("numeric channel id");
    let (st_arr_test_saved, _) = send_json(
        &app,
        Method::POST,
        "/api/v3/notification/test",
        Some(&admin_key),
        Some(json!({ "id": channel_id_num })),
    )
    .await;
    assert_eq!(
        st_arr_test_saved,
        StatusCode::FORBIDDEN,
        "Arr v3 API key must be rejected when testing a saved CustomScript channel"
    );

    let (st_arr_test_unsaved, _) = send_json(
        &app,
        Method::POST,
        "/api/v3/notification/test",
        Some(&admin_key),
        Some(json!({
            "name": "Arr Unsaved Custom Script",
            "implementation": "CustomScript",
            "fields": [{ "name": "path", "value": script_path_str }]
        })),
    )
    .await;
    assert_eq!(
        st_arr_test_unsaved,
        StatusCode::FORBIDDEN,
        "Arr v3 API key must be rejected when testing an unsaved CustomScript channel"
    );

    // 5. Interactive Admin session succeeds on saved test, update, and delete.
    let (st_admin_test_saved, _, body_saved_test) = send(
        &app,
        Method::POST,
        &format!("/api/v1/notifications/{channel_id}/test"),
        &[("Cookie", &admin_cookie), ("X-Requested-With", "Marquee")],
        None,
    )
    .await;
    assert_eq!(
        st_admin_test_saved,
        StatusCode::NO_CONTENT,
        "Interactive Admin session should succeed testing saved custom_script: {body_saved_test}"
    );

    let (st_admin_patch, _, body_patch) = send(
        &app,
        Method::PATCH,
        &format!("/api/v1/notifications/{channel_id}"),
        &[("Cookie", &admin_cookie), ("X-Requested-With", "Marquee")],
        Some(script_payload.clone()),
    )
    .await;
    assert_eq!(
        st_admin_patch,
        StatusCode::OK,
        "Interactive Admin session should succeed updating custom_script: {body_patch}"
    );

    let (st_admin_delete, _, body_delete) = send(
        &app,
        Method::DELETE,
        &format!("/api/v1/notifications/{channel_id}"),
        &[("Cookie", &admin_cookie), ("X-Requested-With", "Marquee")],
        None,
    )
    .await;
    assert_eq!(
        st_admin_delete,
        StatusCode::NO_CONTENT,
        "Interactive Admin session should succeed deleting custom_script: {body_delete}"
    );
}

#[tokio::test]
async fn dead_outbox_session_control_plane_and_topic_gating() {
    use marquee_core::outbox::{OutboxDispatchError, OutboxDispatcher, OutboxEventInput, OutboxHandler};
    use marquee_core::OUTBOX_TOPIC_INVITE_EMAIL;

    struct AlwaysPermanentFail;
    impl OutboxHandler for AlwaysPermanentFail {
        fn dispatch<'life0, 'life1, 'life2, 'async_trait>(
            &'life0 self,
            _topic: &'life1 str,
            _payload: &'life2 Value,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<(), anyhow::Error>> + Send + 'async_trait>,
        >
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            'life2: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async {
                Err(OutboxDispatchError::permanent("HTTP 400 permanent test failure").into())
            })
        }
    }

    let (_dir, runtime, app, admin, admin_api_key) =
        boot_admin_env("rbac_matrix_dead_outbox.sqlite", ProxyConfig::default()).await;
    let (_, admin_session) = runtime
        .auth
        .login_local("admin", "StrongPassword123!", None, None)
        .await
        .unwrap();
    let admin_cookie = format!("marquee_v2_session={admin_session}");

    // Seed one normal event and one PII `invite.send_email` event, then dead-letter both.
    let (normal_id, invite_id) = runtime
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                let normal = OutboxDispatcher::enqueue_in_tx(
                    tx,
                    OutboxEventInput {
                        topic: "notification.dispatch".to_string(),
                        dedup_key: None,
                        payload: json!({ "event": "import", "token": "raw-tok" }),
                    },
                )
                .await?;
                let invite = OutboxDispatcher::enqueue_in_tx(
                    tx,
                    OutboxEventInput {
                        topic: OUTBOX_TOPIC_INVITE_EMAIL.to_string(),
                        dedup_key: None,
                        payload: json!({ "recipient_email": "secret@example.com", "token": "inv-tok" }),
                    },
                )
                .await?;
                Ok::<(i64, i64), marquee_core::CoreError>((normal.as_i64(), invite.as_i64()))
            })
        })
        .await
        .unwrap();
    let batch = runtime
        .outbox
        .process_batch(&AlwaysPermanentFail)
        .await
        .unwrap();
    assert_eq!(batch.dead_lettered, 2);

    // Unauthenticated -> 401
    let (st_unauth, _, _) = send(&app, Method::GET, "/api/v1/system/outbox/dead", &[], None).await;
    assert_eq!(st_unauth, StatusCode::UNAUTHORIZED);

    // Admin API key -> 403 (Interactive Session Control Plane)
    let (st_apikey_list, _, _) = send(
        &app,
        Method::GET,
        "/api/v1/system/outbox/dead",
        &[("X-Api-Key", &admin_api_key)],
        None,
    )
    .await;
    assert_eq!(st_apikey_list, StatusCode::FORBIDDEN);
    let (st_apikey_replay, _, _) = send(
        &app,
        Method::POST,
        &format!("/api/v1/system/outbox/dead/{normal_id}/replay"),
        &[("X-Api-Key", &admin_api_key), ("X-Requested-With", "Marquee")],
        None,
    )
    .await;
    assert_eq!(st_apikey_replay, StatusCode::FORBIDDEN);

    // Operator with `system.settings` ONLY (no `system.users`)
    let settings_role = runtime
        .iam
        .create_role(
            SaveRoleInput {
                name: "SettingsOnly".to_string(),
                description: Some("system.settings only".to_string()),
                permissions: vec!["system.settings".to_string()],
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let _ops_user = runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "ops_settings_only".to_string(),
                email: Some("ops@example.com".to_string()),
                password: Some(secrecy::SecretString::from("OpsPassword123!".to_string())),
                role_ids: vec![settings_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let (_, ops_tok) = runtime
        .auth
        .login_local("ops_settings_only", "OpsPassword123!", None, None)
        .await
        .unwrap();
    let ops_cookie = format!("marquee_v2_session={ops_tok}");

    let (st_ops_list, _, ops_body) = send(
        &app,
        Method::GET,
        "/api/v1/system/outbox/dead",
        &[("Cookie", &ops_cookie)],
        None,
    )
    .await;
    assert_eq!(st_ops_list, StatusCode::OK);
    let ops_rows = ops_body.as_array().unwrap();
    assert_eq!(
        ops_rows.len(),
        1,
        "system.settings-only must not see invite.send_email"
    );
    assert_eq!(ops_rows[0]["id"], normal_id.to_string());
    assert_eq!(ops_rows[0]["payload"]["token"], "[REDACTED]");

    let (st_ops_replay_invite, _, _) = send(
        &app,
        Method::POST,
        &format!("/api/v1/system/outbox/dead/{invite_id}/replay"),
        &[("Cookie", &ops_cookie), ("X-Requested-With", "Marquee")],
        None,
    )
    .await;
    assert_eq!(st_ops_replay_invite, StatusCode::FORBIDDEN);
    let (st_ops_dismiss_invite, _, _) = send(
        &app,
        Method::DELETE,
        &format!("/api/v1/system/outbox/dead/{invite_id}"),
        &[("Cookie", &ops_cookie), ("X-Requested-With", "Marquee")],
        None,
    )
    .await;
    assert_eq!(st_ops_dismiss_invite, StatusCode::FORBIDDEN);

    // Full Admin session (`system.settings` + `system.users`) sees masked invite row & can replay/dismiss.
    let (st_admin_list, _, admin_body) = send(
        &app,
        Method::GET,
        "/api/v1/system/outbox/dead",
        &[("Cookie", &admin_cookie)],
        None,
    )
    .await;
    assert_eq!(st_admin_list, StatusCode::OK);
    let invite_id_str = invite_id.to_string();
    let invite_view = admin_body
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"].as_str() == Some(invite_id_str.as_str()))
        .expect("Admin must see invite.send_email dead row");
    assert_eq!(invite_view["payload"]["recipient_email"], "s***@example.com");
    assert_eq!(invite_view["payload"]["token"], "[REDACTED]");

    let (st_admin_replay, _, _) = send(
        &app,
        Method::POST,
        &format!("/api/v1/system/outbox/dead/{normal_id}/replay"),
        &[("Cookie", &admin_cookie), ("X-Requested-With", "Marquee")],
        None,
    )
    .await;
    assert_eq!(st_admin_replay, StatusCode::OK);

    let (st_admin_dismiss, _, _) = send(
        &app,
        Method::DELETE,
        &format!("/api/v1/system/outbox/dead/{invite_id}"),
        &[("Cookie", &admin_cookie), ("X-Requested-With", "Marquee")],
        None,
    )
    .await;
    assert_eq!(st_admin_dismiss, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn sse_entry_gating_error_sanitization_no_compression_and_retry_after() {
    let (_dir, runtime, app, admin, _admin_key) =
        boot_admin_env("rbac_matrix_sse_hardening.sqlite", ProxyConfig::default()).await;

    // Zero-perm user -> 403
    let _zero_user = runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "zero_sse".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("ZeroPass123!".to_string())),
                role_ids: vec![],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let (_, zero_tok) = runtime
        .auth
        .login_local("zero_sse", "ZeroPass123!", None, None)
        .await
        .unwrap();
    let st_zero = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/events")
                .header("Cookie", format!("marquee_v2_session={zero_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
        .status();
    assert_eq!(st_zero, StatusCode::FORBIDDEN);

    // Narrow permissions: `queue.view`, `system.settings`, and interactive `lists.personal` -> 200
    for perm in ["queue.view", "system.settings", "lists.personal"] {
        let username = format!("sse_user_{}", perm.replace('.', "_"));
        let role = runtime
            .iam
            .create_role(
                SaveRoleInput {
                    name: format!("SseRole_{perm}"),
                    description: Some("narrow SSE role".to_string()),
                    permissions: vec![perm.to_string()],
                },
                Some(admin.user_id),
                AuditContext::default(),
            )
            .await
            .unwrap();
        let _u = runtime
            .iam
            .create_user(
                CreateUserInput {
                    username: username.clone(),
                    email: None,
                    password: Some(secrecy::SecretString::from("NarrowPass123!".to_string())),
                    role_ids: vec![role.id],
                    disabled: false,
                },
                Some(admin.user_id),
                AuditContext::default(),
            )
            .await
            .unwrap();
        let (_, tok) = runtime
            .auth
            .login_local(&username, "NarrowPass123!", None, None)
            .await
            .unwrap();
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/v1/events")
                    .header("Cookie", format!("marquee_v2_session={tok}"))
                    .header(header::ACCEPT_ENCODING, "gzip, br")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            res.status(),
            StatusCode::OK,
            "narrow perm {perm} must be allowed on SSE"
        );
        assert_eq!(
            res.headers()
                .get("x-accel-buffering")
                .and_then(|v| v.to_str().ok()),
            Some("no")
        );
        assert!(
            res.headers().get(header::CONTENT_ENCODING).is_none(),
            "SSE response must never be compressed"
        );
    }

    // Viewer (`library.view` only) gets sanitized JobFailed.error for library jobs;
    // operator (`library.manage`) gets full message.
    let (_, viewer_key) = runtime
        .auth
        .create_api_key(
            admin.user_id,
            "Viewer SSE Key",
            Some(vec!["library.view".to_string()]),
        )
        .await
        .unwrap();
    let (_, manage_key) = runtime
        .auth
        .create_api_key(
            admin.user_id,
            "Manage SSE Key",
            Some(vec!["library.view".to_string(), "library.manage".to_string()]),
        )
        .await
        .unwrap();

    let viewer_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/events")
                .header("X-Api-Key", &viewer_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let manage_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/events")
                .header("X-Api-Key", &manage_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let mut viewer_body = viewer_res.into_body();
    let mut manage_body = manage_res.into_body();

    runtime.events.publish(marquee_core::DomainEvent::JobFailed {
        job_id: marquee_domain::JobId::new(77),
        kind: "target_move".to_string(),
        error: "EXDEV: failed moving /mnt/secret/movie.mkv".to_string(),
    });
    let viewer_chunk = tokio::time::timeout(Duration::from_secs(2), viewer_body.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let viewer_text = String::from_utf8_lossy(viewer_chunk.data_ref().unwrap());
    assert!(
        viewer_text.contains("\"error\":\"Job failed\""),
        "got: {viewer_text}"
    );
    assert!(!viewer_text.contains("/mnt/secret/movie.mkv"));

    let manage_chunk = tokio::time::timeout(Duration::from_secs(2), manage_body.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let manage_text = String::from_utf8_lossy(manage_chunk.data_ref().unwrap());
    assert!(
        manage_text.contains("/mnt/secret/movie.mkv"),
        "got: {manage_text}"
    );

    // Exceeding MAX_SSE_CONNECTIONS_PER_USER returns 429 with `Retry-After: 5`.
    let mut held_streams = Vec::new();
    for _ in 0..marquee_server::middleware::MAX_SSE_CONNECTIONS_PER_USER {
        let r = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/v1/events")
                    .header("X-Api-Key", &viewer_key)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        if r.status() == StatusCode::TOO_MANY_REQUESTS {
            assert_eq!(
                r.headers()
                    .get(header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok()),
                Some("5")
            );
            return;
        }
        held_streams.push(r.into_body());
    }
    let overflow = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/events")
                .header("X-Api-Key", &viewer_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(overflow.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        overflow
            .headers()
            .get(header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok()),
        Some("5")
    );
}

#[tokio::test]
async fn email_notifications_reject_api_keys_and_media_server_refresh_checks_paths() {
    let (_tmp, runtime, app, _admin, admin_key) =
        boot_admin_env("email_notif_rbac.sqlite", ProxyConfig::default()).await;

    // 1. Admin API key MUST be rejected on Email notification create and unsaved test.
    let email_payload = json!({
        "name": "API Email Channel",
        "channel_type": "email",
        "enabled": true,
        "config": {
            "recipients": ["target@example.test"]
        }
    });
    let (st_create_key, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/notifications",
        Some(&admin_key),
        Some(email_payload.clone()),
    )
    .await;
    assert_eq!(
        st_create_key,
        StatusCode::FORBIDDEN,
        "API key must be rejected when creating email notification channel"
    );

    let (st_test_key, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/notifications/test",
        Some(&admin_key),
        Some(email_payload.clone()),
    )
    .await;
    assert_eq!(
        st_test_key,
        StatusCode::FORBIDDEN,
        "API key must be rejected when testing unsaved email notification channel"
    );

    let (st_arr_email, _) = send_json(
        &app,
        Method::POST,
        "/api/v3/notification",
        Some(&admin_key),
        Some(json!({
            "name": "Arr Email",
            "implementation": "Email",
            "fields": [{ "name": "to", "value": "target@example.test" }]
        })),
    )
    .await;
    assert_eq!(
        st_arr_email,
        StatusCode::FORBIDDEN,
        "Arr v3 API key must be rejected when creating Email notification channel"
    );

    // 2. RefreshMediaServerBody path traversal (`..`) rejected with 400.
    let (st_trav, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/media-servers/refresh-all",
        Some(&admin_key),
        Some(json!({ "path": "/media/../etc/passwd" })),
    )
    .await;
    assert_eq!(st_trav, StatusCode::BAD_REQUEST);

    // 3. `plex_discovery_token` with API key rejected with 403.
    let (st_disc_key, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/media-servers",
        Some(&admin_key),
        Some(json!({
            "name": "Plex Disc",
            "server_type": "plex",
            "base_url": "http://127.0.0.1:32400",
            "plex_discovery_token": "tok-disc",
            "plex_machine_id": "mach-1"
        })),
    )
    .await;
    assert_eq!(st_disc_key, StatusCode::FORBIDDEN);

    // 4. Live DB demotion cannot bypass `create_for_actor` CustomScript Admin gate.
    let (_u, demoted_user_id) = {
        let user = runtime
            .iam
            .create_user(
                CreateUserInput {
                    username: "temp_admin".to_string(),
                    email: None,
                    password: Some(secrecy::SecretString::from("StrongPassword123!".to_string())),
                    role_ids: vec![],
                    disabled: false,
                },
                None,
                AuditContext::default(),
            )
            .await
            .unwrap();
        ("temp_admin", user.id)
    };
    let stale_admin_principal = marquee_core::AuthPrincipal {
        user_id: demoted_user_id,
        username: "temp_admin".to_string(),
        email: None,
        roles: vec!["Admin".to_string()],
        permissions: ["system.settings".to_string()].into_iter().collect(),
        auth_method: marquee_core::AuthMethod::Session,
        api_key_id: None,
        session_token_hash: None,
        session_provider: Some("local".to_string()),
        session_subject: None,
        credential_expires_at: None,
        auth_epoch: 0,
    };
    // Use a real executable temp file outside `data_dir` rather than `/bin/true`, which is a
    // symlink on Ubuntu 26.04 (`uutils-coreutils` / usrmerge).
    let script_dir = tempfile::tempdir().unwrap();
    let script_file = script_dir.path().join("notify.sh");
    std::fs::write(&script_file, "#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script_file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let gate_err = runtime
        .notifications
        .create_for_actor(
            &stale_admin_principal,
            marquee_core::SaveNotificationChannelInput {
                name: "Demoted Script".to_string(),
                channel_type: marquee_domain::NotificationChannelType::CustomScript,
                enabled: true,
                allow_insecure_tls: false,
                on_grab: false,
                on_import: true,
                on_upgrade: false,
                on_rename: false,
                on_delete: false,
                on_download_failed: false,
                on_health_issue: false,
                on_request_pending: false,
                on_request_approved: false,
                on_request_declined: false,
                on_request_available: false,
                on_issue_created: false,
                on_issue_resolved: false,
                tag_ids: vec![],
                config: marquee_integrations::notifications::ChannelPublicConfig {
                    script_path: Some(script_file.to_string_lossy().into_owned()),
                    ..Default::default()
                },
                secrets: None,
            },
        )
        .await;
    assert!(
        matches!(gate_err, Err(marquee_core::CoreError::Forbidden(_))),
        "live DB Admin check must reject demoted actor even with stale cached AuthPrincipal: {gate_err:?}"
    );
}

#[tokio::test]
async fn requests_and_invites_audit_hardening_json_objects_and_session_guard() {
    let (_tmp, runtime, app, _admin, admin_key) =
        boot_admin_env("req_inv_http_hardening.sqlite", ProxyConfig::default()).await;
    let (_, admin_session) = runtime
        .auth
        .login_local("admin", "StrongPassword123!", None, None)
        .await
        .unwrap();
    let admin_cookie = format!("marquee_v2_session={admin_session}");

    // H-4: Array fallback `[]` must be rejected with 400 on all-default policy, invite, approve, and decline routes.
    for (method, path) in [
        (Method::PUT, "/api/v1/iam/roles/1/request-policy"),
        (Method::POST, "/api/v1/invites"),
        (Method::POST, "/api/v1/requests/999999/approve"),
        (Method::POST, "/api/v1/requests/999999/decline"),
    ] {
        let req = Request::builder()
            .method(method.clone())
            .uri(path)
            .header(header::COOKIE, &admin_cookie)
            .header("x-requested-with", "Marquee")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("[]"))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "{method} {path} must reject JSON array `[]` with 400 Bad Request"
        );
    }

    // H-3: PUT /api/v1/account/request-preferences must reject even an unscoped Admin API key.
    let api_key_req = Request::builder()
        .method(Method::PUT)
        .uri("/api/v1/account/request-preferences")
        .header("x-api-key", &admin_key)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"plex_auto_request_movies":true}"#))
        .unwrap();
    let resp = app.oneshot(api_key_req).await.unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "PUT /api/v1/account/request-preferences must reject API keys with 403"
    );
}

#[tokio::test]
async fn libraries_routing_media_management_audit_hardening() {
    let (_tmp, runtime, app, _admin, _admin_key) =
        boot_admin_env("lib_routing_mm_hardening.sqlite", ProxyConfig::default()).await;
    let (_, admin_session) = runtime
        .auth
        .login_local("admin", "StrongPassword123!", None, None)
        .await
        .unwrap();
    let admin_cookie = format!("marquee_v2_session={admin_session}");

    // Helper: create a user with an exact permission set and return a session cookie.
    let make_user_cookie = |username: &'static str, perms: Vec<String>| {
        let rt = runtime.clone();
        async move {
            let role = rt
                .iam
                .create_role(
                    SaveRoleInput {
                        name: format!("role_{username}"),
                        description: None,
                        permissions: perms,
                    },
                    None,
                    AuditContext::default(),
                )
                .await
                .unwrap();
            rt.iam
                .create_user(
                    CreateUserInput {
                        username: username.to_string(),
                        email: None,
                        password: Some(secrecy::SecretString::from("StrongPassword123!".to_string())),
                        role_ids: vec![role.id],
                        disabled: false,
                    },
                    None,
                    AuditContext::default(),
                )
                .await
                .unwrap();
            let (_, tok) = rt
                .auth
                .login_local(username, "StrongPassword123!", None, None)
                .await
                .unwrap();
            format!("marquee_v2_session={tok}")
        }
    };

    let empty_cookie = make_user_cookie("zero_perm_mm", vec![]).await;
    let viewer_cookie = make_user_cookie(
        "viewer_mm",
        vec!["library.view".to_string(), "calendar.view".to_string()],
    )
    .await;
    let manage_only_cookie = make_user_cookie(
        "manage_only_mm",
        vec!["library.view".to_string(), "library.manage".to_string()],
    )
    .await;

    // 1. Auth/RBAC must fire before Path/Query deserialization (403, not 400).
    for (method, path) in [
        (Method::GET, "/api/v1/people/search"),
        (Method::GET, "/api/v1/targets/notanid"),
        (Method::DELETE, "/api/v1/libraries/notanid"),
        (Method::GET, "/api/v1/media/notanid"),
        (Method::GET, "/api/v1/calendar?days=notanint"),
    ] {
        let req = Request::builder()
            .method(method.clone())
            .uri(path)
            .header(header::COOKIE, &empty_cookie)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "{method} {path} must reject zero-perm user with 403 before Path/Query parsing"
        );
    }

    // 2. JsonObject must reject top-level JSON array `[]` with 400 Bad Request.
    for (method, path) in [
        (Method::PUT, "/api/v1/media-management/config"),
        (Method::POST, "/api/v1/media-management/organize/apply-bulk"),
        (Method::PATCH, "/api/v1/libraries/999999"),
        (Method::PATCH, "/api/v1/routing/rules/999999"),
        (Method::PATCH, "/api/v1/files/999999"),
    ] {
        let req = Request::builder()
            .method(method.clone())
            .uri(path)
            .header(header::COOKIE, &admin_cookie)
            .header("x-requested-with", "Marquee")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("[]"))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "{method} {path} must reject JSON array `[]` with 400 Bad Request"
        );
    }

    // 3. Viewer gets 403 on mutations and dashboard clears recent_activity without queue.view.
    for (method, path, body) in [
        (Method::POST, "/api/v1/libraries", r#"{"name":"X","media_type":"movie"}"#),
        (Method::POST, "/api/v1/tags", r#"{"name":"x"}"#),
        (Method::POST, "/api/v1/media/movies", r#"{"title":"X"}"#),
        (Method::PATCH, "/api/v1/targets/999999", r#"{"monitored":false}"#),
    ] {
        let req = Request::builder()
            .method(method.clone())
            .uri(path)
            .header(header::COOKIE, &viewer_cookie)
            .header("x-requested-with", "Marquee")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "Viewer must get 403 on {method} {path}"
        );
    }

    let dash_req = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/dashboard")
        .header(header::COOKIE, &viewer_cookie)
        .body(Body::empty())
        .unwrap();
    let dash_resp = app.clone().oneshot(dash_req).await.unwrap();
    assert_eq!(dash_resp.status(), StatusCode::OK);
    let dash_bytes = dash_resp.into_body().collect().await.unwrap().to_bytes();
    let dash_json: Value = serde_json::from_slice(&dash_bytes).unwrap();
    assert_eq!(
        dash_json["recent_activity"].as_array().map(Vec::len),
        Some(0),
        "dashboard recent_activity must be cleared without queue.view"
    );

    // 4. library.manage-only user cannot merge-rematch, delete media, or create_target with search_on_add.
    for (method, path, body) in [
        (
            Method::POST,
            "/api/v1/media/999999/rematch",
            r#"{"tmdb_id":550,"merge_if_exists":true}"#,
        ),
        (Method::DELETE, "/api/v1/media/999999", ""),
        (
            Method::POST,
            "/api/v1/media/999999/targets",
            r#"{"library_id":1,"root_folder_id":1,"folder_path":"Test","monitored":true,"search_on_add":true}"#,
        ),
    ] {
        let mut builder = Request::builder()
            .method(method.clone())
            .uri(path)
            .header(header::COOKIE, &manage_only_cookie)
            .header("x-requested-with", "Marquee");
        let body_val = if body.is_empty() {
            Body::empty()
        } else {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(body)
        };
        let resp = app.clone().oneshot(builder.body(body_val).unwrap()).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "library.manage-only user must get 403 on {method} {path}"
        );
    }
}

#[tokio::test]
async fn acquisition_audit_hardening() {
    let (_tmp, runtime, app, admin, _admin_key) =
        boot_admin_env("acquisition_audit_hardening.sqlite", ProxyConfig::default()).await;
    let (_, admin_session) = runtime
        .auth
        .login_local("admin", "StrongPassword123!", None, None)
        .await
        .unwrap();
    let admin_cookie = format!("marquee_v2_session={admin_session}");

    let make_user_cookie = |username: &'static str, perms: Vec<String>| {
        let rt = runtime.clone();
        async move {
            let role = rt
                .iam
                .create_role(
                    SaveRoleInput {
                        name: format!("role_{username}"),
                        description: None,
                        permissions: perms,
                    },
                    None,
                    AuditContext::default(),
                )
                .await
                .unwrap();
            rt.iam
                .create_user(
                    CreateUserInput {
                        username: username.to_string(),
                        email: None,
                        password: Some(secrecy::SecretString::from("StrongPassword123!".to_string())),
                        role_ids: vec![role.id],
                        disabled: false,
                    },
                    None,
                    AuditContext::default(),
                )
                .await
                .unwrap();
            let (_, tok) = rt
                .auth
                .login_local(username, "StrongPassword123!", None, None)
                .await
                .unwrap();
            format!("marquee_v2_session={tok}")
        }
    };

    let empty_cookie = make_user_cookie("zero_perm_acq", vec![]).await;
    let viewer_cookie = make_user_cookie(
        "viewer_acq",
        vec!["library.view".to_string(), "calendar.view".to_string()],
    )
    .await;
    let (_, no_cmd_key) = runtime
        .auth
        .create_api_key(
            admin.user_id,
            "RequestsCreateOnly",
            Some(vec!["requests.create".to_string()]),
        )
        .await
        .unwrap();

    // 1. Pre-Path / pre-Query 403 (not 400/422) for unauthorized callers.
    for (method, path) in [
        (Method::GET, "/api/v1/indexers/notanid"),
        (Method::DELETE, "/api/v1/downloads/clients/notanid"),
        (Method::GET, "/api/v1/downloads/history?event_type=invalid"),
        (Method::GET, "/api/v1/downloads/delayed?state=invalid"),
    ] {
        let mut builder = Request::builder()
            .method(method.clone())
            .uri(path)
            .header(header::COOKIE, &empty_cookie);
        if method != Method::GET {
            builder = builder.header("x-requested-with", "Marquee");
        }
        let resp = app.clone().oneshot(builder.body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "{method} {path} must return 403 before Path/Query parsing"
        );
    }

    let arr_cmd_req = Request::builder()
        .method(Method::GET)
        .uri("/api/v3/command/notanid")
        .header("x-api-key", &no_cmd_key)
        .body(Body::empty())
        .unwrap();
    let arr_cmd_resp = app.clone().oneshot(arr_cmd_req).await.unwrap();
    assert_eq!(
        arr_cmd_resp.status(),
        StatusCode::FORBIDDEN,
        "GET /api/v3/command/notanid must return 403 before ArrId parsing"
    );

    // 2. JsonObject rejects top-level JSON array `[]` with 400 Bad Request.
    for (method, path) in [
        (Method::POST, "/api/v1/indexers/prowlarr/test"),
        (Method::POST, "/api/v1/indexers/prowlarr/sync"),
        (Method::POST, "/api/v1/downloads/tracked/999999/mark-failed"),
    ] {
        let req = Request::builder()
            .method(method.clone())
            .uri(path)
            .header(header::COOKIE, &admin_cookie)
            .header("x-requested-with", "Marquee")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("[]"))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "{method} {path} must reject JSON array `[]` with 400"
        );
    }

    // 3. Viewer gets 403 on acquisition read & mutation endpoints.
    for (method, path, body) in [
        (Method::GET, "/api/v1/indexers", ""),
        (Method::GET, "/api/v1/indexers/prowlarr", ""),
        (Method::GET, "/api/v1/downloads/queue", ""),
        (Method::GET, "/api/v1/downloads/queue/status", ""),
        (Method::GET, "/api/v1/downloads/history", ""),
        (Method::GET, "/api/v1/downloads/blocklist", ""),
        (Method::GET, "/api/v1/downloads/delayed", ""),
        (
            Method::DELETE,
            "/api/v1/downloads/queue/bulk",
            r#"{"items":[{"client_id":1,"external_id":"abc"}]}"#,
        ),
        (
            Method::POST,
            "/api/v1/indexers/rss-sync",
            "",
        ),
    ] {
        let mut builder = Request::builder()
            .method(method.clone())
            .uri(path)
            .header(header::COOKIE, &viewer_cookie);
        let body_val = if method == Method::GET {
            Body::empty()
        } else {
            builder = builder.header("x-requested-with", "Marquee");
            if body.is_empty() {
                Body::empty()
            } else {
                builder = builder.header(header::CONTENT_TYPE, "application/json");
                Body::from(body)
            }
        };
        let resp = app.clone().oneshot(builder.body(body_val).unwrap()).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "Viewer must get 403 on {method} {path}"
        );
    }

    // 4. DELETE /api/v1/downloads/queue/bulk rejects control chars, deduplicates case-insensitively,
    //    and never leaks raw internal errors or secrets.
    let bulk_req = Request::builder()
        .method(Method::DELETE)
        .uri("/api/v1/downloads/queue/bulk")
        .header(header::COOKIE, &admin_cookie)
        .header("x-requested-with", "Marquee")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            serde_json::to_vec(&json!({
                "items": [
                    { "client_id": 99999, "external_id": "bad\nctrl" },
                    { "client_id": 99999, "external_id": "apikey=SUPER_SECRET_TOKEN_XYZ" },
                    { "client_id": 99999, "external_id": "APIKEY=super_secret_token_xyz" }
                ],
                "delete_files": false,
                "blocklist": false
            }))
            .unwrap(),
        ))
        .unwrap();
    let bulk_resp = app.clone().oneshot(bulk_req).await.unwrap();
    assert_eq!(bulk_resp.status(), StatusCode::OK);
    let bulk_bytes = bulk_resp.into_body().collect().await.unwrap().to_bytes();
    let bulk_json: Value = serde_json::from_slice(&bulk_bytes).unwrap();
    assert_eq!(bulk_json["removed"], 0);
    let failed = bulk_json["failed"].as_array().unwrap();
    assert_eq!(
        failed.len(),
        2,
        "case-insensitive duplicate external_id must be deduplicated: {failed:?}"
    );
    assert!(
        failed[0].as_str().unwrap_or("").contains("invalid external_id"),
        "control-char external_id must be rejected: {failed:?}"
    );
    let failed_text = serde_json::to_string(failed).unwrap();
    assert!(
        !failed_text.contains("SUPER_SECRET_TOKEN_XYZ"),
        "bulk error output must redact secrets: {failed_text}"
    );
}

#[tokio::test]
async fn artwork_and_quality_audit_hardening() {
    let (_dir, runtime, app, _admin, admin_key) =
        boot_admin_env("rbac_artwork_quality_audit.sqlite", ProxyConfig::default()).await;

    let zero_user = runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "zero_art_q".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("StrongPassword123!".to_string())),
                role_ids: vec![],
                disabled: false,
            },
            None,
            AuditContext::default(),
        )
        .await
        .unwrap();
    let (_, zero_key) = runtime
        .auth
        .create_api_key(zero_user.id, "zero-art-q", None)
        .await
        .unwrap();
    let viewer_role = runtime
        .iam
        .list_roles()
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.name == "Viewer")
        .expect("Viewer role");
    let viewer_user = runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "viewer_art_q".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("StrongPassword123!".to_string())),
                role_ids: vec![viewer_role.id],
                disabled: false,
            },
            None,
            AuditContext::default(),
        )
        .await
        .unwrap();
    let (_, viewer_key) = runtime
        .auth
        .create_api_key(viewer_user.id, "viewer-art-q", None)
        .await
        .unwrap();

    let zero_headers = [("x-api-key", zero_key.as_str())];
    let viewer_headers = [("x-api-key", viewer_key.as_str())];
    let admin_headers = [("x-api-key", admin_key.as_str())];

    // 1. Pre-Path/Query RBAC: unauthorized caller must receive 403, never 400 path-parse error.
    for (method, uri) in [
        (Method::GET, "/api/v1/artwork/media/notanid/poster"),
        (Method::GET, "/api/v1/quality/profiles/notanid"),
        (Method::POST, "/api/v1/quality/sync-sources/notanid/run"),
        (Method::GET, "/api/v3/delayprofile/notanid"),
        (Method::GET, "/api/v3/mediacover/notanid/poster.jpg"),
    ] {
        let (st, _, resp) = send(&app, method.clone(), uri, &zero_headers, None).await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "zero-perm caller must get 403 before Path extraction on {method} {uri}: {resp}"
        );
    }

    // 2. Viewer (library.view only) gets 403 on system.settings quality routes.
    for (method, uri) in [
        (Method::GET, "/api/v1/quality/delay-profiles"),
        (Method::GET, "/api/v1/quality/release-profiles"),
        (Method::GET, "/api/v1/quality/sync-sources"),
        (Method::GET, "/api/v1/quality/sync-settings"),
        (Method::GET, "/api/v1/quality/bad-groups"),
    ] {
        let (st, _, resp) = send(&app, method.clone(), uri, &viewer_headers, None).await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "Viewer must get 403 on {method} {uri}: {resp}"
        );
    }

    // 3. JsonObject rejects `[]` and malformed JSON on quality routes with 400.
    for (method, uri, body) in [
        (
            Method::POST,
            "/api/v1/quality/profiles/999999/clone-advanced",
            Some(json!([])),
        ),
        (
            Method::POST,
            "/api/v1/quality/delay-profiles",
            Some(json!([])),
        ),
        (
            Method::POST,
            "/api/v1/quality/release-profiles",
            Some(json!([])),
        ),
    ] {
        let (st, _, resp) = send(&app, method.clone(), uri, &admin_headers, body).await;
        assert_eq!(
            st,
            StatusCode::BAD_REQUEST,
            "{method} {uri} must reject [] with 400: {resp}"
        );
    }

    let bad_req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/quality/profiles/999999/clone-advanced")
        .header("x-api-key", &admin_key)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{bad"))
        .unwrap();
    let bad_resp = app.clone().oneshot(bad_req).await.unwrap();
    assert_eq!(
        bad_resp.status(),
        StatusCode::BAD_REQUEST,
        "malformed JSON on clone-advanced must return 400"
    );
}

#[tokio::test]
async fn orphan_downloads_hygiene_rbac_and_session_admin_root_guards() {
    let (dir, runtime, app, admin_principal, admin_key) =
        boot_admin_env("orphan_rbac.sqlite", ProxyConfig::default()).await;
    let (_, admin_token) = runtime
        .auth
        .issue_session_for_user(admin_principal.user_id, "local", None, None, None)
        .await
        .unwrap();
    let admin_cookie = format!("marquee_v2_session={admin_token}");

    let admin_session_headers = [
        ("cookie", admin_cookie.as_str()),
        ("x-requested-with", "Marquee"),
    ];
    let admin_key_headers = [("x-api-key", admin_key.as_str())];

    // Create a non-Admin user with `queue.manage` + `system.settings` (no `library.delete`, not Admin).
    let role = runtime
        .iam
        .create_role(
            SaveRoleInput {
                name: "QueueOps".to_string(),
                description: Some("Queue & settings without delete".to_string()),
                permissions: vec!["queue.manage".to_string(), "system.settings".to_string()],
            },
            None,
            AuditContext::default(),
        )
        .await
        .unwrap();
    let ops_user = runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "queue_ops".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("OpsPass123456!".to_string())),
                role_ids: vec![role.id],
                disabled: false,
            },
            None,
            AuditContext::default(),
        )
        .await
        .unwrap();
    let (_, ops_token) = runtime
        .auth
        .issue_session_for_user(ops_user.id, "local", None, None, None)
        .await
        .unwrap();
    let ops_cookie = format!("marquee_v2_session={ops_token}");
    let ops_headers = [
        ("cookie", ops_cookie.as_str()),
        ("x-requested-with", "Marquee"),
    ];

    // 1. QueueOps can read the orphan report (`queue.manage` + `system.settings`).
    let (st, _, _) = send(
        &app,
        Method::GET,
        "/api/v1/downloads/orphans/report",
        &ops_headers,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 2. QueueOps cannot delete orphans (missing `library.delete`) and Admin API key cannot delete (session-only).
    for (label, hdrs) in [
        ("QueueOps session", &ops_headers[..]),
        ("Admin API key", &admin_key_headers[..]),
    ] {
        let (st, _, body) = send(
            &app,
            Method::POST,
            "/api/v1/downloads/orphans/delete",
            hdrs,
            Some(json!({ "paths": ["/tmp/fake"] })),
        )
        .await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "{label} must get 403 on POST /downloads/orphans/delete: {body}"
        );
    }

    // 3. Admin session gets 400 on empty paths array (4-case validation).
    let (st, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/downloads/orphans/delete",
        &admin_session_headers,
        Some(json!({ "paths": [] })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 4. Configuring `orphan_scan_roots` via PUT /downloads/orphans/config OR PUT /settings/automation
    //    must reject both non-Admin sessions and Admin API keys with 403.
    let tmp_root = dir.path().join("orphan_dl_root");
    std::fs::create_dir_all(&tmp_root).unwrap();
    let tmp_root_str = tmp_root.to_string_lossy().to_string();

    for (label, hdrs) in [
        ("QueueOps session", &ops_headers[..]),
        ("Admin API key", &admin_key_headers[..]),
    ] {
        let (st, _, body) = send(
            &app,
            Method::PUT,
            "/api/v1/downloads/orphans/config",
            hdrs,
            Some(json!({
                "orphan_scan_roots": [&tmp_root_str],
                "min_orphan_age_hours": 48,
                "orphan_health_threshold_gb": 50
            })),
        )
        .await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "{label} must get 403 on PUT /downloads/orphans/config: {body}"
        );

        let (_, mut auto) = send_json(
            &app,
            Method::GET,
            "/api/v1/settings/automation",
            Some(admin_key.as_str()),
            None,
        )
        .await;
        auto["orphan_scan_roots"] = json!([&tmp_root_str]);
        let (st, _, body) = send(
            &app,
            Method::PUT,
            "/api/v1/settings/automation",
            hdrs,
            Some(auto),
        )
        .await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "{label} must get 403 when mutating orphan_scan_roots via PUT /settings/automation: {body}"
        );
    }

    // 5. Interactive Admin session succeeds configuring a valid disjoint root.
    let (st, _, body) = send(
        &app,
        Method::PUT,
        "/api/v1/downloads/orphans/config",
        &admin_session_headers,
        Some(json!({
            "orphan_scan_roots": [&tmp_root_str],
            "min_orphan_age_hours": 24,
            "orphan_health_threshold_gb": 10
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "Admin session must succeed: {body}");
}

#[tokio::test]
async fn media_issues_rbac_coalescing_and_replace_session_guards() {
    use chrono::Utc;
    use marquee_db::entities::{libraries, media_files, media_items, root_folders, version_targets};
    use marquee_db::migration::sea_orm::{ActiveModelTrait, Set};

    let (dir, rt, app, admin_principal, admin_key) =
        boot_admin_env("issues_rbac.sqlite", ProxyConfig::default()).await;
    let (_, admin_cookie) = rt
        .auth
        .issue_session_for_user(admin_principal.user_id, "local", None, None, None)
        .await
        .unwrap();
    let admin_session_headers = [
        ("Cookie", format!("marquee_v2_session={admin_cookie}")),
        ("X-Requested-With", "Marquee".to_string()),
    ];
    let admin_session_hdr_refs: Vec<(&str, &str)> = admin_session_headers
        .iter()
        .map(|(k, v)| (*k, v.as_str()))
        .collect();
    let admin_key_headers = [("X-Api-Key", admin_key.as_str())];

    let now = Utc::now().fixed_offset();
    let rf_path = dir.path().join("media").to_string_lossy().to_string();
    std::fs::create_dir_all(&rf_path).unwrap();
    let (media_item_id, target_id) = rt
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                let lib = libraries::ActiveModel {
                    name: Set("Movies".to_string()),
                    media_type: Set("movie".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let rf = root_folders::ActiveModel {
                    library_id: Set(lib.id),
                    path: Set(rf_path),
                    is_default: Set(true),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let item = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("Broken Audio Movie".to_string()),
                    sort_title: Set("broken audio movie".to_string()),
                    status: Set("released".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let tgt = version_targets::ActiveModel {
                    media_item_id: Set(item.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("1080p".to_string()),
                    folder_path: Set("Broken Audio Movie".to_string()),
                    file_count: Set(1),
                    total_size_bytes: Set(1024),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                media_files::ActiveModel {
                    version_target_id: Set(tgt.id),
                    relative_path: Set("movie.mkv".to_string()),
                    size_bytes: Set(1024),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, marquee_core::CoreError>((item.id, tgt.id))
            })
        })
        .await
        .unwrap();

    // Create Viewer (`library.view`) and RequestsMod (`library.view` + `requests.manage` only).
    let v_role = rt
        .iam
        .create_role(
            SaveRoleInput {
                name: "IssueViewer".to_string(),
                description: None,
                permissions: vec!["library.view".to_string()],
            },
            Some(admin_principal.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let mod_role = rt
        .iam
        .create_role(
            SaveRoleInput {
                name: "IssueMod".to_string(),
                description: None,
                permissions: vec!["library.view".to_string(), "requests.manage".to_string()],
            },
            Some(admin_principal.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let viewer = rt
        .iam
        .create_user(
            CreateUserInput {
                username: "viewer_issue".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("StrongPass123!".to_string())),
                disabled: false,
                role_ids: vec![v_role.id],
            },
            Some(admin_principal.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let mod_user = rt
        .iam
        .create_user(
            CreateUserInput {
                username: "mod_issue".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("StrongPass123!".to_string())),
                disabled: false,
                role_ids: vec![mod_role.id],
            },
            Some(admin_principal.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();

    let (_, viewer_cookie) = rt
        .auth
        .issue_session_for_user(viewer.id, "local", None, None, None)
        .await
        .unwrap();
    let viewer_headers = [
        ("Cookie", format!("marquee_v2_session={viewer_cookie}")),
        ("X-Requested-With", "Marquee".to_string()),
    ];
    let viewer_hdr_refs: Vec<(&str, &str)> = viewer_headers
        .iter()
        .map(|(k, v)| (*k, v.as_str()))
        .collect();

    let (_, mod_cookie) = rt
        .auth
        .issue_session_for_user(mod_user.id, "local", None, None, None)
        .await
        .unwrap();
    let mod_headers = [
        ("Cookie", format!("marquee_v2_session={mod_cookie}")),
        ("X-Requested-With", "Marquee".to_string()),
    ];
    let mod_hdr_refs: Vec<(&str, &str)> =
        mod_headers.iter().map(|(k, v)| (*k, v.as_str())).collect();

    // 1. Viewer reports an audio issue -> 201 Created.
    let (st, _, body) = send(
        &app,
        Method::POST,
        "/api/v1/issues",
        &viewer_hdr_refs,
        Some(json!({
            "media_item_id": media_item_id,
            "version_target_id": target_id,
            "category": "audio",
            "description": "Audio out of sync"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "viewer report failed: {body}");
    let issue_id = body["issue"]["id"].as_i64().unwrap();
    assert_eq!(body["coalesced"], false);

    // 2. Duplicate report by Admin coalesces as watcher -> 200 OK.
    let (st, _, body) = send(
        &app,
        Method::POST,
        "/api/v1/issues",
        &admin_session_hdr_refs,
        Some(json!({
            "media_item_id": media_item_id,
            "version_target_id": target_id,
            "category": "audio",
            "description": "Same issue"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "coalesce failed: {body}");
    assert_eq!(body["coalesced"], true);
    assert_eq!(body["issue"]["id"].as_i64().unwrap(), issue_id);
    assert_eq!(body["issue"]["watcher_count"].as_u64().unwrap(), 2);

    // 3. Staff-only comment is stripped from Viewer reads.
    let (st, _, _) = send(
        &app,
        Method::POST,
        &format!("/api/v1/issues/{issue_id}/comments"),
        &admin_session_hdr_refs,
        Some(json!({ "body": "Internal triage note", "is_staff_only": true })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, _, list_body) = send(&app, Method::GET, "/api/v1/issues", &viewer_hdr_refs, None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(list_body[0]["comments"].as_array().unwrap().is_empty());

    // 4. 1-click replace rejects API keys and callers missing library.delete + queue.manage.
    let (st, _, _) = send(
        &app,
        Method::POST,
        &format!("/api/v1/issues/{issue_id}/replace"),
        &admin_key_headers,
        Some(json!({ "recycle_immediately": false })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _, _) = send(
        &app,
        Method::POST,
        &format!("/api/v1/issues/{issue_id}/replace"),
        &mod_hdr_refs,
        Some(json!({ "recycle_immediately": false })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 5. Interactive Admin session starts zero-gap replace -> status becomes remediating.
    let (st, _, rep_body) = send(
        &app,
        Method::POST,
        &format!("/api/v1/issues/{issue_id}/replace"),
        &admin_session_hdr_refs,
        Some(json!({ "recycle_immediately": false })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "admin replace failed: {rep_body}");
    assert_eq!(rep_body["issue"]["status"], "remediating");

    // 6. Closed-issue watch/comment guards & IDOR prevention.
    let (st, _, _) = send(
        &app,
        Method::POST,
        &format!("/api/v1/issues/{issue_id}/resolve"),
        &admin_session_hdr_refs,
        Some(json!({ "status": "resolved", "resolution_note": "Fixed" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    // Viewer cannot watch or comment on a resolved issue -> 409 Conflict.
    let (st, _, _) = send(
        &app,
        Method::POST,
        &format!("/api/v1/issues/{issue_id}/watch"),
        &viewer_hdr_refs,
        Some(json!({ "watching": true })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    let (st, _, _) = send(
        &app,
        Method::POST,
        &format!("/api/v1/issues/{issue_id}/comments"),
        &viewer_hdr_refs,
        Some(json!({ "body": "Commenting after close" })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    // Non-staff caller who is neither reporter nor watcher cannot probe via watching: false -> 404.
    let peer = rt
        .iam
        .create_user(
            CreateUserInput {
                username: "peer_viewer".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("StrongPass123!".to_string())),
                disabled: false,
                role_ids: vec![v_role.id],
            },
            Some(admin_principal.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let (_, peer_cookie) = rt
        .auth
        .issue_session_for_user(peer.id, "local", None, None, None)
        .await
        .unwrap();
    let peer_headers = [
        ("Cookie", format!("marquee_v2_session={peer_cookie}")),
        ("X-Requested-With", "Marquee".to_string()),
    ];
    let peer_hdr_refs: Vec<(&str, &str)> = peer_headers
        .iter()
        .map(|(k, v)| (*k, v.as_str()))
        .collect();
    let (st, _, _) = send(
        &app,
        Method::POST,
        &format!("/api/v1/issues/{issue_id}/watch"),
        &peer_hdr_refs,
        Some(json!({ "watching": false })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // 7. Reject movie issue with season_number -> 400 BadRequest.
    let (st, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/issues",
        &viewer_hdr_refs,
        Some(json!({
            "media_item_id": media_item_id,
            "season_number": 1,
            "category": "video",
            "description": "Invalid season on movie"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn retention_rules_rbac_session_and_dry_run_preview() {
    let (_dir, rt, app, admin_principal, admin_key) =
        boot_admin_env("retention_rbac.sqlite", ProxyConfig::default()).await;

    let (_, admin_cookie) = rt
        .auth
        .issue_session_for_user(admin_principal.user_id, "local", None, None, None)
        .await
        .unwrap();
    let admin_session_headers = [
        ("Cookie", format!("marquee_v2_session={admin_cookie}")),
        ("X-Requested-With", "Marquee".to_string()),
    ];
    let admin_hdr_refs: Vec<(&str, &str)> = admin_session_headers
        .iter()
        .map(|(k, v)| (*k, v.as_str()))
        .collect();
    let admin_key_headers = [("X-Api-Key", admin_key.as_str())];

    // Create a Viewer role/user without system.settings or library.delete.
    let v_role = rt
        .iam
        .create_role(
            SaveRoleInput {
                name: "RetentionViewer".to_string(),
                description: None,
                permissions: vec!["library.view".to_string()],
            },
            Some(admin_principal.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let viewer = rt
        .iam
        .create_user(
            CreateUserInput {
                username: "ret_viewer".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("StrongPass123!".to_string())),
                disabled: false,
                role_ids: vec![v_role.id],
            },
            Some(admin_principal.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let (_, viewer_cookie) = rt
        .auth
        .issue_session_for_user(viewer.id, "local", None, None, None)
        .await
        .unwrap();
    let viewer_headers = [
        ("Cookie", format!("marquee_v2_session={viewer_cookie}")),
        ("X-Requested-With", "Marquee".to_string()),
    ];
    let viewer_hdr_refs: Vec<(&str, &str)> = viewer_headers
        .iter()
        .map(|(k, v)| (*k, v.as_str()))
        .collect();

    // 1. Viewer rejected on all retention read/write endpoints.
    for (method, path) in [
        (Method::GET, "/api/v1/retention/presets"),
        (Method::GET, "/api/v1/retention/rules"),
        (Method::GET, "/api/v1/retention/history"),
        (Method::GET, "/api/v1/retention/watch-sync/status"),
        (Method::GET, "/api/v1/retention/rules/1/preview"),
    ] {
        let (st, _, _) = send(&app, method, path, &viewer_hdr_refs, None).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "viewer must be denied on {path}");
    }

    // 2. Unscoped Admin API key rejected on session-only rule mutations, allowed on reads.
    let (st, _, presets) = send(
        &app,
        Method::GET,
        "/api/v1/retention/presets",
        &admin_key_headers,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(presets.as_array().unwrap().len(), 4);

    let rule_spec = presets[0]["rule"].clone();
    let create_payload = json!({
        "name": "Watched Cleanup Rule",
        "enabled": true,
        "dry_run": true,
        "priority": 10,
        "rule": rule_spec,
    });
    let (st, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/retention/rules",
        &admin_key_headers,
        Some(create_payload.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 3. Interactive Admin session creates rule; dry-run preview fails closed (no watch server).
    let (st, _, created) = send(
        &app,
        Method::POST,
        "/api/v1/retention/rules",
        &admin_hdr_refs,
        Some(create_payload.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "create rule failed: {created}");
    let rule_id = created["id"].as_i64().unwrap();

    // Duplicate rule name returns 409 Conflict.
    let (st, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/retention/rules",
        &admin_hdr_refs,
        Some(create_payload),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    // ReadDb dry-run preview halts cleanly via watch_sync_freshness gate.
    let (st, _, preview) = send(
        &app,
        Method::GET,
        &format!("/api/v1/retention/rules/{rule_id}/preview"),
        &admin_hdr_refs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "preview failed: {preview}");
    assert!(preview["halted_reason"].as_str().is_some());
    assert_eq!(preview["candidates"].as_array().unwrap().len(), 0);
    assert_eq!(preview["gates"][0]["gate"], "watch_sync_freshness");
    assert_eq!(preview["gates"][0]["passed"], false);

    // Update rejects invalid grace_days > 90 with 400 Bad Request.
    let mut bad_rule = presets[0]["rule"].clone();
    bad_rule["grace_days"] = json!(120);
    let (st, _, _) = send(
        &app,
        Method::PUT,
        &format!("/api/v1/retention/rules/{rule_id}"),
        &admin_hdr_refs,
        Some(json!({
            "name": "Watched Cleanup Rule",
            "enabled": true,
            "dry_run": true,
            "priority": 10,
            "rule": bad_rule,
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Delete via Admin API key is forbidden; interactive Admin session succeeds.
    let (st, _, _) = send(
        &app,
        Method::DELETE,
        &format!("/api/v1/retention/rules/{rule_id}"),
        &admin_key_headers,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _, _) = send(
        &app,
        Method::DELETE,
        &format!("/api/v1/retention/rules/{rule_id}"),
        &admin_hdr_refs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // 4. Leaving Soon view allowed for Viewer; Keep Permanently denied for Viewer.
    let (st, _, leaving) = send(
        &app,
        Method::GET,
        "/api/v1/retention/leaving-soon",
        &viewer_hdr_refs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(leaving.as_array().unwrap().len(), 0);

    let (st, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/retention/leaving-soon/1/keep",
        &viewer_hdr_refs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 5. Admin API key denied on evaluate/execute; interactive Admin session gets 202.
    for path in ["/api/v1/retention/evaluate", "/api/v1/retention/execute"] {
        let (st, _, _) = send(&app, Method::POST, path, &admin_key_headers, None).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "api key must be denied on {path}");
    }
    let (st, _, enq) = send(
        &app,
        Method::POST,
        "/api/v1/retention/evaluate",
        &admin_hdr_refs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED, "evaluate failed: {enq}");
    assert!(
        enq["job_id"]
            .as_str()
            .and_then(|s| s.parse::<i64>().ok())
            .is_some()
            || enq["job_id"].as_i64().is_some(),
        "expected valid job_id in response: {enq}"
    );

    // 6. 4-case validation: nonexistent ID array & keep_newest_episodes=0 return 400 (never 500).
    let mut bad_lib = presets[0]["rule"].clone();
    bad_lib["scope"]["library_ids"] = json!([999_999_999]);
    let (st, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/retention/rules",
        &admin_hdr_refs,
        Some(json!({
            "name": "Bad Library Ref",
            "enabled": true,
            "dry_run": true,
            "priority": 10,
            "rule": bad_lib,
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let mut bad_keep = presets[3]["rule"].clone();
    bad_keep["action_config"]["keep_newest_episodes"] = json!(0);
    let (st, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/retention/rules",
        &admin_hdr_refs,
        Some(json!({
            "name": "Zero Keep Window",
            "enabled": true,
            "dry_run": true,
            "priority": 10,
            "rule": bad_keep,
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}
