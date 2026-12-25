//! Top-level Axum router assembly, OpenAPI 3.1 aggregation, and global middleware stack.
//!
//! Mounts `/healthz`, `/api/docs`, `/api/v1/*`, Arr v3 compatibility bridges (`/api/v3`, `/radarr`,
//! `/sonarr`, `/arr/library/{library_id}`), and embedded SPA assets under optional `PUBLIC_URL` subpaths.
//! Invariants: enforces request-ID propagation, concurrency load shedding, CSRF guards on `/api/v1/*`,
//! security headers, and mounts SSE outside the 120s HTTP request timeout layer.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{HeaderName, HeaderValue, Request, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Serialize;
use tokio::sync::Semaphore;
use tower::ServiceBuilder;
use tower_http::{
    catch_panic::CatchPanicLayer, compression::CompressionLayer, timeout::TimeoutLayer,
};
use tracing::Instrument;
use utoipa::{
    Modify, OpenApi, ToSchema,
    openapi::security::{ApiKey, ApiKeyValue, HttpAuthScheme, HttpBuilder, SecurityScheme},
};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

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

static REQUEST_ID_HEADER: HeaderName = HeaderName::from_static("x-request-id");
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
        (name = "Watchlist", description = "Per-user media watchlist bookmarks"),
        (name = "Quality", description = "Quality definitions, profiles, custom/release/delay profiles, and sync sources"),
        (name = "Indexers", description = "Torznab/Newznab indexers and search"),
        (name = "Downloads", description = "Download clients, queue, grabs, delayed releases, history, and blocklist"),
        (name = "MediaManagement", description = "Naming, hygiene, organize, manual import, and exclusions"),
        (name = "MediaServers", description = "Plex, Jellyfin, and Emby integration"),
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

fn is_valid_request_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

async fn request_id_middleware(mut req: Request<axum::body::Body>, next: Next) -> Response {
    let request_id = req
        .headers()
        .get(&REQUEST_ID_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| is_valid_request_id(s))
        .map(str::to_string)
        .unwrap_or_else(|| format!("req_{}", Uuid::new_v4().simple()));

    if let Ok(val) = HeaderValue::from_str(&request_id) {
        req.headers_mut().insert(REQUEST_ID_HEADER.clone(), val);
    }
    let mut res = next.run(req).await;
    if let Ok(val) = HeaderValue::from_str(&request_id) {
        res.headers_mut().insert(REQUEST_ID_HEADER.clone(), val);
    }
    res
}

fn error_code_for_status(status: StatusCode) -> &'static str {
    match status {
        StatusCode::BAD_REQUEST => "bad_request",
        StatusCode::UNAUTHORIZED => "unauthorized",
        StatusCode::FORBIDDEN => "forbidden",
        StatusCode::NOT_FOUND => "not_found",
        StatusCode::METHOD_NOT_ALLOWED => "method_not_allowed",
        StatusCode::REQUEST_TIMEOUT => "request_timeout",
        StatusCode::CONFLICT => "conflict",
        StatusCode::PAYLOAD_TOO_LARGE => "payload_too_large",
        StatusCode::UNSUPPORTED_MEDIA_TYPE => "unsupported_media_type",
        StatusCode::UNPROCESSABLE_ENTITY => "unprocessable_entity",
        StatusCode::TOO_MANY_REQUESTS => "rate_limited",
        StatusCode::SERVICE_UNAVAILABLE => "service_unavailable",
        _ if status.is_client_error() => "bad_request",
        _ => "internal_error",
    }
}

fn sanitize_plain_rejection_message(status: StatusCode, raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return status
            .canonical_reason()
            .unwrap_or("Request failed")
            .to_string();
    }
    // Avoid exposing Rust primitive type names (e.g. `i32`, `i64`, `u64`) from Axum Path rejections.
    if trimmed.starts_with("Invalid URL:") {
        return "Invalid URL path parameter".to_string();
    }
    marquee_core::redact_secrets_in_text(&marquee_core::redact_urls_in_text(trimmed))
}

async fn error_request_id_middleware(
    req: Request<axum::body::Body>,
    next: Next,
) -> Response {
    let is_head = req.method() == axum::http::Method::HEAD;
    let request_id = req
        .headers()
        .get(&REQUEST_ID_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let res = next.run(req).await;
    let status = res.status();
    if !(status.is_client_error() || status.is_server_error()) {
        return res;
    }
    let content_type = res
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let is_json = content_type
        .as_deref()
        .is_some_and(|ct| ct.starts_with("application/json"));
    let is_plain_or_empty = content_type
        .as_deref()
        .is_none_or(|ct| ct.starts_with("text/plain"));

    if !is_json && !is_plain_or_empty {
        return res;
    }
    if res
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<usize>().ok())
        .is_some_and(|len| len > 64 * 1024)
    {
        return res;
    }

    if is_plain_or_empty {
        let (mut parts, body) = res.into_parts();
        let bytes = axum::body::to_bytes(body, 64 * 1024)
            .await
            .unwrap_or_default();
        let raw = String::from_utf8_lossy(&bytes);
        let message = sanitize_plain_rejection_message(status, &raw);
        parts.headers.remove(header::CONTENT_LENGTH);
        parts.headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        if is_head {
            return Response::from_parts(parts, axum::body::Body::empty());
        }
        let encoded = serde_json::to_vec(&ErrorEnvelope {
            error: message,
            code: error_code_for_status(status),
            request_id,
            details: None,
        })
        .unwrap_or_else(|_| b"{\"error\":\"Request failed\",\"code\":\"bad_request\"}".to_vec());
        return Response::from_parts(parts, axum::body::Body::from(encoded));
    }

    let Some(req_id) = request_id else {
        return res;
    };
    let (mut parts, body) = res.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, 64 * 1024).await else {
        parts.headers.remove(header::CONTENT_LENGTH);
        parts.headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        let fallback = serde_json::to_vec(&ErrorEnvelope {
            error: "Error response too large".to_string(),
            code: "internal_error",
            request_id: Some(req_id),
            details: None,
        })
        .unwrap_or_else(|_| {
            b"{\"error\":\"Error response too large\",\"code\":\"internal_error\"}".to_vec()
        });
        return Response::from_parts(parts, axum::body::Body::from(fallback));
    };
    if let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(&bytes)
        && let Some(obj) = val.as_object_mut()
        && obj.contains_key("error")
        && obj.contains_key("code")
        && !obj.contains_key("request_id")
    {
        obj.insert("request_id".to_string(), serde_json::Value::String(req_id));
        if let Ok(encoded) = serde_json::to_vec(&val) {
            parts.headers.remove(header::CONTENT_LENGTH);
            return Response::from_parts(parts, axum::body::Body::from(encoded));
        }
    }
    Response::from_parts(parts, axum::body::Body::from(bytes))
}

fn v1_openapi_router(
    auth_rate_limiter: Arc<AuthRateLimiter>,
    audit_state: Option<Arc<ServerState>>,
) -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(api_health))
        .merge(routes::dashboard::router())
        .merge(routes::auth::router(auth_rate_limiter, audit_state))
        .merge(routes::iam::router())
        .merge(routes::security::router())
        .merge(routes::tags::router())
        .merge(routes::requests::router())
        .merge(routes::routing::router())
        .merge(routes::libraries::router())
        .merge(routes::media::router())
        .merge(routes::quality::router())
        .merge(routes::acquisition::router())
        .merge(routes::media_management::router())
        .merge(routes::import_lists::router())
        .merge(routes::account_lists::router())
        .merge(routes::integrations::router())
        .merge(routes::settings::router())
        .merge(routes::jobs::router())
        .merge(routes::system::router())
}

fn v1_sse_openapi_router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new().routes(routes!(routes::events::sse_events))
}

/// Builds the complete internal OpenAPI 3.1 document for `/api/v1/*` (paths prefixed with `/api/v1`).
///
/// Used by the `marquee openapi` CLI export that feeds `ui/src/api/schema.d.ts` generation.
/// (`GET /api/v1/openapi.json` serves the curated subset built by [`crate::openapi_public::public_openapi_document`].)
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

async fn concurrency_load_shed_middleware(
    State(semaphore): State<Arc<Semaphore>>,
    req: Request<axum::body::Body>,
    next: Next,
) -> Response {
    let Ok(permit) = semaphore.try_acquire_owned() else {
        let request_id = req
            .headers()
            .get(&REQUEST_ID_HEADER)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        tracing::warn!(
            path = %req.uri().path(),
            "shedding HTTP request because concurrency limit is saturated"
        );
        let mut res = (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(ErrorEnvelope {
                error: "Server is temporarily overloaded; please retry shortly".to_string(),
                code: "service_unavailable",
                request_id,
                details: None,
            }),
        )
            .into_response();
        res.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
        return res;
    };
    let _permit = permit;
    next.run(req).await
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
    let proxy_handle = ProxyConfigHandle::new(proxy);
    let auth_rate_limiter = Arc::new(AuthRateLimiter::new(20, 10));
    let api_key_failure_limiter = Arc::new(AuthRateLimiter::new(20, 10));
    let arr_failure_limiter: Arc<dyn marquee_arr_v3::FailedCredentialLimiter> =
        api_key_failure_limiter.clone();
    let state = Arc::new(ServerState {
        runtime: runtime.clone(),
        proxy: proxy_handle.clone(),
        sse_semaphore: Arc::new(Semaphore::new(MAX_SSE_CONNECTIONS)),
        sse_user_counts: Arc::new(Mutex::new(HashMap::new())),
        auth_rate_limiter: auth_rate_limiter.clone(),
        api_key_failure_limiter,
        security_audit_limiter: Arc::new(SecurityAuditLimiter::new(5, 3)),
        security_audit_semaphore: Arc::new(Semaphore::new(MAX_PENDING_SECURITY_AUDITS)),
        general_settings_lock: Arc::new(tokio::sync::Mutex::new(())),
    });

    // Serve the curated public OpenAPI 3.1 document at `/api/v1/openapi.json` (while `openapi_document()`
    // remains the full internal spec for `marquee openapi` UI codegen and RBAC route-matrix tests).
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
                async move {
                    (
                        [(header::CONTENT_TYPE, "application/json")],
                        bytes,
                    )
                }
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

    let arr_timeout = TimeoutLayer::with_status_code(
        StatusCode::REQUEST_TIMEOUT,
        Duration::from_secs(30),
    );

    let core_app = Router::new()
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

    // Apply bounded concurrency limiting + immediate 503 load shedding to application/API routes,
    // while keeping `/healthz` (and `{base_path}/healthz`) completely outside the limiter so
    // container health probes always succeed even under API saturation.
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

/// Convert any unexpected handler panic into a redacted `500 Internal Server Error` JSON envelope
/// without leaking stack traces, secrets, or internal state to HTTP callers.
fn handle_panic_response(err: Box<dyn std::any::Any + Send + 'static>) -> Response {
    let raw = if let Some(s) = err.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = err.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_string()
    };
    let redacted = marquee_core::redact_secrets_in_text(&marquee_core::redact_urls_in_text(&raw));
    tracing::error!(panic = %redacted, "HTTP handler panicked");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(ErrorEnvelope {
            error: "Internal server error".to_string(),
            code: "internal_error",
            request_id: None,
            details: None,
        }),
    )
        .into_response()
}

fn is_low_signal_http_path(path: &str) -> bool {
    if path == "/healthz"
        || path.ends_with("/healthz")
        || path == "/api/v1/health"
        || path.ends_with("/api/v1/health")
    {
        return true;
    }
    // Demote SPA/static asset 2xx/3xx responses to debug; keep API traffic at info.
    let is_api = path.starts_with("/api/")
        || path == "/api"
        || path.contains("/api/v1/")
        || path.contains("/api/v3/")
        || path.starts_with("/radarr/api")
        || path.starts_with("/sonarr/api")
        || path.starts_with("/arr/");
    !is_api
}

async fn http_access_log_middleware(req: Request<axum::body::Body>, next: Next) -> Response {
    let req_id = req
        .headers()
        .get(&REQUEST_ID_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("-")
        .to_string();
    let path = req.uri().path().to_string();
    // Log only the path (strip query parameters such as ?apikey=...).
    let span = tracing::info_span!(
        "http_request",
        method = %req.method(),
        path = %path,
        request_id = %req_id,
        client_ip = tracing::field::Empty,
        user_id = tracing::field::Empty,
    );

    let started = Instant::now();
    let res = next.run(req).instrument(span.clone()).await;
    let latency_ms = started.elapsed().as_millis() as u64;
    let status = res.status();

    span.in_scope(|| {
        if status.is_server_error() {
            tracing::error!(status = status.as_u16(), latency_ms, "http response");
        } else if status.is_client_error() {
            tracing::warn!(status = status.as_u16(), latency_ms, "http response");
        } else if is_low_signal_http_path(&path) {
            tracing::debug!(status = status.as_u16(), latency_ms, "http response");
        } else {
            tracing::info!(status = status.as_u16(), latency_ms, "http response");
        }
    });

    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use http_body_util::BodyExt;
    use marquee_core::SecretKey;
    use tower::ServiceExt;

    #[tokio::test]
    async fn healthz_bypasses_concurrency_limit_while_api_load_sheds_with_503() {
        let db = marquee_core::connect_migrate_and_bootstrap("sqlite::memory:").await.unwrap();
        let secret = Arc::new(SecretKey::ephemeral_for_tests());
        let runtime = Arc::new(AppRuntime::new(db, secret));

        let sem = Arc::new(Semaphore::new(1));
        let mut proxy = ProxyConfig::default();
        proxy.base_path = "/marquee".to_string();
        proxy.mounted_base_path = "/marquee".to_string();

        let app = build_router_with_concurrency_semaphore(runtime, proxy, sem.clone());

        // Saturate the concurrency semaphore.
        let held_permit = sem.clone().acquire_owned().await.unwrap();

        // 1. Saturated API route must immediately shed load with 503 + Retry-After: 5 + JSON ErrorEnvelope.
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

        // 2. Root `/healthz` AND subpath `/marquee/healthz` must STILL respond 200 OK while saturated.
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

        // 3. Releasing the permit restores normal API handling.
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
            .layer(middleware::from_fn(request_id_middleware));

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
