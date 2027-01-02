//! Top-level Axum router assembly, OpenAPI 3.1 aggregation, and middleware stack wiring.
//!
//! Mounts `/healthz`, `/api/docs`, `/api/v1/*`, Arr v3 compatibility bridges (`/api/v3`, `/radarr`,
//! `/sonarr`, `/arr/library/{library_id}`), and embedded SPA assets under optional `PUBLIC_URL` subpaths.
//! Does *not* own individual middleware implementations (`router::layers`, `middleware/`).
//! Invariants: initializes `cookie_failure_limiter` (60/min burst 20); keeps `/healthz` outside
//! concurrency load shedding; mounts SSE outside the 120s HTTP request timeout layer.

mod layers;
mod mediacover;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{StatusCode, header},
    middleware,
    response::IntoResponse,
    routing::get,
};
use serde::Serialize;
use tokio::sync::Semaphore;
use tower::ServiceBuilder;
use tower_http::{
    catch_panic::CatchPanicLayer, compression::CompressionLayer, timeout::TimeoutLayer,
};
use utoipa::{
    Modify, OpenApi, ToSchema,
    openapi::security::{ApiKey, ApiKeyValue, HttpAuthScheme, HttpBuilder, SecurityScheme},
};
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_arr_v3::ArrScope;
use marquee_core::AppRuntime;
use marquee_db::DbEngine;

use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{
    AuthRateLimiter, MAX_PENDING_SECURITY_AUDITS, MAX_SSE_CONNECTIONS, SESSION_COOKIE_NAME,
    SecurityAuditLimiter, ServerState, csrf_guard_middleware, security_audit_middleware,
    security_headers_middleware,
};
use crate::proxy::{ProxyConfig, ProxyConfigHandle, proxy_context_middleware};
use crate::routes;

use self::layers::{
    concurrency_load_shed_middleware, error_request_id_middleware, handle_panic_response,
    http_access_log_middleware, request_id_middleware,
};

const MAX_REQUEST_BODY_BYTES: usize = 2 * 1024 * 1024;
const MAX_CONCURRENT_REQUESTS: usize = 512;

struct SecurityAddon;

impl Modify for SecurityAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        if let Some(components) = openapi.components.as_mut() {
            components.add_security_scheme(
                "CookieAuth",
                SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::new(SESSION_COOKIE_NAME))),
            );
            components.add_security_scheme(
                "BearerAuth",
                SecurityScheme::Http(
                    HttpBuilder::new()
                        .scheme(HttpAuthScheme::Bearer)
                        .bearer_format("API Key")
                        .build(),
                ),
            );
            components.add_security_scheme(
                "ApiKeyAuth",
                SecurityScheme::ApiKey(ApiKey::Header(ApiKeyValue::new("X-Api-Key"))),
            );
        }
    }
}

#[derive(OpenApi)]
#[openapi(
    info(
        title = "Marquee v2 API",
        version = env!("CARGO_PKG_VERSION"),
        description = "Self-contained media management API (v2.0)"
    ),
    modifiers(&SecurityAddon),
    tags(
        (name = "Health", description = "Health and readiness probes"),
        (name = "Dashboard", description = "SQL-backed dashboard overview"),
        (name = "Auth", description = "Authentication, setup, and external providers"),
        (name = "Mobile", description = "Native mobile companion handshake, URL resolver, home, push devices, inbox, and Live Activities"),
        (name = "IAM", description = "Users, roles, and RBAC overrides"),
        (name = "Security", description = "API keys, sessions, and audit logs"),
        (name = "Events", description = "Real-time Server-Sent Events stream"),
        (name = "Tags", description = "First-class entity tags"),
        (name = "Libraries", description = "Libraries, root folders, browse, virtual libraries, and scans"),
        (name = "Routing", description = "Versions, multi-library preferences, routing rules, simulation, and reconciliation"),
        (name = "Media", description = "Catalog media items, episodes, genres, and anime mappings"),
        (name = "People", description = "Cast, crew, and person filmographies"),
        (name = "Targets", description = "Multi-version targets and monitoring"),
        (name = "Files", description = "Tracked media files"),
        (name = "Collections", description = "Movie collections"),
        (name = "Wanted", description = "Missing and cutoff-unmet queues"),
        (name = "Calendar", description = "Upcoming episodes, releases, and iCalendar feed"),
        (name = "Discover", description = "TMDB discovery shelves and personalized watchlist shelf"),
        (name = "Requests", description = "Media request workflows, quotas, and approvals"),
        (name = "Account", description = "Self-service account links and request preferences"),
        (name = "Invites", description = "Shareable user invite management"),
        (name = "Watchlist", description = "Per-user media watchlist bookmarks"),
        (name = "Retention", description = "Lifecycle & storage retention rules, safety gates, and dry-run preview"),
        (name = "Subtitles", description = "Native subtitle providers, profiles, inventory, wanted queue, and timing sync"),
        (name = "Import Lists", description = "External import lists, OAuth grants, and multi-user sharing"),
        (name = "Quality", description = "Quality definitions, profiles, custom/release/delay profiles, and sync sources"),
        (name = "Indexers", description = "Torznab/Newznab indexers and search"),
        (name = "Downloads", description = "Download clients, queue, grabs, delayed releases, history, and blocklist"),
        (name = "MediaManagement", description = "Naming, hygiene, organize, manual import, and exclusions"),
        (name = "MediaServers", description = "Plex, Jellyfin, Emby, and Silo integration"),
        (name = "ActivityMonitors", description = "Tracearr and Tautulli streaming activity monitor providers"),
        (name = "Activity", description = "Normalized live streams, stream termination, watch history, stats, users, and violations"),
        (name = "Notifications", description = "Notification channels"),
        (name = "Settings", description = "Typed general, auth, automation, and metadata settings"),
        (name = "Jobs", description = "Persistent background jobs and schedules"),
        (name = "System", description = "System status, health, diskspace, diagnostics, filesystem, and backups"),
        (name = "Logs", description = "Application log files and secret-redacted tail")
    )
)]
struct ApiDoc;

#[derive(Serialize, ToSchema)]
pub struct HealthResponse {
    pub status: &'static str,
    pub version: &'static str,
    pub database: DatabaseHealth,
}

#[derive(Serialize, ToSchema)]
pub struct DatabaseHealth {
    pub engine: DbEngine,
    pub status: &'static str,
}

#[utoipa::path(
    get,
    path = "/health",
    tag = "Health",
    responses(
        (status = 200, description = "Service and database healthy", body = HealthResponse),
        (status = 503, description = "Database unavailable", body = ErrorEnvelope)
    )
)]
async fn api_health(State(state): State<Arc<ServerState>>) -> Result<Json<HealthResponse>, ApiError> {
    match state.runtime.db.health_check().await {
        Ok(engine) => Ok(Json(HealthResponse {
            status: "ok",
            version: env!("CARGO_PKG_VERSION"),
            database: DatabaseHealth {
                engine,
                status: "ok",
            },
        })),
        Err(err) => {
            tracing::error!(error = ?err, "health check failed");
            Err(ApiError::ServiceUnavailable("Database unavailable".to_string()))
        }
    }
}

async fn healthz(state: State<Arc<ServerState>>) -> impl IntoResponse {
    api_health(state).await
}

async fn api_not_found() -> ApiError {
    ApiError::NotFound
}

fn v1_openapi_router(
    auth_rate_limiter: Arc<AuthRateLimiter>,
    audit_state: Option<Arc<ServerState>>,
) -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(api_health))
        .merge(routes::dashboard::router())
        .merge(routes::analytics::router())
        .merge(routes::auth::router(auth_rate_limiter, audit_state))
        .merge(routes::iam::router())
        .merge(routes::security::router())
        .merge(routes::tags::router())
        .merge(routes::requests::router())
        .merge(routes::retention::router())
        .merge(routes::subtitles::router())
        .merge(routes::routing::router())
        .merge(routes::libraries::router())
        .merge(routes::media::router())
        .merge(routes::mobile::router())
        .merge(routes::quality::router())
        .merge(routes::acquisition::router())
        .merge(routes::media_management::router())
        .merge(routes::import_lists::router())
        .merge(routes::account_lists::router())
        .merge(routes::integrations::router())
        .merge(routes::activity_monitors::router())
        .merge(routes::activity::router())
        .merge(routes::settings::router())
        .merge(routes::jobs::router())
        .merge(routes::system::router())
}

fn v1_sse_openapi_router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new().routes(routes!(routes::events::sse_events))
}

/// Builds the complete internal OpenAPI 3.1 document for `/api/v1/*` (paths prefixed with `/api/v1`).
pub fn openapi_document() -> utoipa::openapi::OpenApi {
    let limiter = Arc::new(AuthRateLimiter::new(20, 10));
    let (_, openapi) = OpenApiRouter::with_openapi(ApiDoc::openapi())
        .nest(
            "/api/v1",
            v1_openapi_router(limiter, None).merge(v1_sse_openapi_router()),
        )
        .split_for_parts();
    openapi
}

pub fn build_router(runtime: Arc<AppRuntime>, proxy: ProxyConfig) -> Router {
    build_router_with_concurrency_semaphore(
        runtime,
        proxy,
        Arc::new(Semaphore::new(MAX_CONCURRENT_REQUESTS)),
    )
}

fn build_router_with_concurrency_semaphore(
    runtime: Arc<AppRuntime>,
    mut proxy: ProxyConfig,
    concurrency_semaphore: Arc<Semaphore>,
) -> Router {
    if proxy.mounted_base_path.is_empty() && !proxy.base_path.is_empty() {
        proxy.mounted_base_path = proxy.base_path.clone();
    }
    let mounted_base_path = proxy.mounted_base_path.clone();
    runtime.set_env_trusted_proxies_configured(proxy.has_env_trusted_proxies());
    let proxy_handle = ProxyConfigHandle::new(proxy);
    let auth_rate_limiter = Arc::new(AuthRateLimiter::new(20, 10));
    let api_key_failure_limiter = Arc::new(AuthRateLimiter::new(20, 10));
    let cookie_failure_limiter = Arc::new(AuthRateLimiter::new(60, 20));
    let arr_failure_limiter: Arc<dyn marquee_arr_v3::FailedCredentialLimiter> =
        api_key_failure_limiter.clone();
    let state = Arc::new(ServerState {
        runtime: runtime.clone(),
        proxy: proxy_handle.clone(),
        sse_semaphore: Arc::new(Semaphore::new(MAX_SSE_CONNECTIONS)),
        sse_admin_semaphore: Arc::new(Semaphore::new(crate::middleware::MAX_SSE_ADMIN_OVERFLOW)),
        sse_user_counts: Arc::new(Mutex::new(HashMap::new())),
        auth_rate_limiter: auth_rate_limiter.clone(),
        api_key_failure_limiter,
        cookie_failure_limiter,
        security_audit_limiter: Arc::new(SecurityAuditLimiter::new(5, 3)),
        ops_rate_limiter: Arc::new(SecurityAuditLimiter::new(10, 5)),
        interactive_rate_limiter: Arc::new(SecurityAuditLimiter::new(60, 20)),
        security_audit_semaphore: Arc::new(Semaphore::new(MAX_PENDING_SECURITY_AUDITS)),
        general_settings_lock: Arc::new(tokio::sync::Mutex::new(())),
    });

    let public_openapi = crate::openapi_public::public_openapi_document();
    let openapi_bytes =
        Bytes::from(serde_json::to_vec(&public_openapi).unwrap_or_else(|_| b"{}".to_vec()));

    let (v1_timed_router, _) =
        v1_openapi_router(auth_rate_limiter.clone(), Some(state.clone())).split_for_parts();
    let (v1_sse_router, _) = v1_sse_openapi_router().split_for_parts();

    let api_v1_timed = v1_timed_router
        .route(
            "/openapi.json",
            get(move || {
                let bytes = openapi_bytes.clone();
                async move { ([(header::CONTENT_TYPE, "application/json")], bytes) }
            }),
        )
        .fallback(api_not_found)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            security_audit_middleware,
        ))
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            Duration::from_secs(120),
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            csrf_guard_middleware,
        ));

    // Mount SSE outside the 120-second HTTP request timeout layer.
    let api_v1 = v1_sse_router
        .layer(middleware::from_fn_with_state(
            state.clone(),
            security_audit_middleware,
        ))
        .merge(api_v1_timed)
        .layer(middleware::from_fn(error_request_id_middleware));

    let arr_timeout =
        TimeoutLayer::with_status_code(StatusCode::REQUEST_TIMEOUT, Duration::from_secs(30));

    let core_app = Router::new()
        .route("/ping", get(marquee_arr_v3::arr_ping))
        .route("/radarr/ping", get(marquee_arr_v3::arr_ping))
        .route("/sonarr/ping", get(marquee_arr_v3::arr_ping))
        .route(
            "/arr/library/{library_id}/ping",
            get(marquee_arr_v3::arr_ping),
        )
        .route("/api", get(marquee_arr_v3::api_version_info))
        .route("/api/", get(marquee_arr_v3::api_version_info))
        .route("/api/docs", get(crate::docs_ui::api_docs_html))
        .route(
            "/api/docs/",
            get(crate::docs_ui::api_docs_trailing_slash_redirect),
        )
        .route("/api/docs/app.css", get(crate::docs_ui::api_docs_css))
        .route("/api/docs/app.js", get(crate::docs_ui::api_docs_js))
        .route("/radarr/api", get(marquee_arr_v3::api_version_info))
        .route("/radarr/api/", get(marquee_arr_v3::api_version_info))
        .route("/sonarr/api", get(marquee_arr_v3::api_version_info))
        .route("/sonarr/api/", get(marquee_arr_v3::api_version_info))
        .route(
            "/arr/library/{library_id}/api",
            get(marquee_arr_v3::api_version_info),
        )
        .route(
            "/arr/library/{library_id}/api/",
            get(marquee_arr_v3::api_version_info),
        )
        .nest("/api/v1", api_v1)
        .merge(
            mediacover::mediacover_routes(state.clone())
                .layer(arr_timeout)
                .layer(middleware::from_fn(error_request_id_middleware)),
        )
        .nest(
            "/api/v3",
            marquee_arr_v3::router_with_limiter(
                ArrScope::Unified,
                runtime.clone(),
                Some(arr_failure_limiter.clone()),
            )
            .with_state(runtime.clone())
            .layer(middleware::from_fn_with_state(
                state.clone(),
                security_audit_middleware,
            ))
            .layer(arr_timeout),
        )
        .nest(
            "/radarr/api/v3",
            marquee_arr_v3::router_with_limiter(
                ArrScope::Radarr,
                runtime.clone(),
                Some(arr_failure_limiter.clone()),
            )
            .with_state(runtime.clone())
            .layer(middleware::from_fn_with_state(
                state.clone(),
                security_audit_middleware,
            ))
            .layer(arr_timeout),
        )
        .nest(
            "/sonarr/api/v3",
            marquee_arr_v3::router_with_limiter(
                ArrScope::Sonarr,
                runtime.clone(),
                Some(arr_failure_limiter.clone()),
            )
            .with_state(runtime.clone())
            .layer(middleware::from_fn_with_state(
                state.clone(),
                security_audit_middleware,
            ))
            .layer(arr_timeout),
        )
        .nest(
            "/arr/library/{library_id}/api/v3",
            marquee_arr_v3::library_scoped_router_with_limiter(
                runtime.clone(),
                Some(arr_failure_limiter),
            )
            .with_state(runtime)
            .layer(middleware::from_fn_with_state(
                state.clone(),
                security_audit_middleware,
            ))
            .layer(arr_timeout),
        );

    let spa_proxy = proxy_handle.clone();
    let core_app = core_app.fallback(
        move |method: axum::http::Method,
              uri: axum::http::Uri,
              headers: axum::http::HeaderMap| {
            let proxy = spa_proxy.clone();
            async move { crate::spa::spa_fallback(proxy, method, uri, headers).await }
        },
    );

    let limited_app = if mounted_base_path.is_empty() {
        core_app
    } else {
        Router::new().nest(&mounted_base_path, core_app)
    }
    .layer(middleware::from_fn_with_state(
        concurrency_semaphore,
        concurrency_load_shed_middleware,
    ));

    let mut healthz_routes = Router::new().route("/healthz", get(healthz));
    if !mounted_base_path.is_empty() {
        healthz_routes =
            healthz_routes.route(&format!("{mounted_base_path}/healthz"), get(healthz));
    }
    let combined = healthz_routes.merge(limited_app);

    let outer_layers = ServiceBuilder::new()
        .layer(DefaultBodyLimit::max(MAX_REQUEST_BODY_BYTES))
        .layer(middleware::from_fn(request_id_middleware))
        .layer(middleware::from_fn(http_access_log_middleware))
        .layer(CompressionLayer::new())
        .layer(middleware::from_fn_with_state(
            proxy_handle.clone(),
            proxy_context_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            proxy_handle,
            security_headers_middleware,
        ))
        .layer(CatchPanicLayer::custom(handle_panic_response));

    combined.with_state(state).layer(outer_layers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use marquee_core::SecretKey;
    use tower::ServiceExt;

    #[tokio::test]
    async fn healthz_bypasses_concurrency_limit_while_api_load_sheds_with_503() {
        let db = marquee_core::connect_migrate_and_bootstrap("sqlite::memory:")
            .await
            .unwrap();
        let secret = Arc::new(SecretKey::ephemeral_for_tests());
        let runtime = Arc::new(AppRuntime::new(db, secret));

        let sem = Arc::new(Semaphore::new(1));
        let mut proxy = ProxyConfig::default();
        proxy.base_path = "/marquee".to_string();
        proxy.mounted_base_path = "/marquee".to_string();

        let app = build_router_with_concurrency_semaphore(runtime, proxy, sem.clone());
        let held_permit = sem.clone().acquire_owned().await.unwrap();

        let api_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/marquee/api/v1/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(api_res.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            api_res
                .headers()
                .get(header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok()),
            Some("5")
        );
        let body = api_res.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["code"], "service_unavailable");
        assert!(json["request_id"].as_str().is_some());

        for path in ["/healthz", "/marquee/healthz"] {
            let hz_res = app
                .clone()
                .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(
                hz_res.status(),
                StatusCode::OK,
                "expected {path} to bypass concurrency limit and return 200 OK"
            );
        }

        drop(held_permit);
        let recovered = app
            .oneshot(
                Request::builder()
                    .uri("/marquee/api/v1/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(recovered.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn error_request_id_middleware_returns_json_envelope_for_oversized_chunked_error() {
        use axum::response::Response;
        let oversized_app = Router::new()
            .route(
                "/big-error",
                get(|| async {
                    let big_chunk = "x".repeat(70 * 1024);
                    let stream = futures::stream::once(async move {
                        Ok::<Bytes, std::io::Error>(Bytes::from(format!(
                            "{{\"error\":\"{big_chunk}\",\"code\":\"bad_request\"}}"
                        )))
                    });
                    Response::builder()
                        .status(StatusCode::INTERNAL_SERVER_ERROR)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from_stream(stream))
                        .unwrap()
                }),
            )
            .layer(middleware::from_fn(error_request_id_middleware))
            .layer(middleware::from_fn(self::layers::request_id_middleware));

        let res = oversized_app
            .oneshot(
                Request::builder()
                    .uri("/big-error")
                    .header("x-request-id", "req_test_big_err")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let body = res.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["error"], "Error response too large");
        assert_eq!(json["code"], "internal_error");
        assert_eq!(json["request_id"], "req_test_big_err");
    }

    #[tokio::test]
    async fn catch_panic_layer_returns_redacted_500_json_envelope() {
        let panicking_app = Router::new()
            .route(
                "/boom",
                get(|| async {
                    panic!("secret=super_secret_token_12345 exploded");
                    #[allow(unreachable_code)]
                    StatusCode::OK
                }),
            )
            .layer(CatchPanicLayer::custom(handle_panic_response));

        let res = panicking_app
            .oneshot(Request::builder().uri("/boom").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let body = res.into_body().collect().await.unwrap().to_bytes();
        let body_str = String::from_utf8_lossy(&body);
        assert!(
            !body_str.contains("super_secret_token_12345"),
            "panic payload must never leak into HTTP response body"
        );
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["error"], "Internal server error");
        assert_eq!(json["code"], "internal_error");
    }
}
