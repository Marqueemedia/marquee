use std::sync::Arc;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use http_body_util::BodyExt;
use serde_json::Value;
use tempfile::TempDir;
use tower::ServiceExt;

use marquee_core::{
    AppRuntime, AuthPrincipal, SecretKey, SetupRequest, connect_migrate_and_bootstrap,
};
use marquee_domain::naming::MediaManagementConfig;
use marquee_integrations::HttpClientFactory;
use marquee_server::{ProxyConfig, build_router};

/// Boots an isolated SQLite-backed `AppRuntime` and Axum router in a temporary directory.
pub async fn boot_test_env(db_filename: &str) -> (TempDir, Arc<AppRuntime>, axum::Router) {
    boot_test_env_with_proxy(db_filename, ProxyConfig::default()).await
}

/// Boots an isolated SQLite-backed `AppRuntime` and Axum router with a custom `ProxyConfig`.
pub async fn boot_test_env_with_proxy(
    db_filename: &str,
    proxy: ProxyConfig,
) -> (TempDir, Arc<AppRuntime>, axum::Router) {
    let dir = TempDir::new().expect("temp dir");
    let db_path = dir.path().join(db_filename);
    let url = format!("sqlite://{}?mode=rwc", db_path.display());
    let db = connect_migrate_and_bootstrap(&url)
        .await
        .expect("connect and bootstrap");
    let key = Arc::new(SecretKey::ephemeral_for_tests());
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).expect("create test data_dir");
    let runtime = Arc::new(AppRuntime::with_options(
        db,
        key.clone(),
        key.source,
        HttpClientFactory::new_default(),
        data_dir,
    ));
    let app = build_router(runtime.clone(), proxy);
    (dir, runtime, app)
}

/// Boots an isolated server environment with ffprobe disabled, an initial Admin account
/// (`admin` / `StrongPassword123!`), and an unrestricted API key.
pub async fn boot_admin_env(
    db_filename: &str,
    proxy: ProxyConfig,
) -> (TempDir, Arc<AppRuntime>, axum::Router, AuthPrincipal, String) {
    let (dir, runtime, app) = boot_test_env_with_proxy(db_filename, proxy).await;
    let mut cfg = MediaManagementConfig::preset_trash();
    cfg.use_ffprobe = false;
    runtime
        .importer
        .update_media_management_config(cfg)
        .await
        .expect("disable ffprobe");

    let (admin, _) = runtime
        .auth
        .initial_setup(
            SetupRequest {
                username: "admin".to_string(),
                email: Some("admin@example.com".to_string()),
                password: secrecy::SecretString::from("StrongPassword123!".to_string()),
            },
            None,
            None,
        )
        .await
        .expect("initial setup");
    let (_, api_key) = runtime
        .auth
        .create_api_key(admin.user_id, "Integration Test Key", None)
        .await
        .expect("create api key");

    (dir, runtime, app, admin, api_key)
}

pub async fn get_json(app: &axum::Router, uri: &str) -> (StatusCode, Value) {
    let res = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let json: Value = serde_json::from_slice(&bytes).expect("valid json body");
    (status, json)
}

pub async fn send_with_raw(
    app: &axum::Router,
    method: Method,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> (StatusCode, Option<String>, String, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    let req_body = if let Some(b) = body {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
        Body::from(serde_json::to_vec(&b).unwrap())
    } else {
        Body::empty()
    };

    let res = app
        .clone()
        .oneshot(builder.body(req_body).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let set_cookie = res
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.split(';').next().unwrap_or(s).to_string());
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let raw = String::from_utf8_lossy(&bytes).to_string();
    let json = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, set_cookie, raw, json)
}

pub async fn send(
    app: &axum::Router,
    method: Method,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> (StatusCode, Option<String>, Value) {
    let (status, set_cookie, _raw, json) = send_with_raw(app, method, uri, headers, body).await;
    (status, set_cookie, json)
}

pub async fn send_json(
    app: &axum::Router,
    method: Method,
    uri: &str,
    api_key: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut headers = vec![("X-Requested-With", "Marquee")];
    if let Some(k) = api_key {
        headers.push(("X-Api-Key", k));
    }
    let (status, _, _, json) = send_with_raw(app, method, uri, &headers, body).await;
    (status, json)
}
