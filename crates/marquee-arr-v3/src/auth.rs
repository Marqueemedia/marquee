//! Arr v3 API-key authentication, failed-credential rate limiting, and scope resolution middleware.
//!
//! Owns [`ArrClientIp`], [`FailedCredentialLimiter`], `arr_v3_auth_middleware`,
//! `fixed_scope_middleware`, and `path_library_scope_middleware`.
//! Does *not* own route registration (`router.rs`) or request extractors (`extractors.rs`).
//! Invariants: strips `?apikey=` from all logs; validates `library_id` existence on `ReadDb` in
//! `path_library_scope_middleware` so nonexistent mounts fail closed with `404`.

use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;

use axum::{
    Json,
    extract::{ConnectInfo, Path, Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde_json::json;
use url::form_urlencoded;

use marquee_core::{AppRuntime, AuthPrincipal, CoreError};
use marquee_domain::LibraryId;

use crate::extractors::{ArrError, ArrScope};

/// Resolved client IP injected by the host server's proxy-context middleware so
/// Arr v3 rate limiting keys on the trusted client IP rather than the reverse proxy.
#[derive(Debug, Clone, Copy)]
pub struct ArrClientIp(pub IpAddr);

/// Instance-owned failed-credential rate-limiter hook provided by the host server.
/// Returns `true` if the failed attempt is within quota (`401`), or `false` when the IP
/// has exceeded the failed-credential limit (`429 Too Many Requests`).
pub trait FailedCredentialLimiter: Send + Sync {
    fn is_blocked(
        &self,
        client_ip: Option<IpAddr>,
    ) -> Pin<Box<dyn Future<Output = bool> + Send + '_>>;

    fn record_failure(
        &self,
        client_ip: Option<IpAddr>,
    ) -> Pin<Box<dyn Future<Output = bool> + Send + '_>>;
}

#[derive(Clone)]
pub(crate) struct ArrAuthState {
    pub(crate) runtime: Arc<AppRuntime>,
    pub(crate) failure_limiter: Option<Arc<dyn FailedCredentialLimiter>>,
}

fn too_many_requests_response() -> Response {
    let mut res = (
        StatusCode::TOO_MANY_REQUESTS,
        Json(json!({ "message": "Too many failed authentication attempts; please try again later" })),
    )
        .into_response();
    res.headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("60"));
    res
}

pub(crate) async fn arr_v3_auth_middleware(
    State(auth_state): State<ArrAuthState>,
    mut req: Request,
    next: Next,
) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let client_ip = req
        .extensions()
        .get::<ArrClientIp>()
        .map(|c| c.0.to_canonical())
        .or_else(|| {
            req.extensions()
                .get::<ConnectInfo<SocketAddr>>()
                .map(|ci| ci.0.ip().to_canonical())
        });

    let (auth_source, attempted_credential, extracted_key) =
        if let Some(val) = req.headers().get("x-api-key") {
            (
                "x-api-key",
                true,
                val.to_str()
                    .ok()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
            )
        } else if let Some(auth_val) = req
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| {
                s.eq_ignore_ascii_case("bearer")
                    || s.as_bytes()
                        .get(..7)
                        .is_some_and(|p| p.eq_ignore_ascii_case(b"bearer "))
            })
        {
            let token = auth_val.get(7..).map(str::trim).unwrap_or("");
            ("bearer", true, (!token.is_empty()).then(|| token.to_string()))
        } else {
            let query_pair = req.uri().query().and_then(|q| {
                form_urlencoded::parse(q.as_bytes())
                    .find(|(k, _)| k.eq_ignore_ascii_case("apikey"))
                    .map(|(_, v)| v.trim().to_string())
            });
            let attempted = query_pair.is_some();
            ("query", attempted, query_pair.filter(|s| !s.is_empty()))
        };

    if attempted_credential
        && let Some(ref limiter) = auth_state.failure_limiter
        && limiter.is_blocked(client_ip).await
    {
        tracing::warn!(
            method = %method,
            path = %path,
            auth_source,
            client_ip = ?client_ip,
            "arr_v3 request blocked by pre-auth failed-credential cooldown"
        );
        return too_many_requests_response();
    }

    let Some(raw_key) = extracted_key else {
        tracing::warn!(
            method = %method,
            path = %path,
            "arr_v3 request rejected: missing API key (expected X-Api-Key header, Bearer token, or ?apikey=)"
        );
        if attempted_credential
            && let Some(ref limiter) = auth_state.failure_limiter
            && !limiter.record_failure(client_ip).await
        {
            tracing::warn!(
                method = %method,
                path = %path,
                auth_source,
                client_ip = ?client_ip,
                "arr_v3 failed credential rate limit exceeded"
            );
            return too_many_requests_response();
        }
        return ArrError::unauthorized("Unauthorized").into_response();
    };

    match auth_state.runtime.auth.authenticate_api_key(&raw_key).await {
        Ok(principal) => {
            tracing::Span::current()
                .record("user_id", tracing::field::display(&principal.user_id));
            tracing::debug!(
                method = %method,
                path = %path,
                auth_source,
                user = %principal.username,
                "arr_v3 request authenticated"
            );
            req.extensions_mut().insert(principal.clone());
            let mut res = next.run(req).await;
            res.extensions_mut().insert(principal);
            res
        }
        Err(CoreError::Forbidden(msg)) => {
            tracing::warn!(
                method = %method,
                path = %path,
                auth_source,
                reason = %msg,
                "arr_v3 request forbidden"
            );
            if let Some(ref limiter) = auth_state.failure_limiter
                && !limiter.record_failure(client_ip).await
            {
                tracing::warn!(
                    method = %method,
                    path = %path,
                    auth_source,
                    client_ip = ?client_ip,
                    "arr_v3 failed credential rate limit exceeded"
                );
                return too_many_requests_response();
            }
            ArrError::forbidden(msg).into_response()
        }
        Err(err) => {
            let safe_reason = marquee_core::redact_secrets_in_text(&err.to_string());
            tracing::warn!(
                method = %method,
                path = %path,
                auth_source,
                reason = %safe_reason,
                "arr_v3 request rejected: API key authentication failed"
            );
            if let Some(ref limiter) = auth_state.failure_limiter
                && !limiter.record_failure(client_ip).await
            {
                tracing::warn!(
                    method = %method,
                    path = %path,
                    auth_source,
                    client_ip = ?client_ip,
                    "arr_v3 failed credential rate limit exceeded"
                );
                return too_many_requests_response();
            }
            ArrError::unauthorized("Unauthorized").into_response()
        }
    }
}

pub(crate) async fn fixed_scope_middleware(
    State(scope): State<ArrScope>,
    mut req: Request,
    next: Next,
) -> Response {
    req.extensions_mut().insert(scope);
    next.run(req).await
}

pub(crate) async fn path_library_scope_middleware(
    State(runtime): State<Arc<AppRuntime>>,
    Path(params): Path<HashMap<String, String>>,
    mut req: Request,
    next: Next,
) -> Response {
    let Some(principal) = req.extensions().get::<AuthPrincipal>() else {
        return ArrError::unauthorized("Unauthorized").into_response();
    };
    let is_mediacover = req
        .uri()
        .path()
        .split('/')
        .find(|s| !s.is_empty())
        .is_some_and(|seg| {
            seg.eq_ignore_ascii_case("mediacover")
                || seg.eq_ignore_ascii_case("mediacoverproxy")
        });
    if is_mediacover {
        if !principal.has_permission("library.view") {
            return ArrError::forbidden("Missing required permission: library.view")
                .into_response();
        }
    } else {
        let has_any_arr_perm = [
            "library.view",
            "library.manage",
            "library.delete",
            "calendar.view",
            "queue.view",
            "queue.manage",
            "system.settings",
        ]
        .iter()
        .any(|p| principal.has_permission(p));
        if !has_any_arr_perm {
            return ArrError::forbidden("Missing required Arr v3 permission").into_response();
        }
    }
    let Some(raw) = params.get("library_id") else {
        return ArrError::bad_request("Missing library_id in path").into_response();
    };
    let Ok(library_id) = raw.trim().parse::<i64>() else {
        return ArrError::bad_request(format!("Invalid library_id '{raw}'")).into_response();
    };
    if library_id <= 0 {
        return ArrError::bad_request(format!("Invalid library_id '{raw}'")).into_response();
    }
    let lib_id = LibraryId::new(library_id);
    if let Err(err) = runtime.libraries.get(lib_id).await {
        return ArrError::from(err).into_response();
    }
    req.extensions_mut().insert(ArrScope::Library(lib_id));
    next.run(req).await
}
