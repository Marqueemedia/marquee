use axum::http::StatusCode;

use crate::common::{boot_test_env, get_json};

#[tokio::test]
async fn health_openapi_and_arr_discovery_smoke() {
    let (_dir, _runtime, app) = boot_test_env("server_smoke.sqlite").await;

    let (status, healthz) = get_json(&app, "/healthz").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(healthz["status"], "ok");
    assert_eq!(healthz["database"]["engine"], "sqlite");
    assert_eq!(healthz["database"]["status"], "ok");

    let (status, api_health) = get_json(&app, "/api/v1/health").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(api_health["status"], "ok");

    let (status, openapi) = get_json(&app, "/api/v1/openapi.json").await;
    assert_eq!(status, StatusCode::OK);
    assert!(openapi["openapi"].as_str().is_some());
    assert!(openapi["paths"]["/api/v1/health"]["get"].is_object());

    for arr_info_uri in ["/api", "/radarr/api", "/sonarr/api", "/arr/library/1/api"] {
        let (status, body) = get_json(&app, arr_info_uri).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["current"], "v3");
        assert_eq!(body["deprecated"], serde_json::json!([]));
    }

    // Arr v3 /system/status must fail closed without a valid API key across all mounts.
    for protected_uri in [
        "/api/v3/system/status",
        "/radarr/api/v3/system/status",
        "/sonarr/api/v3/system/status",
        "/arr/library/1/api/v3/system/status",
    ] {
        let (status, _) = get_json(&app, protected_uri).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
}
