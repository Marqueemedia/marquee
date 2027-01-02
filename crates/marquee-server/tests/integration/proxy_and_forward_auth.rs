use std::sync::Arc;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

use marquee_core::AppRuntime;
use marquee_server::ProxyConfig;

use crate::common::{boot_admin_env, send, send_json};

async fn boot_env() -> (TempDir, Arc<AppRuntime>, axum::Router, marquee_core::AuthPrincipal, String) {
    let mut proxy = ProxyConfig::default();
    proxy.public_origin = Some("https://marquee.example.com".to_string());
    boot_admin_env("proxy_forward_auth.sqlite", proxy).await
}

#[tokio::test]
async fn live_proxy_settings_reload_unblocks_reverse_proxy_origin_and_headers() {
    use axum::extract::ConnectInfo;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    let (_dir, runtime, app, _admin, _api_key) = boot_env().await;

    let (_principal, session_token) = runtime
        .auth
        .login_local("admin", "StrongPassword123!", None, None)
        .await
        .expect("login_local");
    let cookie_header = format!("marquee_v2_session={session_token}");
    let proxy_peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(172, 18, 0, 5)), 54321);

    // 1. Before saving reverse-proxy settings, a cookie-authenticated mutation from
    //    https://marquee.example.org behind an untrusted Pangolin proxy is rejected with 403.
    let mut blocked_req = Request::builder()
        .method(Method::PUT)
        .uri("/api/v1/settings/general")
        .header("cookie", &cookie_header)
        .header("x-requested-with", "Marquee")
        .header("origin", "https://marquee.example.org")
        .header("host", "marquee.example.org")
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-host", "marquee.example.org")
        .header("x-forwarded-for", "203.0.113.42")
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::to_vec(&json!({
                "instance_name": "Marquee",
                "public_url": "https://marquee.example.org",
                "trusted_proxies": ["172.16.0.0/12"],
                "frame_ancestors": "'self'",
                "timezone": "UTC",
                "language": "en",
                "log_level": "info",
                "analytics_enabled": false
            }))
            .unwrap(),
        ))
        .unwrap();
    blocked_req
        .extensions_mut()
        .insert(ConnectInfo(proxy_peer));
    let blocked_res = app.clone().oneshot(blocked_req).await.unwrap();
    assert_eq!(blocked_res.status(), StatusCode::FORBIDDEN);

    // 2. Save Public URL + Trusted Proxies + CSP frame-ancestors from LAN (same-origin http).
    let mut save_req = Request::builder()
        .method(Method::PUT)
        .uri("/api/v1/settings/general")
        .header("cookie", &cookie_header)
        .header("x-requested-with", "Marquee")
        .header("origin", "http://192.168.1.10:9898")
        .header("host", "192.168.1.10:9898")
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::to_vec(&json!({
                "instance_name": "Marquee",
                "public_url": "https://marquee.example.org",
                "trusted_proxies": ["127.0.0.1/32", "172.16.0.0/12"],
                "frame_ancestors": "'self' https://home.example.org",
                "timezone": "UTC",
                "language": "en",
                "log_level": "info",
                "analytics_enabled": false
            }))
            .unwrap(),
        ))
        .unwrap();
    save_req.extensions_mut().insert(ConnectInfo(SocketAddr::new(
        IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50)),
        44444,
    )));
    let save_res = app.clone().oneshot(save_req).await.unwrap();
    assert_eq!(save_res.status(), StatusCode::OK);

    // 3. Immediately (no restart), the exact same reverse-proxied mutation succeeds,
    //    recognizes HTTPS + trusted proxy, and emits the updated CSP frame-ancestors.
    let mut allowed_req = Request::builder()
        .method(Method::PUT)
        .uri("/api/v1/settings/general")
        .header("cookie", &cookie_header)
        .header("x-requested-with", "Marquee")
        .header("origin", "https://marquee.example.org")
        .header("host", "marquee.example.org")
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-host", "marquee.example.org")
        .header("x-forwarded-for", "203.0.113.42")
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::to_vec(&json!({
                "instance_name": "Marquee Live",
                "public_url": "https://marquee.example.org",
                "trusted_proxies": ["127.0.0.1/32", "172.16.0.0/12"],
                "frame_ancestors": "'self' https://home.example.org",
                "timezone": "UTC",
                "language": "en",
                "log_level": "info",
                "analytics_enabled": false
            }))
            .unwrap(),
        ))
        .unwrap();
    allowed_req
        .extensions_mut()
        .insert(ConnectInfo(proxy_peer));
    let allowed_res = app.clone().oneshot(allowed_req).await.unwrap();
    assert_eq!(allowed_res.status(), StatusCode::OK);
    let csp = allowed_res
        .headers()
        .get("content-security-policy")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        csp.contains("frame-ancestors 'self' https://home.example.org"),
        "expected updated CSP frame-ancestors, got: {csp}"
    );

    // 4. Diagnostics immediately reflect the trusted proxy, HTTPS, client IP, and live config.
    let mut diag_req = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/settings/general/proxy-diagnostics")
        .header("cookie", &cookie_header)
        .header("host", "marquee.example.org")
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-host", "marquee.example.org")
        .header("x-forwarded-for", "203.0.113.42")
        .body(Body::empty())
        .unwrap();
    diag_req.extensions_mut().insert(ConnectInfo(proxy_peer));
    let diag_res = app.clone().oneshot(diag_req).await.unwrap();
    assert_eq!(diag_res.status(), StatusCode::OK);
    let diag_body = axum::body::to_bytes(diag_res.into_body(), 64 * 1024)
        .await
        .unwrap();
    let diag_json: Value = serde_json::from_slice(&diag_body).unwrap();
    assert_eq!(diag_json["matched_trusted_proxy"], true);
    assert_eq!(diag_json["is_https"], true);
    assert_eq!(diag_json["effective_client_ip"], "203.0.113.42");
    assert_eq!(diag_json["effective_origin"], "https://marquee.example.org");
    assert_eq!(diag_json["active_public_url"], "https://marquee.example.org");
    assert_eq!(diag_json["mounted_base_path"], "");
    assert_eq!(diag_json["active_base_path"], "");

    // 5. Invalid trusted proxy CIDR and wildcard frame_ancestors are rejected with 400.
    let mut bad_cidr_req = Request::builder()
        .method(Method::PUT)
        .uri("/api/v1/settings/general")
        .header("cookie", &cookie_header)
        .header("x-requested-with", "Marquee")
        .header("origin", "https://marquee.example.org")
        .header("host", "marquee.example.org")
        .header("x-forwarded-proto", "https")
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::to_vec(&json!({
                "instance_name": "Marquee Live",
                "public_url": "https://marquee.example.org",
                "trusted_proxies": ["not-a-cidr"],
                "frame_ancestors": "'self'",
                "timezone": "UTC",
                "language": "en",
                "log_level": "info",
                "analytics_enabled": false
            }))
            .unwrap(),
        ))
        .unwrap();
    bad_cidr_req
        .extensions_mut()
        .insert(ConnectInfo(proxy_peer));
    let bad_cidr_res = app.clone().oneshot(bad_cidr_req).await.unwrap();
    assert_eq!(bad_cidr_res.status(), StatusCode::BAD_REQUEST);

    let mut wildcard_csp_req = Request::builder()
        .method(Method::PUT)
        .uri("/api/v1/settings/general")
        .header("cookie", &cookie_header)
        .header("x-requested-with", "Marquee")
        .header("origin", "https://marquee.example.org")
        .header("host", "marquee.example.org")
        .header("x-forwarded-proto", "https")
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::to_vec(&json!({
                "instance_name": "Marquee Live",
                "public_url": "https://marquee.example.org",
                "trusted_proxies": ["172.16.0.0/12"],
                "frame_ancestors": "*",
                "timezone": "UTC",
                "language": "en",
                "log_level": "info",
                "analytics_enabled": false
            }))
            .unwrap(),
        ))
        .unwrap();
    wildcard_csp_req
        .extensions_mut()
        .insert(ConnectInfo(proxy_peer));
    let wildcard_csp_res = app.clone().oneshot(wildcard_csp_req).await.unwrap();
    assert_eq!(wildcard_csp_res.status(), StatusCode::BAD_REQUEST);
}



#[tokio::test]
async fn forward_auth_group_mapping_for_authentik_tailscale_and_cloudflare() {
    use axum::extract::ConnectInfo;
    use std::net::SocketAddr;

    let (_dir, runtime, app, admin, api_key) = boot_env().await;
    let (_, session_token) = runtime
        .auth
        .issue_session_for_user(admin.user_id, "local", None, None, None)
        .await
        .unwrap();
    let send_session_json = |method: Method, uri: &str, body: serde_json::Value| {
        let app = app.clone();
        let token = session_token.clone();
        let uri = uri.to_string();
        async move {
            let req = Request::builder()
                .method(method)
                .uri(&uri)
                .header(header::COOKIE, format!("marquee_v2_session={token}"))
                .header("X-Requested-With", "Marquee")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap();
            let res = app.oneshot(req).await.unwrap();
            let status = res.status();
            let bytes = axum::body::to_bytes(res.into_body(), 1024 * 1024)
                .await
                .unwrap();
            let parsed = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
            (status, parsed)
        }
    };

    // 1. Modifying trusted_proxies via API key must be rejected (403); session cookie succeeds.
    let general_payload = json!({
        "instance_name": "Marquee",
        "public_url": "https://marquee.example.com",
        "trusted_proxies": ["127.0.0.1/32"],
        "frame_ancestors": "'self'",
        "timezone": "UTC",
        "language": "en",
        "log_level": "info",
        "analytics_enabled": false
    });
    let (api_key_save_status, _) = send_json(
        &app,
        Method::PUT,
        "/api/v1/settings/general",
        Some(&api_key),
        Some(general_payload.clone()),
    )
    .await;
    assert_eq!(api_key_save_status, StatusCode::FORBIDDEN);

    let (save_status, _) =
        send_session_json(Method::PUT, "/api/v1/settings/general", general_payload).await;
    assert_eq!(save_status, StatusCode::OK);

    // 2. Configure Forward-Auth with Authentik preset + pipe-delimited groups_header + group_role_map.
    let (api_key_get_auth_status, _) = send_json(
        &app,
        Method::GET,
        "/api/v1/settings/auth",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(api_key_get_auth_status, StatusCode::FORBIDDEN);
    let session_cookie = format!("marquee_v2_session={session_token}");
    let (get_auth_status, _, mut auth_payload) = send(
        &app,
        Method::GET,
        "/api/v1/settings/auth",
        &[("Cookie", session_cookie.as_str())],
        None,
    )
    .await;
    assert_eq!(get_auth_status, StatusCode::OK);
    auth_payload["forward_auth"] = json!({
        "enabled": true,
        "preset": "authentik",
        "user_header": "X-authentik-username",
        "email_header": "X-authentik-email",
        "groups_header": "X-authentik-groups",
        "group_delimiter": "|",
        "auto_provision": true,
        "default_role": "Viewer",
        "group_role_map": {
            "marquee-admins": "Admin"
        }
    });
    let (api_key_auth_status, _) = send_json(
        &app,
        Method::PUT,
        "/api/v1/settings/auth",
        Some(&api_key),
        Some(auth_payload.clone()),
    )
    .await;
    assert_eq!(api_key_auth_status, StatusCode::FORBIDDEN);

    let (auth_save_status, auth_saved) =
        send_session_json(Method::PUT, "/api/v1/settings/auth", auth_payload).await;
    assert_eq!(auth_save_status, StatusCode::OK, "PUT /settings/auth failed: {auth_saved}");
    assert_eq!(auth_saved["trusted_proxies_configured"], json!(true));

    // Forward-Auth from trusted proxy IP 127.0.0.1 with X-authentik-groups: users|marquee-admins
    // must auto-provision the user with the mapped Admin role!
    let mut fa_req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/auth/forward")
        .header("X-Requested-With", "Marquee")
        .header("X-authentik-username", "alice")
        .header("X-authentik-email", "alice@example.com")
        .header("X-authentik-groups", "users|marquee-admins")
        .body(Body::empty())
        .unwrap();
    fa_req
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 44446))));
    let fa_res = app.clone().oneshot(fa_req).await.unwrap();
    assert_eq!(fa_res.status(), StatusCode::OK);
    let fa_bytes = axum::body::to_bytes(fa_res.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let fa_json: serde_json::Value = serde_json::from_slice(&fa_bytes).unwrap();
    assert_eq!(fa_json["username"], json!("alice"));
    assert_eq!(fa_json["roles"], json!(["Admin"]));

    // Forward-Auth from an untrusted peer IP must be rejected with 403.
    let mut untrusted_req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/auth/forward")
        .header("X-Requested-With", "Marquee")
        .header("X-authentik-username", "mallory")
        .body(Body::empty())
        .unwrap();
    untrusted_req
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([198, 51, 100, 9], 44447))));
    let untrusted_res = app.clone().oneshot(untrusted_req).await.unwrap();
    assert_eq!(untrusted_res.status(), StatusCode::FORBIDDEN);

    // 3. Tailscale Serve preset over IPv6 loopback (::1) + Tailscale-User-Login.
    let (ts_gen_status, _) = send_session_json(
        Method::PUT,
        "/api/v1/settings/general",
        json!({
            "instance_name": "Marquee",
            "public_url": "https://box.tail1234.ts.net",
            "trusted_proxies": ["127.0.0.1/32", "::1/128", "172.16.0.0/12", "100.64.0.0/10"],
            "frame_ancestors": "'self'",
            "timezone": "UTC",
            "language": "en",
            "log_level": "info",
            "analytics_enabled": false
        }),
    )
    .await;
    assert_eq!(ts_gen_status, StatusCode::OK);

    let (ts_get_status, _, mut ts_auth) = send(
        &app,
        Method::GET,
        "/api/v1/settings/auth",
        &[("Cookie", session_cookie.as_str())],
        None,
    )
    .await;
    assert_eq!(ts_get_status, StatusCode::OK);
    ts_auth["forward_auth"] = json!({
        "enabled": true,
        "preset": "tailscale",
        "user_header": "Tailscale-User-Login",
        "email_header": "Tailscale-User-Login",
        "groups_header": "",
        "group_delimiter": ",",
        "auto_provision": true,
        "default_role": "User",
        "group_role_map": {}
    });
    let (ts_save_status, _) =
        send_session_json(Method::PUT, "/api/v1/settings/auth", ts_auth).await;
    assert_eq!(ts_save_status, StatusCode::OK);

    let mut ts_req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/auth/forward")
        .header("X-Requested-With", "Marquee")
        .header("X-Forwarded-Proto", "https")
        .header("Tailscale-User-Login", "bob@example.com")
        .body(Body::empty())
        .unwrap();
    ts_req
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, 44448))));
    let ts_res = app.clone().oneshot(ts_req).await.unwrap();
    assert_eq!(ts_res.status(), StatusCode::OK);
    let ts_cookie = ts_res
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        ts_cookie.contains("Secure"),
        "HTTPS proxy request must set Secure session cookie: {ts_cookie}"
    );
    let ts_bytes = axum::body::to_bytes(ts_res.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let ts_json: serde_json::Value = serde_json::from_slice(&ts_bytes).unwrap();
    assert_eq!(ts_json["username"], json!("bob@example.com"));
    assert_eq!(ts_json["roles"], json!(["User"]));

    // 4. Cloudflare Access preset (Cf-Access-Authenticated-User-Email).
    let (cf_get_status, _, mut cf_auth) = send(
        &app,
        Method::GET,
        "/api/v1/settings/auth",
        &[("Cookie", session_cookie.as_str())],
        None,
    )
    .await;
    assert_eq!(cf_get_status, StatusCode::OK);
    cf_auth["forward_auth"] = json!({
        "enabled": true,
        "preset": "cloudflare",
        "user_header": "Cf-Access-Authenticated-User-Email",
        "email_header": "Cf-Access-Authenticated-User-Email",
        "groups_header": "",
        "group_delimiter": ",",
        "auto_provision": true,
        "default_role": "Viewer",
        "group_role_map": {}
    });
    let (cf_save_status, _) =
        send_session_json(Method::PUT, "/api/v1/settings/auth", cf_auth).await;
    assert_eq!(cf_save_status, StatusCode::OK);

    let mut cf_req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/auth/forward")
        .header("X-Requested-With", "Marquee")
        .header("X-Forwarded-Proto", "https")
        .header("Cf-Access-Authenticated-User-Email", "carol@example.com")
        .body(Body::empty())
        .unwrap();
    cf_req
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([172, 18, 0, 5], 44449))));
    let cf_res = app.clone().oneshot(cf_req).await.unwrap();
    assert_eq!(cf_res.status(), StatusCode::OK);
    let cf_bytes = axum::body::to_bytes(cf_res.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let cf_json: serde_json::Value = serde_json::from_slice(&cf_bytes).unwrap();
    assert_eq!(cf_json["username"], json!("carol@example.com"));
    assert_eq!(cf_json["roles"], json!(["Viewer"]));
}

#[tokio::test]
async fn stage1b_csrf_origin_arr_cache_control_and_rate_limit_headers() {
    let (_dir, runtime, app, _admin, api_key) = boot_env().await;

    let (_p, session_token) = runtime
        .auth
        .login_local("admin", "StrongPassword123!", None, None)
        .await
        .expect("login_local");
    let cookie_header = format!("marquee_v2_session={session_token}");

    // 1. Origin with default HTTPS port (:443) normalizes to match `public_origin`.
    let default_port_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri("/api/v1/auth/me/preferences")
                .header(header::COOKIE, &cookie_header)
                .header("X-Requested-With", "Marquee")
                .header(header::ORIGIN, "https://marquee.example.com:443")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"theme":"dark"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(default_port_res.status(), StatusCode::OK);

    // 2. Duplicate Origin headers are rejected by CSRF guard with 403.
    let dup_origin_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri("/api/v1/auth/me/preferences")
                .header(header::COOKIE, &cookie_header)
                .header("X-Requested-With", "Marquee")
                .header(header::ORIGIN, "https://marquee.example.com")
                .header(header::ORIGIN, "https://evil.example.com")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"theme":"light"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(dup_origin_res.status(), StatusCode::FORBIDDEN);

    // 3. Opaque `Origin: null` is rejected with 403.
    let null_origin_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri("/api/v1/auth/me/preferences")
                .header(header::COOKIE, &cookie_header)
                .header("X-Requested-With", "Marquee")
                .header(header::ORIGIN, "null")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"theme":"light"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(null_origin_res.status(), StatusCode::FORBIDDEN);

    // 4. Arr v3 API responses include `Cache-Control: no-store`.
    let arr_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v3/system/status")
                .header("X-Api-Key", &api_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(arr_res.status(), StatusCode::OK);
    assert_eq!(
        arr_res
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );

    // 5. Rate-limited auth requests return 429 with `Retry-After: 60`.
    //    Send the burst concurrently so slow debug Argon2id hashing on loaded CI runners
    //    cannot let the GCRA token bucket refill mid-burst.
    let burst = futures::future::join_all((0..15).map(|_| {
        let app = app.clone();
        async move {
            app.oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/auth/login")
                    .header("X-Requested-With", "Marquee")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"username":"nobody","password":"badpassword"}"#))
                    .unwrap(),
            )
            .await
            .unwrap()
        }
    }))
    .await;
    let rate_res = burst
        .into_iter()
        .find(|res| res.status() == StatusCode::TOO_MANY_REQUESTS)
        .expect("expected 429 Too Many Requests after burst");
    assert_eq!(
        rate_res
            .headers()
            .get(header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok()),
        Some("60")
    );
}

#[tokio::test]
async fn spa_root_emits_strict_csp_and_security_headers() {
    use axum::extract::ConnectInfo;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    let mut proxy = ProxyConfig::default();
    proxy.public_origin = Some("https://marquee.example.com".to_string());
    proxy.trusted_proxies = vec!["172.16.0.0/12".parse().unwrap()];
    let (_dir, _runtime, app, _admin, _api_key) =
        boot_admin_env("spa_security_headers.sqlite", proxy).await;

    // Trusted HTTPS proxy request to `/` must return HTML with strict CSP + HSTS.
    let mut https_req = Request::builder()
        .method(Method::GET)
        .uri("/")
        .header("host", "marquee.example.com")
        .header("x-forwarded-proto", "https")
        .body(Body::empty())
        .unwrap();
    https_req.extensions_mut().insert(ConnectInfo(SocketAddr::new(
        IpAddr::V4(Ipv4Addr::new(172, 18, 0, 5)),
        54321,
    )));
    let res = app.clone().oneshot(https_req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let headers = res.headers();
    assert_eq!(
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/html; charset=utf-8")
    );
    let csp = headers
        .get(header::CONTENT_SECURITY_POLICY)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(csp.contains("default-src 'none'"), "unexpected CSP: {csp}");
    assert!(csp.contains("script-src 'self'"), "unexpected CSP: {csp}");
    assert!(csp.contains("style-src 'self';"), "unexpected CSP: {csp}");
    assert!(!csp.contains("'unsafe-inline'"), "unexpected CSP: {csp}");
    assert!(!csp.contains("'unsafe-eval'"), "unexpected CSP: {csp}");
    assert!(csp.contains("font-src 'self'"), "unexpected CSP: {csp}");
    assert!(csp.contains("img-src 'self' data: https:"), "unexpected CSP: {csp}");
    assert!(csp.contains("connect-src 'self'"), "unexpected CSP: {csp}");
    assert!(csp.contains("object-src 'none'"), "unexpected CSP: {csp}");
    assert!(csp.contains("frame-ancestors 'self'"), "unexpected CSP: {csp}");
    assert!(csp.contains("base-uri 'self'"), "unexpected CSP: {csp}");
    assert!(csp.contains("form-action 'self'"), "unexpected CSP: {csp}");
    assert_eq!(
        headers
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        headers
            .get(header::X_FRAME_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("SAMEORIGIN")
    );
    assert_eq!(
        headers
            .get(header::REFERRER_POLICY)
            .and_then(|v| v.to_str().ok()),
        Some("strict-origin-when-cross-origin")
    );
    assert_eq!(
        headers
            .get(header::STRICT_TRANSPORT_SECURITY)
            .and_then(|v| v.to_str().ok()),
        Some("max-age=31536000; includeSubDomains")
    );

    // Direct plain HTTP request must omit HSTS while preserving all other security headers.
    let mut http_req = Request::builder()
        .method(Method::GET)
        .uri("/")
        .header("host", "192.168.1.50:9898")
        .body(Body::empty())
        .unwrap();
    http_req.extensions_mut().insert(ConnectInfo(SocketAddr::new(
        IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)),
        54322,
    )));
    let http_res = app.clone().oneshot(http_req).await.unwrap();
    assert_eq!(http_res.status(), StatusCode::OK);
    assert!(
        http_res
            .headers()
            .get(header::STRICT_TRANSPORT_SECURITY)
            .is_none()
    );
    assert!(
        http_res
            .headers()
            .get(header::CONTENT_SECURITY_POLICY)
            .is_some()
    );
}

#[tokio::test]
async fn part_6a_edge_and_route_security_hardening() {
    let (_dir, runtime, app, admin, api_key) = boot_env().await;
    let (_, session_token) = runtime
        .auth
        .issue_session_for_user(admin.user_id, "local", None, None, None)
        .await
        .unwrap();

    // 1. Wildcard /0 CIDR rejected in PUT /settings/general.
    let wildcard_req = Request::builder()
        .method(Method::PUT)
        .uri("/api/v1/settings/general")
        .header(header::COOKIE, format!("marquee_v2_session={session_token}"))
        .header("X-Requested-With", "Marquee")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({
                "instance_name": "Marquee",
                "public_url": "",
                "trusted_proxies": ["0.0.0.0/0"],
                "frame_ancestors": "'self'",
                "timezone": "UTC",
                "language": "en",
                "log_level": "info",
                "analytics_enabled": false
            })
            .to_string(),
        ))
        .unwrap();
    let wildcard_res = app.clone().oneshot(wildcard_req).await.unwrap();
    assert_eq!(wildcard_res.status(), StatusCode::BAD_REQUEST);

    // 2. Origin-change stored-secret exfiltration blocked on PUT /settings/metadata & automation.
    let (st, _) = send_json(
        &app,
        Method::PUT,
        "/api/v1/settings/metadata",
        Some(&api_key),
        Some(json!({
            "language": "en-US",
            "region": "US",
            "include_adult": false,
            "prefer_english_titles": false,
            "default_episode_ordering": "tmdb_aired",
            "anime_mapping_sync_enabled": false,
            "tvmaze_enabled": true,
            "tmdb_base_url": "https://api.themoviedb.org/3",
            "tvdb_base_url": "",
            "tmdb_api_key": "secret-tmdb-key"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Changing tmdb_base_url origin without providing or clearing tmdb_api_key must fail with 400.
    let (st, _) = send_json(
        &app,
        Method::PUT,
        "/api/v1/settings/metadata",
        Some(&api_key),
        Some(json!({
            "language": "en-US",
            "region": "US",
            "include_adult": false,
            "prefer_english_titles": false,
            "default_episode_ordering": "tmdb_aired",
            "anime_mapping_sync_enabled": false,
            "tvmaze_enabled": true,
            "tmdb_base_url": "https://attacker.example.com/3",
            "tvdb_base_url": ""
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 3. Unvalidated custom_url rejected on PUT /quality/bad-groups even with refresh=false.
    for bad_url in [
        "file:///etc/passwd",
        "http://169.254.169.254/latest/meta-data/",
        "https://user:pass@example.com/groups.json",
    ] {
        let (st, _) = send_json(
            &app,
            Method::PUT,
            "/api/v1/quality/bad-groups",
            Some(&api_key),
            Some(json!({
                "source": "custom",
                "custom_url": bad_url,
                "refresh": false
            })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "expected 400 for {bad_url}");
    }

    // 4. Overflow/panic guards: preview-bulk page=u64::MAX, calendar extreme start, invalid discover shelf.
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/media-management/organize/preview-bulk",
        Some(&api_key),
        Some(json!({ "page": u64::MAX, "page_size": 50 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _) = send_json(
        &app,
        Method::GET,
        "/api/v1/calendar?start=%2B262142-12-31",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (st, _) = send_json(
        &app,
        Method::GET,
        "/api/v1/discover/shelves?shelf=not_a_real_shelf",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 5. OIDC start without Host or PUBLIC_URL must reject arbitrary redirect_uri.
    let oidc_req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/auth/oidc/start")
        .header("X-Requested-With", "Marquee")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({ "redirect_uri": "https://evil.example.com/callback" }).to_string(),
        ))
        .unwrap();
    let oidc_res = app.clone().oneshot(oidc_req).await.unwrap();
    assert_eq!(oidc_res.status(), StatusCode::BAD_REQUEST);

    // 6. Plex users endpoint is POST (not GET with query token), and nonexistent sync source returns 404.
    let (st, _) = send_json(
        &app,
        Method::GET,
        "/api/v1/settings/auth/plex/users?discovery_token=leak",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::METHOD_NOT_ALLOWED);

    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/quality/sync-sources/99999/run",
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn part_6b_system_health_rbac_and_route_validation_bounds() {
    let (_dir, rt, app, _admin, admin_key) = boot_env().await;

    // Create a Viewer user (has library.view, lacks system.settings) via interactive session.
    let (_, admin_sess_token) = rt
        .auth
        .login_local("admin", "StrongPassword123!", None, None)
        .await
        .expect("admin login");
    let admin_cookie = format!("marquee_v2_session={admin_sess_token}");
    let admin_sess_headers = [
        ("Cookie", admin_cookie.as_str()),
        ("X-Requested-With", "Marquee"),
    ];

    // API key is forbidden from reading or mutating IAM (`F-03`/`IAM-01`).
    let (st_api_roles, _) =
        send_json(&app, Method::GET, "/api/v1/iam/roles", Some(&admin_key), None).await;
    assert_eq!(st_api_roles, StatusCode::FORBIDDEN);
    let (st, _, roles) =
        send(&app, Method::GET, "/api/v1/iam/roles", &admin_sess_headers, None).await;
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
    // API key is forbidden from mutating IAM (`F-03`/`IAM-01`).
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/iam/users",
        Some(&admin_key),
        Some(json!({
            "username": "viewer6b",
            "password": "Viewer6bPassword123!",
            "role_ids": [viewer_role_id],
            "disabled": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _, created_viewer) = send(
        &app,
        Method::POST,
        "/api/v1/iam/users",
        &admin_sess_headers,
        Some(json!({
            "username": "viewer6b",
            "password": "Viewer6bPassword123!",
            "role_ids": [viewer_role_id],
            "disabled": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let viewer_id: marquee_domain::UserId = created_viewer["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let (_, viewer_key) = rt
        .auth
        .create_api_key(viewer_id, "viewer-6b-key", None)
        .await
        .unwrap();

    // 1. GET /api/v1/system/health requires system.settings (403 for Viewer, 200 for Admin).
    let (st, _) = send_json(&app, Method::GET, "/api/v1/system/health", Some(&viewer_key), None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = send_json(&app, Method::GET, "/api/v1/system/health", Some(&admin_key), None).await;
    assert_eq!(st, StatusCode::OK);

    // 2. Media poster_url rejects javascript: and protocol-relative // URLs.
    for bad_poster in ["javascript:alert(1)", "//evil.example/poster.jpg"] {
        let (st, _) = send_json(
            &app,
            Method::POST,
            "/api/v1/media/movies",
            Some(&admin_key),
            Some(json!({
                "title": "Bad Poster Movie",
                "poster_url": bad_poster
            })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "expected 400 for {bad_poster}");
    }

    // 3. Prowlarr sync rejects unsaved base_url / api_key overrides.
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/indexers/prowlarr/sync",
        Some(&admin_key),
        Some(json!({ "base_url": "http://127.0.0.1:9696" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 4. Indexer search rejects negative season and non-interactive query_override.
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/indexers/search",
        Some(&admin_key),
        Some(json!({
            "version_target_id": 1,
            "season": -1,
            "interactive": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/indexers/search",
        Some(&admin_key),
        Some(json!({
            "version_target_id": 1,
            "interactive": false,
            "query_override": "manual query"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 5. System backup label rejects control chars and >128 chars.
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/system/backups",
        Some(&admin_key),
        Some(json!({ "label": "bad\nlabel" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 6. Quality definition rejects out-of-range min_mb_per_min.
    let (st, _) = send_json(
        &app,
        Method::PATCH,
        "/api/v1/quality/definitions/1",
        Some(&admin_key),
        Some(json!({ "min_mb_per_min": 50000.0 })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 7. OIDC test requires interactive session + system.users and rejects embedded credentials via validate_base_url.
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/settings/auth/oidc/test",
        Some(&admin_key),
        Some(json!({ "issuer_url": "https://user:pass@idp.example.com" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/settings/auth/oidc/test",
        &admin_sess_headers,
        Some(json!({ "issuer_url": "https://user:pass@idp.example.com" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn wave_1b_general_settings_preserves_env_proxy_defaults() {
    let env_proxy = ProxyConfig::from_env_values_and_general(
        Some("https://marquee.env.test/sub"),
        Some("172.16.0.0/12"),
        Some("'self' https://dash.env.test"),
        false,
        None,
    );
    let (_dir, _rt, app, _admin, admin_key) =
        boot_admin_env("proxy_env_preserve.sqlite", env_proxy).await;

    // 1. GET /sub/api/v1/settings/general exposes active env defaults before any DB save.
    let (st, initial) = send_json(
        &app,
        Method::GET,
        "/sub/api/v1/settings/general",
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(initial["public_url"], "https://marquee.env.test/sub");
    assert_eq!(initial["trusted_proxies"], json!(["172.16.0.0/12"]));
    assert_eq!(initial["frame_ancestors"], "'self' https://dash.env.test");

    // 2. PUT /sub/api/v1/settings/general changing only log_level (omitting proxy fields) preserves all env defaults!
    let (st, updated_omit) = send_json(
        &app,
        Method::PUT,
        "/sub/api/v1/settings/general",
        Some(&admin_key),
        Some(json!({
            "instance_name": "Marquee Env",
            "timezone": "UTC",
            "language": "en",
            "log_level": "debug",
            "analytics_enabled": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "PUT omitting proxy fields failed: {updated_omit}");
    assert_eq!(updated_omit["log_level"], "debug");
    assert_eq!(updated_omit["public_url"], "https://marquee.env.test/sub");
    assert_eq!(updated_omit["trusted_proxies"], json!(["172.16.0.0/12"]));
    assert_eq!(updated_omit["frame_ancestors"], "'self' https://dash.env.test");

    // 3. PUT /sub/api/v1/settings/general sending empty proxy fields ALSO preserves env defaults!
    let (st, updated_empty) = send_json(
        &app,
        Method::PUT,
        "/sub/api/v1/settings/general",
        Some(&admin_key),
        Some(json!({
            "instance_name": "Marquee Env 2",
            "public_url": "",
            "trusted_proxies": [],
            "frame_ancestors": "",
            "timezone": "UTC",
            "language": "en",
            "log_level": "warn",
            "analytics_enabled": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "PUT with empty proxy fields failed: {updated_empty}");
    assert_eq!(updated_empty["log_level"], "warn");
    assert_eq!(updated_empty["public_url"], "https://marquee.env.test/sub");
    assert_eq!(updated_empty["trusted_proxies"], json!(["172.16.0.0/12"]));
    assert_eq!(updated_empty["frame_ancestors"], "'self' https://dash.env.test");

    // 3b. Explicitly sending "'self'" tightens frame_ancestors (a security-field change),
    //     so an API key must be rejected with 403 Forbidden.
    let (st, _tighten_rejected) = send_json(
        &app,
        Method::PUT,
        "/sub/api/v1/settings/general",
        Some(&admin_key),
        Some(json!({
            "instance_name": "Marquee Env 2",
            "public_url": "",
            "trusted_proxies": [],
            "frame_ancestors": "'self'",
            "timezone": "UTC",
            "language": "en",
            "log_level": "warn",
            "analytics_enabled": false
        })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::FORBIDDEN,
        "explicitly tightening frame_ancestors to 'self' via API key must be rejected"
    );

    // 4. Diagnostics still reflect all env defaults.
    let (st, diag) = send_json(
        &app,
        Method::GET,
        "/sub/api/v1/settings/general/proxy-diagnostics",
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(diag["active_public_url"], "https://marquee.env.test/sub");
    assert_eq!(diag["active_trusted_proxies"], json!(["172.16.0.0/12"]));
    assert_eq!(diag["active_frame_ancestors"], "'self' https://dash.env.test");
}

#[tokio::test]
async fn direct_lan_access_through_docker_gateway_works_alongside_public_url_and_blocks_csrf() {
    use axum::extract::ConnectInfo;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    let proxy = ProxyConfig::from_env_values_and_general(
        Some("https://marquee.example.com"),
        Some("172.16.0.0/12, 192.168.0.0/16"),
        None,
        false,
        None,
    );
    let (_dir, runtime, app, _admin, _api_key) =
        boot_admin_env("direct_lan_with_public_url.sqlite", proxy).await;

    let (_principal, session_token) = runtime
        .auth
        .login_local("admin", "StrongPassword123!", None, None)
        .await
        .expect("login_local");
    let cookie_header = format!("marquee_v2_session={session_token}");
    let docker_gw = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(172, 17, 0, 1)), 43210);

    // 1. Direct LAN POST arriving via Docker NAT gateway (inside TRUSTED_PROXIES, no X-Forwarded-*):
    //    cookie-authenticated API key creation from http://192.168.1.50:9897 succeeds.
    let mut lan_req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/security/api-keys")
        .header("cookie", &cookie_header)
        .header("x-requested-with", "Marquee")
        .header("host", "192.168.1.50:9897")
        .header("origin", "http://192.168.1.50:9897")
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::to_vec(&json!({
                "name": "LAN Test Key",
                "scopes": ["library.view"]
            }))
            .unwrap(),
        ))
        .unwrap();
    lan_req.extensions_mut().insert(ConnectInfo(docker_gw));
    let lan_res = app.clone().oneshot(lan_req).await.unwrap();
    assert_eq!(lan_res.status(), StatusCode::CREATED);

    // 2. Cross-origin CSRF attempt from an attacker site is still rejected with 403.
    let mut evil_req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/security/api-keys")
        .header("cookie", &cookie_header)
        .header("x-requested-with", "Marquee")
        .header("host", "192.168.1.50:9897")
        .header("origin", "https://evil.example")
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::to_vec(&json!({
                "name": "Evil Key",
                "scopes": ["library.view"]
            }))
            .unwrap(),
        ))
        .unwrap();
    evil_req.extensions_mut().insert(ConnectInfo(docker_gw));
    let evil_res = app.clone().oneshot(evil_req).await.unwrap();
    assert_eq!(evil_res.status(), StatusCode::FORBIDDEN);

    // 3. Proxied tunnel request (forwarding headers present, even if proxy rewrites Host to LAN IP):
    //    Origin https://marquee.example.com succeeds, while http://192.168.1.50:9897 is rejected.
    let mut proxied_ok = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/security/api-keys")
        .header("cookie", &cookie_header)
        .header("x-requested-with", "Marquee")
        .header("host", "192.168.1.50:9897")
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-for", "203.0.113.5")
        .header("origin", "https://marquee.example.com")
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::to_vec(&json!({
                "name": "Tunnel Key",
                "scopes": ["library.view"]
            }))
            .unwrap(),
        ))
        .unwrap();
    proxied_ok.extensions_mut().insert(ConnectInfo(docker_gw));
    let proxied_ok_res = app.clone().oneshot(proxied_ok).await.unwrap();
    assert_eq!(proxied_ok_res.status(), StatusCode::CREATED);

    let mut proxied_mismatch = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/security/api-keys")
        .header("cookie", &cookie_header)
        .header("x-requested-with", "Marquee")
        .header("host", "192.168.1.50:9897")
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-for", "203.0.113.5")
        .header("origin", "http://192.168.1.50:9897")
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::to_vec(&json!({
                "name": "Mismatch Key",
                "scopes": ["library.view"]
            }))
            .unwrap(),
        ))
        .unwrap();
    proxied_mismatch
        .extensions_mut()
        .insert(ConnectInfo(docker_gw));
    let proxied_mismatch_res = app.clone().oneshot(proxied_mismatch).await.unwrap();
    assert_eq!(proxied_mismatch_res.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn login_cookie_secure_flag_matches_lan_http_vs_https_public_origin() {
    use axum::extract::ConnectInfo;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    fn has_secure_attr(set_cookie: &str) -> bool {
        set_cookie
            .split(';')
            .any(|part| part.trim().eq_ignore_ascii_case("Secure"))
    }

    let proxy = ProxyConfig::from_env_values_and_general(
        Some("https://marquee.example.com"),
        Some("172.16.0.0/12"),
        None,
        false,
        None,
    );
    let (_dir, _runtime, app, _admin, _api_key) =
        boot_admin_env("lan_cookie_secure.sqlite", proxy).await;
    let login_body = || {
        serde_json::to_vec(&json!({
            "username": "admin",
            "password": "StrongPassword123!"
        }))
        .unwrap()
    };
    let docker_gw = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(172, 17, 0, 1)), 43211);
    let lan_peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 0, 50)), 43212);

    // 1. Direct HTTP LAN login omits Secure so browsers retain the session cookie.
    let mut lan_login = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/auth/login")
        .header("x-requested-with", "Marquee")
        .header("host", "192.168.0.19:9898")
        .header("origin", "http://192.168.0.19:9898")
        .header("content-type", "application/json")
        .body(Body::from(login_body()))
        .unwrap();
    lan_login.extensions_mut().insert(ConnectInfo(docker_gw));
    let lan_login_res = app.clone().oneshot(lan_login).await.unwrap();
    assert_eq!(lan_login_res.status(), StatusCode::OK);
    let lan_set_cookie = lan_login_res
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .expect("Set-Cookie header")
        .to_string();
    assert!(lan_set_cookie.contains("HttpOnly"), "{lan_set_cookie}");
    assert!(lan_set_cookie.contains("SameSite=Lax"), "{lan_set_cookie}");
    assert!(
        !has_secure_attr(&lan_set_cookie),
        "direct HTTP LAN login must not set Secure: {lan_set_cookie}"
    );
    let cookie_pair = lan_set_cookie.split(';').next().unwrap().to_string();

    // Session works on subsequent GET /api/v1/auth/me.
    let mut me_req = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/auth/me")
        .header("cookie", &cookie_pair)
        .header("host", "192.168.0.19:9898")
        .body(Body::empty())
        .unwrap();
    me_req.extensions_mut().insert(ConnectInfo(docker_gw));
    assert_eq!(
        app.clone().oneshot(me_req).await.unwrap().status(),
        StatusCode::OK
    );

    // Logout clears cookie without Secure on direct HTTP LAN.
    let mut lan_logout = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/auth/logout")
        .header("cookie", &cookie_pair)
        .header("x-requested-with", "Marquee")
        .header("host", "192.168.0.19:9898")
        .header("origin", "http://192.168.0.19:9898")
        .body(Body::empty())
        .unwrap();
    lan_logout.extensions_mut().insert(ConnectInfo(docker_gw));
    let lan_logout_res = app.clone().oneshot(lan_logout).await.unwrap();
    assert_eq!(lan_logout_res.status(), StatusCode::NO_CONTENT);
    let logout_set_cookie = lan_logout_res
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .expect("logout Set-Cookie");
    assert!(
        !has_secure_attr(logout_set_cookie),
        "direct HTTP LAN logout must clear cookie without Secure: {logout_set_cookie}"
    );

    // 2. Trusted HTTPS proxy login sets Secure.
    let mut trusted_login = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/auth/login")
        .header("x-requested-with", "Marquee")
        .header("host", "marquee.example.com")
        .header("origin", "https://marquee.example.com")
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-for", "203.0.113.20")
        .header("content-type", "application/json")
        .body(Body::from(login_body()))
        .unwrap();
    trusted_login
        .extensions_mut()
        .insert(ConnectInfo(docker_gw));
    let trusted_res = app.clone().oneshot(trusted_login).await.unwrap();
    assert_eq!(trusted_res.status(), StatusCode::OK);
    let trusted_cookie = trusted_res
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .expect("trusted Set-Cookie");
    assert!(
        has_secure_attr(trusted_cookie),
        "trusted HTTPS proxy login must set Secure: {trusted_cookie}"
    );

    // 3. Untrusted HTTPS proxy matching PUBLIC_URL origin also sets Secure.
    let mut untrusted_public = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/auth/login")
        .header("x-requested-with", "Marquee")
        .header("host", "192.168.0.19:9898")
        .header("origin", "https://marquee.example.com")
        .header("content-type", "application/json")
        .body(Body::from(login_body()))
        .unwrap();
    untrusted_public
        .extensions_mut()
        .insert(ConnectInfo(lan_peer));
    let untrusted_res = app.clone().oneshot(untrusted_public).await.unwrap();
    assert_eq!(untrusted_res.status(), StatusCode::OK);
    let untrusted_cookie = untrusted_res
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .expect("untrusted public Set-Cookie");
    assert!(
        has_secure_attr(untrusted_cookie),
        "untrusted HTTPS proxy targeting PUBLIC_URL must set Secure: {untrusted_cookie}"
    );
}




