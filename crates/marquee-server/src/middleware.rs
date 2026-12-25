//! HTTP authentication, RBAC extractors, CSRF guard, rate limiting, and security audit middleware.
//!
//! Owns `ServerState`, `AuthUser` / `SessionUser` / `AdminSessionUser` extractors, continuous
//! Forward-Auth session validation (FED-04), CSRF enforcement, failed-credential rate limiting,
//! and security rejection audit logging.
//! Does *not* own business rules or session storage (`marquee-core::auth`).
//! Invariants: cookie-only / session-only endpoints always enforce CSRF headers even if a caller
//! injects `X-Api-Key`; `forward_auth` sessions fail closed if the live proxy header disappears or
//! changes; disabled-user API keys count toward the failed-credential rate limiter.

use std::collections::HashMap;
use std::net::IpAddr;
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::{
    extract::{FromRequestParts, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header, request::Parts},
    middleware::Next,
    response::{IntoResponse, Response},
};
use axum_extra::extract::cookie::CookieJar;
use governor::{Quota, RateLimiter, clock::DefaultClock, state::InMemoryState, state::NotKeyed};
use moka::future::Cache;
use serde_json::json;
use tokio::sync::Semaphore;
use url::Url;

use marquee_core::{AppRuntime, AuditContext, AuthMethod, AuthPrincipal};
use marquee_domain::UserId;

use crate::error::ApiError;
use crate::proxy::{ProxyConfigHandle, RequestContext};

pub const SESSION_COOKIE_NAME: &str = "marquee_v2_session";
pub const CSRF_HEADER_NAME: &str = "x-requested-with";
pub const CSRF_HEADER_VALUE: &str = "Marquee";
pub const API_KEY_HEADER_NAME: &str = "x-api-key";
pub const MAX_SSE_CONNECTIONS: usize = 256;
pub const MAX_SSE_CONNECTIONS_PER_USER: usize = 16;
pub const MAX_PENDING_SECURITY_AUDITS: usize = 16;

type DirectLimiter = RateLimiter<NotKeyed, InMemoryState, DefaultClock>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum IpBucketKey {
    Ip(IpAddr),
    Unknown,
}

pub struct AuthRateLimiter {
    buckets: Cache<IpBucketKey, Arc<DirectLimiter>>,
    quota: Quota,
}

impl AuthRateLimiter {
    pub fn new(per_minute: u32, burst: u32) -> Self {
        let quota = Quota::per_minute(NonZeroU32::new(per_minute.max(1)).unwrap())
            .allow_burst(NonZeroU32::new(burst.max(1)).unwrap());
        let buckets = Cache::builder()
            .max_capacity(10_000)
            .time_to_idle(Duration::from_secs(15 * 60))
            .build();
        Self { buckets, quota }
    }

    pub async fn check(&self, client_ip: Option<IpAddr>) -> bool {
        let key = client_ip
            .map(|ip| IpBucketKey::Ip(ip.to_canonical()))
            .unwrap_or(IpBucketKey::Unknown);
        let quota = self.quota;
        let limiter = self
            .buckets
            .get_with(key, async move { Arc::new(RateLimiter::direct(quota)) })
            .await;
        limiter.check().is_ok()
    }
}

impl marquee_arr_v3::FailedCredentialLimiter for AuthRateLimiter {
    fn record_failure(
        &self,
        client_ip: Option<IpAddr>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + '_>> {
        Box::pin(async move { self.check(client_ip).await })
    }
}

/// Bounded per-(event_type, actor/IP) rate limiter for middleware/rejection audit events
/// so error floods cannot overwhelm the audit log table or SQLite's single-writer pool.
pub struct SecurityAuditLimiter {
    buckets: Cache<(String, String), Arc<DirectLimiter>>,
    quota: Quota,
}

impl SecurityAuditLimiter {
    pub fn new(per_minute: u32, burst: u32) -> Self {
        let quota = Quota::per_minute(NonZeroU32::new(per_minute.max(1)).unwrap())
            .allow_burst(NonZeroU32::new(burst.max(1)).unwrap());
        let buckets = Cache::builder()
            .max_capacity(4_096)
            .time_to_idle(Duration::from_secs(15 * 60))
            .build();
        Self { buckets, quota }
    }

    pub async fn allow(&self, event_type: &str, key: &str) -> bool {
        let quota = self.quota;
        let limiter = self
            .buckets
            .get_with((event_type.to_string(), key.to_string()), async move {
                Arc::new(RateLimiter::direct(quota))
            })
            .await;
        limiter.check().is_ok()
    }
}

#[derive(Debug, Clone)]
pub struct AuditActor {
    pub user_id: UserId,
    pub username: String,
    pub auth_method: AuthMethod,
}

#[derive(Clone, Default)]
pub struct AuditActorSlot(Arc<Mutex<Option<AuditActor>>>);

impl AuditActorSlot {
    pub fn set(&self, actor: AuditActor) {
        let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(actor);
    }

    pub fn get(&self) -> Option<AuditActor> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

#[derive(Clone)]
pub struct ServerState {
    pub runtime: Arc<AppRuntime>,
    pub proxy: ProxyConfigHandle,
    pub sse_semaphore: Arc<Semaphore>,
    pub sse_user_counts: Arc<Mutex<HashMap<UserId, usize>>>,
    pub auth_rate_limiter: Arc<AuthRateLimiter>,
    pub api_key_failure_limiter: Arc<AuthRateLimiter>,
    pub security_audit_limiter: Arc<SecurityAuditLimiter>,
    pub security_audit_semaphore: Arc<Semaphore>,
    pub general_settings_lock: Arc<tokio::sync::Mutex<()>>,
}

impl ServerState {
    /// Best-effort audit recording for mutating route handlers (never fails the HTTP response).
    pub async fn record_audit(
        &self,
        user_id: Option<UserId>,
        event_type: &str,
        provider: Option<&str>,
        ctx: &RequestContext,
        details: serde_json::Value,
    ) {
        if let Err(err) = self
            .runtime
            .auth
            .record_audit(
                user_id,
                event_type,
                provider,
                ctx.audit_context(),
                Some(details),
            )
            .await
        {
            tracing::warn!(event_type, error = %err, "failed to persist audit log entry");
        }
    }

    /// Rate-limited, non-blocking best-effort audit recording for security rejections
    /// (403/429/CSRF). Offloads the DB write onto a bounded background task (`runtime.tasks`)
    /// so HTTP `GET` and rejection paths never block on SQLite's writer pool, dropping excess
    /// events when saturated.
    pub async fn record_security_audit(
        &self,
        user_id: Option<UserId>,
        event_type: &str,
        ip_address: Option<String>,
        user_agent: Option<String>,
        details: serde_json::Value,
    ) {
        let rate_key = user_id
            .map(|u| u.to_string())
            .or_else(|| ip_address.clone())
            .unwrap_or_else(|| "unknown".to_string());
        if !self.security_audit_limiter.allow(event_type, &rate_key).await {
            return;
        }
        let Ok(permit) = self.security_audit_semaphore.clone().try_acquire_owned() else {
            tracing::warn!(
                event_type,
                "dropping security audit write because background audit queue is saturated"
            );
            return;
        };
        let auth = self.runtime.auth.clone();
        let event_type_owned = event_type.to_string();
        self.runtime.tasks.spawn(async move {
            let _permit = permit;
            if let Err(err) = auth
                .record_audit(
                    user_id,
                    &event_type_owned,
                    None,
                    AuditContext::new(ip_address, user_agent),
                    Some(details),
                )
                .await
            {
                tracing::warn!(
                    event_type = %event_type_owned,
                    error = %err,
                    "failed to persist security audit log entry"
                );
            }
        });
    }
}

pub async fn auth_rate_limit_middleware(
    State((limiter, state)): State<(Arc<AuthRateLimiter>, Option<Arc<ServerState>>)>,
    req: Request,
    next: Next,
) -> Response {
    let req_ctx = req.extensions().get::<RequestContext>().cloned();
    let client_ip = req_ctx.as_ref().and_then(|ctx| ctx.client_ip);

    if !limiter.check(client_ip).await {
        tracing::warn!(
            client_ip = ?client_ip,
            path = %req.uri().path(),
            "authentication rate limit exceeded"
        );
        if let Some(state) = state {
            let method = req.method().as_str().to_string();
            let path = req.uri().path().to_string();
            let ip_str = req_ctx.as_ref().and_then(RequestContext::client_ip_string);
            let ua = req_ctx.and_then(|c| c.user_agent);
            state
                .record_security_audit(
                    None,
                    "security.rate_limited",
                    ip_str,
                    ua,
                    json!({
                        "method": method,
                        "path": path,
                    }),
                )
                .await;
        }
        let mut res = ApiError::TooManyRequests(
            "Too many authentication attempts; please try again later".to_string(),
        )
        .into_response();
        res.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("60"));
        return res;
    }

    next.run(req).await
}

pub async fn security_audit_middleware(
    State(state): State<Arc<ServerState>>,
    mut req: Request,
    next: Next,
) -> Response {
    let method = req.method().as_str().to_string();
    let path = req
        .extensions()
        .get::<axum::extract::OriginalUri>()
        .map(|u| u.0.path().to_string())
        .unwrap_or_else(|| req.uri().path().to_string());
    let req_ctx = req.extensions().get::<RequestContext>().cloned();
    let slot = AuditActorSlot::default();
    req.extensions_mut().insert(slot.clone());

    let res = next.run(req).await;

    if res.status() == StatusCode::FORBIDDEN {
        let actor = slot.get().or_else(|| {
            res.extensions()
                .get::<AuthPrincipal>()
                .map(|p| AuditActor {
                    user_id: p.user_id,
                    username: p.username.clone(),
                    auth_method: p.auth_method,
                })
        });
        let ip_str = req_ctx.as_ref().and_then(RequestContext::client_ip_string);
        let ua = req_ctx.and_then(|c| c.user_agent);
        if let Some(actor) = actor {
            let auth_method = match actor.auth_method {
                AuthMethod::Session => "session",
                AuthMethod::ApiKey { scoped: true } => "api_key_scoped",
                AuthMethod::ApiKey { scoped: false } => "api_key",
            };
            state
                .record_security_audit(
                    Some(actor.user_id),
                    "security.permission_denied",
                    ip_str,
                    ua,
                    json!({
                        "method": method,
                        "path": path,
                        "username": actor.username,
                        "auth_method": auth_method,
                    }),
                )
                .await;
        } else {
            state
                .record_security_audit(
                    None,
                    "security.permission_denied",
                    ip_str,
                    ua,
                    json!({
                        "method": method,
                        "path": path,
                        "reason": "unauthenticated_forbidden",
                    }),
                )
                .await;
        }
    }

    res
}

pub async fn security_headers_middleware(
    State(proxy_handle): State<ProxyConfigHandle>,
    req: Request,
    next: Next,
) -> Response {
    let proxy = proxy_handle.snapshot();
    let is_https = req
        .extensions()
        .get::<RequestContext>()
        .is_some_and(|ctx| ctx.is_https);
    let req_path = req.uri().path();
    let is_api = req_path.contains("/api/v1/") || req_path.contains("/api/v3/");

    let mut res = next.run(req).await;
    let headers = res.headers_mut();

    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    headers.insert(
        HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static("camera=(), microphone=(), geolocation=(), payment=(), usb=()"),
    );
    headers.insert(
        HeaderName::from_static("cross-origin-opener-policy"),
        HeaderValue::from_static("same-origin"),
    );
    headers.insert(
        HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("same-origin"),
    );
    headers.insert(
        HeaderName::from_static("cross-origin-embedder-policy"),
        HeaderValue::from_static("credentialless"),
    );
    headers.insert(header::CONTENT_SECURITY_POLICY, proxy.csp_header.clone());

    if let Some(ref xfo) = proxy.frame_options_header {
        headers.insert(header::X_FRAME_OPTIONS, xfo.clone());
    }

    if is_api && !headers.contains_key(header::CACHE_CONTROL) {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }

    if is_https {
        headers.insert(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static("max-age=31536000; includeSubDomains"),
        );
    }

    res
}

async fn reject_csrf(
    state: &ServerState,
    method: &str,
    path: &str,
    req_ctx: Option<RequestContext>,
    reason: &'static str,
    message: String,
) -> Response {
    let ip_str = req_ctx.as_ref().and_then(RequestContext::client_ip_string);
    let ua = req_ctx.and_then(|c| c.user_agent);
    state
        .record_security_audit(
            None,
            "security.csrf_rejected",
            ip_str,
            ua,
            json!({
                "method": method,
                "path": path,
                "reason": reason,
            }),
        )
        .await;
    tracing::warn!(path, reason, detail = %message, "CSRF guard rejected request");
    ApiError::Forbidden(message).into_response()
}

fn extract_api_key_header(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(API_KEY_HEADER_NAME)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn extract_bearer_token(headers: &HeaderMap) -> Option<&str> {
    let trimmed = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)?;
    if trimmed
        .as_bytes()
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"bearer "))
    {
        let tok = trimmed[7..].trim();
        (!tok.is_empty()).then_some(tok)
    } else {
        None
    }
}

fn has_bearer_authorization_header(headers: &HeaderMap) -> bool {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .is_some_and(|trimmed| {
            trimmed.eq_ignore_ascii_case("bearer")
                || trimmed
                    .as_bytes()
                    .get(..7)
                    .is_some_and(|p| p.eq_ignore_ascii_case(b"bearer "))
        })
}

fn normalize_origin_header(raw: &str) -> Result<String, (&'static str, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(("empty_origin_header", "Empty Origin header".to_string()));
    }
    if trimmed.eq_ignore_ascii_case("null") {
        return Err((
            "opaque_origin_header",
            "Opaque Origin 'null' rejected".to_string(),
        ));
    }
    let parsed = Url::parse(trimmed)
        .map_err(|_| ("malformed_origin_header", "Malformed Origin header".to_string()))?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || (parsed.path() != "/" && !parsed.path().is_empty())
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err((
            "malformed_origin_header",
            "Malformed Origin header".to_string(),
        ));
    }
    let origin = parsed.origin().ascii_serialization();
    if origin == "null" {
        return Err((
            "opaque_origin_header",
            "Opaque Origin rejected".to_string(),
        ));
    }
    Ok(origin)
}

/// Extracted Forward-Auth proxy headers (RFC 9110 multi-header safe).
pub(crate) struct ForwardAuthHeaderValues {
    pub user: String,
    pub email: Option<String>,
    pub groups: Vec<String>,
}

/// Strictly extracts `user_header`, `email_header`, and RFC 9110 merged `groups_header` values
/// from a trusted reverse-proxy request. Rejects duplicate or empty `user_header` lines.
pub(crate) fn extract_forward_auth_headers(
    headers: &HeaderMap,
    fa: &marquee_core::ForwardAuthConfig,
) -> Result<ForwardAuthHeaderValues, &'static str> {
    let (user_header, email_header, groups_header, group_delimiter) = fa.effective_headers();
    let raw_user_headers: Vec<_> = headers.get_all(user_header).iter().collect();
    if raw_user_headers.is_empty() {
        return Err("Missing Forward-Auth user header");
    }
    if raw_user_headers.len() > 1 {
        return Err("Ambiguous multiple Forward-Auth user headers rejected");
    }
    let user = raw_user_headers[0]
        .to_str()
        .map(str::trim)
        .ok()
        .filter(|s| !s.is_empty())
        .ok_or("Missing Forward-Auth user header")?
        .to_string();

    let email = if email_header.is_empty() {
        None
    } else {
        headers
            .get_all(email_header)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .map(str::trim)
            .find(|s| !s.is_empty())
            .map(str::to_string)
    };

    let groups: Vec<String> = if groups_header.is_empty() {
        Vec::new()
    } else {
        headers
            .get_all(groups_header)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|raw| raw.split(group_delimiter))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    };

    Ok(ForwardAuthHeaderValues {
        user,
        email,
        groups,
    })
}

/// Returns `true` for interactive/session-only mutation paths where an attacker must NOT be
/// able to bypass CSRF validation by injecting an arbitrary `X-Api-Key` or `Bearer` header.
///
/// Accepts the inner `/api/v1`-nested URI path (already stripped of `mounted_base_path` and
/// `/api/v1`) or an unstripped `/api/v1/...` path.
fn is_session_only_mutation_path(raw_path: &str) -> bool {
    let path = raw_path.strip_prefix("/api/v1").unwrap_or(raw_path);
    matches!(
        path,
        "/auth/logout"
            | "/auth/login"
            | "/auth/setup"
            | "/auth/change-password"
            | "/auth/me/preferences"
            | "/auth/jellyfin/login"
            | "/auth/plex/start"
            | "/auth/plex/poll"
            | "/auth/oidc/start"
            | "/auth/oidc/callback"
            | "/auth/forward"
            | "/account/plex"
            | "/account/plex/start"
            | "/account/plex/poll"
            | "/account/mdblist"
            | "/account/mdblist/sync"
            | "/account/trakt"
            | "/account/trakt/start"
            | "/account/trakt/poll"
            | "/account/trakt/sync"
            | "/import-lists/multi-user-sharing"
            | "/calendar/feed-token/rotate"
            | "/media-servers/plex/pin"
            | "/settings/auth"
            | "/settings/email"
            | "/system/backups/restore-upload"
            | "/system/backups/staged-db-restore"
    ) || path.starts_with("/auth/invites/")
        || path.starts_with("/iam/")
        || path == "/invites"
        || path.starts_with("/invites/")
        || path == "/account/lists"
        || path.starts_with("/account/lists/")
        || path.starts_with("/security/")
        || path.starts_with("/media-servers/plex/pin/")
        || path.starts_with("/settings/auth/")
        || path.starts_with("/settings/email/")
        || (path.starts_with("/import-lists/providers/")
            && (path.ends_with("/oauth/start") || path.ends_with("/oauth/poll")))
        || (path.starts_with("/system/backups/")
            && (path.ends_with("/restore") || path.ends_with("/stage-db-restore")))
}

pub async fn csrf_guard_middleware(
    State(state): State<Arc<ServerState>>,
    req: Request,
    next: Next,
) -> Response {
    let proxy = state.proxy.snapshot();
    let is_mutating = matches!(
        *req.method(),
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    );
    if !is_mutating {
        return next.run(req).await;
    }

    let method = req.method().as_str().to_string();
    // Use the inner nested path for subpath-safe route matching (already stripped of
    // `mounted_base_path` and `/api/v1`), while keeping `OriginalUri` for audit logs.
    let inner_path = req.uri().path().to_string();
    let path = req
        .extensions()
        .get::<axum::extract::OriginalUri>()
        .map(|u| u.0.path().to_string())
        .unwrap_or_else(|| inner_path.clone());
    let req_ctx = req.extensions().get::<RequestContext>().cloned();
    let is_cookie_only_auth_endpoint = is_session_only_mutation_path(&inner_path);

    if !is_cookie_only_auth_endpoint
        && (extract_api_key_header(req.headers()).is_some()
            || extract_bearer_token(req.headers()).is_some())
    {
        return next.run(req).await;
    }

    let xrw = req
        .headers()
        .get(CSRF_HEADER_NAME)
        .and_then(|v| v.to_str().ok())
        .map(str::trim);

    if xrw != Some(CSRF_HEADER_VALUE) {
        return reject_csrf(
            &state,
            &method,
            &path,
            req_ctx,
            "missing_or_invalid_x_requested_with",
            "Missing or invalid X-Requested-With header".to_string(),
        )
        .await;
    }

    let origin_headers: Vec<&HeaderValue> = req.headers().get_all(header::ORIGIN).iter().collect();
    if origin_headers.len() > 1 {
        return reject_csrf(
            &state,
            &method,
            &path,
            req_ctx,
            "multiple_origin_headers",
            "Multiple Origin headers rejected".to_string(),
        )
        .await;
    }

    let origin_header = if let Some(origin_val) = origin_headers.first() {
        let Ok(raw) = origin_val.to_str() else {
            return reject_csrf(
                &state,
                &method,
                &path,
                req_ctx,
                "invalid_origin_header",
                "Invalid Origin header".to_string(),
            )
            .await;
        };
        match normalize_origin_header(raw) {
            Ok(origin) => Some(origin),
            Err((reason, msg)) => {
                return reject_csrf(&state, &method, &path, req_ctx, reason, msg).await;
            }
        }
    } else {
        let referer_headers: Vec<&HeaderValue> =
            req.headers().get_all(header::REFERER).iter().collect();
        if referer_headers.len() > 1 {
            return reject_csrf(
                &state,
                &method,
                &path,
                req_ctx,
                "multiple_referer_headers",
                "Multiple Referer headers rejected".to_string(),
            )
            .await;
        }
        if let Some(referer_val) = referer_headers.first() {
            let Ok(raw) = referer_val.to_str() else {
                return reject_csrf(
                    &state,
                    &method,
                    &path,
                    req_ctx,
                    "invalid_referer_header",
                    "Invalid Referer header".to_string(),
                )
                .await;
            };
            let Ok(parsed) = Url::parse(raw.trim()) else {
                return reject_csrf(
                    &state,
                    &method,
                    &path,
                    req_ctx,
                    "malformed_referer_header",
                    "Malformed Referer header".to_string(),
                )
                .await;
            };
            if !matches!(parsed.scheme(), "http" | "https")
                || !parsed.username().is_empty()
                || parsed.password().is_some()
            {
                return reject_csrf(
                    &state,
                    &method,
                    &path,
                    req_ctx,
                    "malformed_referer_header",
                    "Malformed Referer header".to_string(),
                )
                .await;
            }
            let origin = parsed.origin().ascii_serialization();
            if origin == "null" {
                return reject_csrf(
                    &state,
                    &method,
                    &path,
                    req_ctx,
                    "opaque_referer_origin",
                    "Opaque Referer origin rejected".to_string(),
                )
                .await;
            }
            Some(origin)
        } else {
            None
        }
    };

    if let Some(origin) = origin_header {
        let effective_origin = req_ctx
            .as_ref()
            .and_then(RequestContext::effective_origin);

        let matches_public = proxy
            .public_origin
            .as_deref()
            .is_some_and(|p| p.eq_ignore_ascii_case(&origin));
        let matches_effective = effective_origin
            .as_deref()
            .is_some_and(|e| e.eq_ignore_ascii_case(&origin));
        // Allow zero-config TLS-terminating reverse proxies (where PUBLIC_URL and TRUSTED_PROXIES
        // are not yet configured, so effective_origin is `http://<host>` while the browser sends
        // `Origin: https://<host>`). Once PUBLIC_URL is configured, strict origin matching applies.
        // Never allow an HTTPS -> HTTP downgrade or a different host.
        let matches_https_upgrade = proxy.public_origin.is_none()
            && effective_origin
                .as_deref()
                .and_then(|e| e.strip_prefix("http://"))
                .is_some_and(|host| format!("https://{host}").eq_ignore_ascii_case(&origin));

        if !matches_public && !matches_effective && !matches_https_upgrade {
            return reject_csrf(
                &state,
                &method,
                &path,
                req_ctx,
                "cross_origin_mismatch",
                format!("Cross-origin request rejected (origin: {origin})"),
            )
            .await;
        }
    }

    next.run(req).await
}

/// Authenticated principal extractor checking `X-Api-Key`, `Authorization: Bearer`,
/// and finally the `marquee_v2_session` cookie.
pub struct AuthUser(pub AuthPrincipal);

/// Authenticated principal extractor requiring an interactive `AuthMethod::Session` cookie
/// (rejecting API keys with `403 Forbidden`).
pub struct SessionUser(pub AuthPrincipal);

/// Authenticated principal extractor requiring an interactive `AuthMethod::Session` cookie
/// held by an active effective system `Admin` (rejecting API keys and non-Admins with `403`).
pub struct AdminSessionUser(pub AuthPrincipal);

fn finalize_auth(parts: &Parts, principal: AuthPrincipal) -> AuthUser {
    tracing::Span::current().record("user_id", tracing::field::display(&principal.user_id));
    if let Some(slot) = parts.extensions.get::<AuditActorSlot>() {
        slot.set(AuditActor {
            user_id: principal.user_id,
            username: principal.username.clone(),
            auth_method: principal.auth_method,
        });
    }
    AuthUser(principal)
}

pub async fn check_failed_credential_rate_limit(
    state: &ServerState,
    req_ctx: Option<&RequestContext>,
    auth_source: &'static str,
    path: &str,
    default_err: ApiError,
) -> ApiError {
    let client_ip = req_ctx.and_then(|c| c.client_ip);
    if !state.api_key_failure_limiter.check(client_ip).await {
        tracing::warn!(
            auth_source,
            client_ip = ?client_ip,
            path,
            "failed API credential rate limit exceeded"
        );
        let ip_str = req_ctx.and_then(RequestContext::client_ip_string);
        let ua = req_ctx.and_then(|c| c.user_agent.clone());
        state
            .record_security_audit(
                None,
                "security.api_key_rate_limited",
                ip_str,
                ua,
                json!({
                    "auth_source": auth_source,
                    "path": path,
                }),
            )
            .await;
        return ApiError::TooManyRequests(
            "Too many failed authentication attempts; please try again later".to_string(),
        );
    }
    default_err
}

impl FromRequestParts<Arc<ServerState>> for AuthUser {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<ServerState>,
    ) -> Result<Self, Self::Rejection> {
        let req_ctx = parts.extensions.get::<RequestContext>().cloned();
        let req_path = parts.uri.path().to_string();

        if parts.headers.contains_key(API_KEY_HEADER_NAME) {
            let Some(raw) = extract_api_key_header(&parts.headers) else {
                tracing::warn!(
                    auth_source = "x-api-key",
                    "rejected empty or invalid API key header"
                );
                return Err(check_failed_credential_rate_limit(
                    state,
                    req_ctx.as_ref(),
                    "x-api-key",
                    &req_path,
                    ApiError::Unauthorized("Invalid API key".to_string()),
                )
                .await);
            };
            match state.runtime.auth.authenticate_api_key(raw).await {
                Ok(principal) => return Ok(finalize_auth(parts, principal)),
                Err(marquee_core::CoreError::Unauthorized(msg)) => {
                    tracing::warn!(auth_source = "x-api-key", "API key authentication failed");
                    return Err(check_failed_credential_rate_limit(
                        state,
                        req_ctx.as_ref(),
                        "x-api-key",
                        &req_path,
                        ApiError::Unauthorized(msg),
                    )
                    .await);
                }
                Err(marquee_core::CoreError::Forbidden(msg)) => {
                    tracing::warn!(auth_source = "x-api-key", "API key authentication forbidden");
                    return Err(check_failed_credential_rate_limit(
                        state,
                        req_ctx.as_ref(),
                        "x-api-key",
                        &req_path,
                        ApiError::Forbidden(msg),
                    )
                    .await);
                }
                Err(err) => {
                    tracing::warn!(auth_source = "x-api-key", "API key authentication failed");
                    return Err(err.into());
                }
            }
        }

        if has_bearer_authorization_header(&parts.headers) {
            let Some(token) = extract_bearer_token(&parts.headers) else {
                tracing::warn!(auth_source = "bearer", "rejected empty Bearer token");
                return Err(check_failed_credential_rate_limit(
                    state,
                    req_ctx.as_ref(),
                    "bearer",
                    &req_path,
                    ApiError::Unauthorized("Invalid Bearer token".to_string()),
                )
                .await);
            };
            match state.runtime.auth.authenticate_api_key(token).await {
                Ok(principal) => return Ok(finalize_auth(parts, principal)),
                Err(marquee_core::CoreError::Unauthorized(msg)) => {
                    tracing::warn!(auth_source = "bearer", "Bearer token authentication failed");
                    return Err(check_failed_credential_rate_limit(
                        state,
                        req_ctx.as_ref(),
                        "bearer",
                        &req_path,
                        ApiError::Unauthorized(msg),
                    )
                    .await);
                }
                Err(marquee_core::CoreError::Forbidden(msg)) => {
                    tracing::warn!(auth_source = "bearer", "Bearer token authentication forbidden");
                    return Err(check_failed_credential_rate_limit(
                        state,
                        req_ctx.as_ref(),
                        "bearer",
                        &req_path,
                        ApiError::Forbidden(msg),
                    )
                    .await);
                }
                Err(err) => {
                    tracing::warn!(auth_source = "bearer", "Bearer token authentication failed");
                    return Err(err.into());
                }
            }
        }

        let jar = CookieJar::from_headers(&parts.headers);
        let Some(cookie) = jar.get(SESSION_COOKIE_NAME) else {
            return Err(ApiError::Unauthorized("Authentication required".to_string()));
        };
        let principal = state
            .runtime
            .auth
            .authenticate_session(cookie.value())
            .await
            .inspect_err(|_| {
                tracing::debug!(
                    auth_source = "cookie",
                    "session cookie authentication failed"
                );
            })?;

        // Continuous Forward-Auth re-validation (FED-04): sessions minted by Forward-Auth
        // fail closed if the request no longer arrives from a trusted proxy, Forward-Auth was
        // disabled, the live proxy user header is missing/duplicated/changed, or live group
        // membership has diverged from the session's synced `forward_auth` roles.
        if principal.session_provider.as_deref() == Some("forward_auth") {
            let is_trusted = req_ctx.as_ref().is_some_and(|c| c.is_trusted_proxy);
            let auth_cfg = state.runtime.settings.get_auth().await?.settings;
            let fa = &auth_cfg.forward_auth;
            let expected_subject = principal.session_subject.as_deref().unwrap_or("");
            let live_matches = if is_trusted && fa.enabled && !expected_subject.is_empty() {
                match extract_forward_auth_headers(&parts.headers, fa) {
                    Ok(extracted) if extracted.user == expected_subject => state
                        .runtime
                        .external_auth
                        .verify_forward_auth_live_groups(principal.user_id, &extracted.groups)
                        .await
                        .unwrap_or(false),
                    _ => false,
                }
            } else {
                false
            };
            if !live_matches {
                let _ = state.runtime.auth.logout(cookie.value()).await;
                tracing::warn!(
                    user_id = %principal.user_id,
                    is_trusted,
                    forward_auth_enabled = fa.enabled,
                    "revoked Forward-Auth session because live proxy identity or group headers were missing, untrusted, or changed"
                );
                return Err(ApiError::Unauthorized(
                    "Forward-Auth session is no longer valid for the current proxy identity"
                        .to_string(),
                ));
            }
        }

        Ok(finalize_auth(parts, principal))
    }
}

impl FromRequestParts<Arc<ServerState>> for SessionUser {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<ServerState>,
    ) -> Result<Self, Self::Rejection> {
        let AuthUser(principal) = AuthUser::from_request_parts(parts, state).await?;
        principal.require_session()?;
        Ok(Self(principal))
    }
}

impl FromRequestParts<Arc<ServerState>> for AdminSessionUser {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<ServerState>,
    ) -> Result<Self, Self::Rejection> {
        let AuthUser(principal) = AuthUser::from_request_parts(parts, state).await?;
        principal.require_admin_session()?;
        Ok(Self(principal))
    }
}

macro_rules! define_perm_extractor {
    (
        $(#[$meta:meta])*
        pub struct $name:ident($base:ident, [$($perm:literal),+ $(,)?]);
    ) => {
        $(#[$meta])*
        pub struct $name(pub AuthPrincipal);

        impl FromRequestParts<Arc<ServerState>> for $name {
            type Rejection = ApiError;

            async fn from_request_parts(
                parts: &mut Parts,
                state: &Arc<ServerState>,
            ) -> Result<Self, Self::Rejection> {
                let $base(principal) = $base::from_request_parts(parts, state).await?;
                $(principal.require_permission($perm)?;)+
                Ok(Self(principal))
            }
        }
    };
}

define_perm_extractor!(
    /// Authenticated principal with `system.settings`, enforced before JSON body extraction.
    pub struct RequireSystemSettings(AuthUser, ["system.settings"]);
);
define_perm_extractor!(
    /// Authenticated principal with `library.manage`, enforced before JSON body extraction.
    pub struct RequireLibraryManage(AuthUser, ["library.manage"]);
);
define_perm_extractor!(
    /// Authenticated principal with `queue.manage`, enforced before JSON body extraction.
    pub struct RequireQueueManage(AuthUser, ["queue.manage"]);
);
define_perm_extractor!(
    /// Authenticated principal with `requests.manage`, enforced before JSON body extraction.
    pub struct RequireRequestsManage(AuthUser, ["requests.manage"]);
);
define_perm_extractor!(
    /// Authenticated principal with `library.view`, enforced before JSON body extraction.
    pub struct RequireLibraryView(AuthUser, ["library.view"]);
);
define_perm_extractor!(
    /// Authenticated principal with `library.manage` + `system.settings`, enforced before JSON body extraction.
    pub struct RequireLibraryManageAndSystemSettings(AuthUser, ["library.manage", "system.settings"]);
);

/// Authenticated principal with `library.manage` OR `system.settings`, enforced before JSON body extraction.
pub struct RequireLibraryManageOrSystemSettings(pub AuthPrincipal);

impl FromRequestParts<Arc<ServerState>> for RequireLibraryManageOrSystemSettings {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<ServerState>,
    ) -> Result<Self, Self::Rejection> {
        let AuthUser(principal) = AuthUser::from_request_parts(parts, state).await?;
        if !principal.has_permission("library.manage")
            && !principal.has_permission("system.settings")
        {
            principal.require_permission("library.manage")?;
        }
        Ok(Self(principal))
    }
}
define_perm_extractor!(
    /// Authenticated principal with `queue.manage` + `library.manage` + `library.delete`, enforced before JSON body extraction.
    pub struct RequireManualImportPerms(AuthUser, ["queue.manage", "library.manage", "library.delete"]);
);
define_perm_extractor!(
    /// Interactive session principal with `system.users`, enforced before JSON body extraction.
    pub struct SessionSystemUsers(SessionUser, ["system.users"]);
);
define_perm_extractor!(
    /// Interactive session principal with `system.settings`, enforced before JSON body extraction.
    pub struct SessionSystemSettings(SessionUser, ["system.settings"]);
);
define_perm_extractor!(
    /// Interactive session principal with `lists.personal`, enforced before JSON body extraction.
    pub struct SessionPersonalLists(SessionUser, ["lists.personal"]);
);
define_perm_extractor!(
    /// Interactive session principal with `system.settings` + `system.users`, enforced before JSON body extraction.
    pub struct SessionSystemSettingsAndUsers(SessionUser, ["system.settings", "system.users"]);
);
define_perm_extractor!(
    /// Interactive effective-Admin session principal with `system.settings` + `system.users`, enforced before JSON body extraction.
    pub struct AdminSessionSystemSettingsAndUsers(AdminSessionUser, ["system.settings", "system.users"]);
);

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn normalize_origin_header_canonicalizes_and_rejects_invalid_values() {
        assert_eq!(
            normalize_origin_header("https://marquee.example.com:443").unwrap(),
            "https://marquee.example.com"
        );
        assert_eq!(
            normalize_origin_header("http://localhost:9898").unwrap(),
            "http://localhost:9898"
        );
        assert!(normalize_origin_header("").is_err());
        assert!(normalize_origin_header("null").is_err());
        assert!(normalize_origin_header("https://marquee.example.com/path").is_err());
        assert!(normalize_origin_header("https://marquee.example.com?a=1").is_err());
        assert!(normalize_origin_header("javascript://evil").is_err());
    }

    #[test]
    fn session_only_mutation_path_covers_all_import_list_oauth_providers() {
        assert!(is_session_only_mutation_path(
            "/import-lists/providers/trakt/oauth/start"
        ));
        assert!(is_session_only_mutation_path(
            "/import-lists/providers/trakt/oauth/poll"
        ));
        assert!(is_session_only_mutation_path(
            "/api/v1/import-lists/providers/tmdb/oauth/start"
        ));
        assert!(is_session_only_mutation_path(
            "/api/v1/import-lists/providers/mdblist/oauth/poll"
        ));
        assert!(!is_session_only_mutation_path(
            "/import-lists/providers/trakt/browse"
        ));
        assert!(is_session_only_mutation_path(
            "/import-lists/multi-user-sharing"
        ));
        assert!(is_session_only_mutation_path("/account/lists"));
        assert!(is_session_only_mutation_path(
            "/api/v1/account/lists/shared/42/visibility"
        ));
        assert!(is_session_only_mutation_path(
            "/api/v1/account/lists/providers/trakt/oauth/start"
        ));
    }

    #[test]
    fn bearer_and_api_key_extractors_stay_in_sync() {
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, "bEaReR  mqk_abc123 ".parse().unwrap());
        assert!(has_bearer_authorization_header(&headers));
        assert_eq!(extract_bearer_token(&headers), Some("mqk_abc123"));

        headers.insert(header::AUTHORIZATION, "Bearer   ".parse().unwrap());
        assert!(has_bearer_authorization_header(&headers));
        assert_eq!(extract_bearer_token(&headers), None);

        headers.insert(header::AUTHORIZATION, "Basic dXNlcjpwYXNz".parse().unwrap());
        assert!(!has_bearer_authorization_header(&headers));
        assert_eq!(extract_bearer_token(&headers), None);

        headers.insert(API_KEY_HEADER_NAME, "  mqk_xyz  ".parse().unwrap());
        assert_eq!(extract_api_key_header(&headers), Some("mqk_xyz"));
    }

    #[tokio::test]
    async fn auth_rate_limiter_canonicalizes_ipv4_mapped_ipv6() {
        let limiter = AuthRateLimiter::new(1, 1);
        let v4 = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 5));
        let v6_mapped = IpAddr::V6(Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0xcb00, 0x7105));
        assert!(limiter.check(Some(v4)).await);
        // Same IP as IPv4-mapped IPv6 must hit the exhausted bucket, not get a fresh bucket.
        assert!(!limiter.check(Some(v6_mapped)).await);
    }

    #[tokio::test]
    async fn record_security_audit_offloads_to_background_and_drops_when_saturated() {
        use marquee_core::{AuditLogFilter, SecretKey};

        let db = marquee_core::connect_migrate_and_bootstrap("sqlite::memory:").await.unwrap();
        let secret = Arc::new(SecretKey::ephemeral_for_tests());
        let runtime = Arc::new(AppRuntime::new(db, secret));
        let state = ServerState {
            runtime: runtime.clone(),
            proxy: ProxyConfigHandle::new(crate::proxy::ProxyConfig::default()),
            sse_semaphore: Arc::new(Semaphore::new(MAX_SSE_CONNECTIONS)),
            sse_user_counts: Arc::new(Mutex::new(HashMap::new())),
            auth_rate_limiter: Arc::new(AuthRateLimiter::new(20, 10)),
            api_key_failure_limiter: Arc::new(AuthRateLimiter::new(20, 10)),
            security_audit_limiter: Arc::new(SecurityAuditLimiter::new(20, 10)),
            security_audit_semaphore: Arc::new(Semaphore::new(2)),
            general_settings_lock: Arc::new(tokio::sync::Mutex::new(())),
        };

        // 1. Saturate all permits: record_security_audit must return immediately and drop the write.
        let held = state
            .security_audit_semaphore
            .clone()
            .acquire_many_owned(2)
            .await
            .unwrap();
        state
            .record_security_audit(
                None,
                "security.rate_limited",
                Some("198.51.100.1".to_string()),
                Some("FloodTest/1.0".to_string()),
                json!({ "path": "/api/v1/auth/login" }),
            )
            .await;
        drop(held);

        // 2. With permits available, record_security_audit offloads onto runtime.tasks and persists.
        state
            .record_security_audit(
                None,
                "security.permission_denied",
                Some("198.51.100.2".to_string()),
                Some("PermTest/1.0".to_string()),
                json!({ "path": "/api/v1/iam/users" }),
            )
            .await;
        runtime.tasks.close();
        runtime.tasks.wait().await;

        let rate_limited = runtime
            .iam
            .list_audit_logs(AuditLogFilter {
                event_type: Some("security.rate_limited".to_string()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(
            rate_limited.items.is_empty(),
            "saturated security audit write must be dropped"
        );

        let perm_denied = runtime
            .iam
            .list_audit_logs(AuditLogFilter {
                event_type: Some("security.permission_denied".to_string()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(perm_denied.items.len(), 1);
    }
}
