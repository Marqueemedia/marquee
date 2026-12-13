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

use crate::common::{boot_admin_env, send_json};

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
    //    https://marquee.kmartel.com behind an untrusted Pangolin proxy is rejected with 403.
    let mut blocked_req = Request::builder()
        .method(Method::PUT)
        .uri("/api/v1/settings/general")
        .header("cookie", &cookie_header)
        .header("x-requested-with", "Marquee")
        .header("origin", "https://marquee.kmartel.com")
        .header("host", "marquee.kmartel.com")
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-host", "marquee.kmartel.com")
        .header("x-forwarded-for", "203.0.113.42")
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::to_vec(&json!({
                "instance_name": "Marquee",
                "public_url": "https://marquee.kmartel.com",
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
                "public_url": "https://marquee.kmartel.com",
                "trusted_proxies": ["127.0.0.1/32", "172.16.0.0/12"],
                "frame_ancestors": "'self' https://home.kmartel.com",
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
        .header("origin", "https://marquee.kmartel.com")
        .header("host", "marquee.kmartel.com")
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-host", "marquee.kmartel.com")
        .header("x-forwarded-for", "203.0.113.42")
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::to_vec(&json!({
                "instance_name": "Marquee Live",
                "public_url": "https://marquee.kmartel.com",
                "trusted_proxies": ["127.0.0.1/32", "172.16.0.0/12"],
                "frame_ancestors": "'self' https://home.kmartel.com",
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
        csp.contains("frame-ancestors 'self' https://home.kmartel.com"),
        "expected updated CSP frame-ancestors, got: {csp}"
    );

    // 4. Diagnostics immediately reflect the trusted proxy, HTTPS, client IP, and live config.
    let mut diag_req = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/settings/general/proxy-diagnostics")
        .header("cookie", &cookie_header)
        .header("host", "marquee.kmartel.com")
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-host", "marquee.kmartel.com")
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
    assert_eq!(diag_json["effective_origin"], "https://marquee.kmartel.com");
    assert_eq!(diag_json["active_public_url"], "https://marquee.kmartel.com");
    assert_eq!(diag_json["mounted_base_path"], "");
    assert_eq!(diag_json["active_base_path"], "");

    // 5. Invalid trusted proxy CIDR and wildcard frame_ancestors are rejected with 400.
    let mut bad_cidr_req = Request::builder()
        .method(Method::PUT)
        .uri("/api/v1/settings/general")
        .header("cookie", &cookie_header)
        .header("x-requested-with", "Marquee")
        .header("origin", "https://marquee.kmartel.com")
        .header("host", "marquee.kmartel.com")
        .header("x-forwarded-proto", "https")
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::to_vec(&json!({
                "instance_name": "Marquee Live",
                "public_url": "https://marquee.kmartel.com",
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
        .header("origin", "https://marquee.kmartel.com")
        .header("host", "marquee.kmartel.com")
        .header("x-forwarded-proto", "https")
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::to_vec(&json!({
                "instance_name": "Marquee Live",
                "public_url": "https://marquee.kmartel.com",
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

    let (_dir, _runtime, app, _admin, api_key) = boot_env().await;

    // 1. Save public_url + trusted_proxies via PUT /api/v1/settings/general (using API key).
    let (save_status, _) = send_json(
        &app,
        Method::PUT,
        "/api/v1/settings/general",
        Some(&api_key),
        Some(json!({
            "instance_name": "Marquee",
            "public_url": "https://marquee.kmartel.com",
            "trusted_proxies": ["127.0.0.1/32"],
            "frame_ancestors": "'self'",
            "timezone": "UTC",
            "language": "en",
            "log_level": "info",
            "analytics_enabled": false
        })),
    )
    .await;
    assert_eq!(save_status, StatusCode::OK);

    // 2. Configure Forward-Auth with Authentik preset + pipe-delimited groups_header + group_role_map.
    let (get_auth_status, mut auth_payload) = send_json(
        &app,
        Method::GET,
        "/api/v1/settings/auth",
        Some(&api_key),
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
    let (auth_save_status, auth_saved) = send_json(
        &app,
        Method::PUT,
        "/api/v1/settings/auth",
        Some(&api_key),
        Some(auth_payload),
    )
    .await;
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
    let (ts_gen_status, _) = send_json(
        &app,
        Method::PUT,
        "/api/v1/settings/general",
        Some(&api_key),
        Some(json!({
            "instance_name": "Marquee",
            "public_url": "https://box.tail1234.ts.net",
            "trusted_proxies": ["127.0.0.1/32", "::1/128", "172.16.0.0/12", "100.64.0.0/10"],
            "frame_ancestors": "'self'",
            "timezone": "UTC",
            "language": "en",
            "log_level": "info",
            "analytics_enabled": false
        })),
    )
    .await;
    assert_eq!(ts_gen_status, StatusCode::OK);

    let (_, mut ts_auth) = send_json(
        &app,
        Method::GET,
        "/api/v1/settings/auth",
        Some(&api_key),
        None,
    )
    .await;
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
    let (ts_save_status, _) = send_json(
        &app,
        Method::PUT,
        "/api/v1/settings/auth",
        Some(&api_key),
        Some(ts_auth),
    )
    .await;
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
    let (_, mut cf_auth) = send_json(
        &app,
        Method::GET,
        "/api/v1/settings/auth",
        Some(&api_key),
        None,
    )
    .await;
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
    let (cf_save_status, _) = send_json(
        &app,
        Method::PUT,
        "/api/v1/settings/auth",
        Some(&api_key),
        Some(cf_auth),
    )
    .await;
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
    let mut got_429 = None;
    for _ in 0..15 {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/auth/login")
                    .header("X-Requested-With", "Marquee")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"username":"nobody","password":"badpassword"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        if res.status() == StatusCode::TOO_MANY_REQUESTS {
            got_429 = Some(res);
            break;
        }
    }
    let rate_res = got_429.expect("expected 429 Too Many Requests after burst");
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



