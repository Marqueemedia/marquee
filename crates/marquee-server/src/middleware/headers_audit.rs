//! Security response headers and 403/Arr-v3-429 rejection audit middleware.
//!
//! Owns `AuditActor`, `AuditActorSlot`, `security_audit_middleware`, and
//! `security_headers_middleware`.
//! Does *not* own authentication extraction (`middleware::extractors`) or CSRF enforcement
//! (`middleware::csrf`).
//! Invariants: audits `403 Forbidden` across `/api/v1/*` and `/api/v3/*` and audits Arr v3
//! `429 Too Many Requests` (`security.api_key_rate_limited`, M-19) using `OriginalUri`.

use std::sync::{Arc, Mutex};

use axum::{
    extract::{OriginalUri, Request, State},
    http::{HeaderName, HeaderValue, StatusCode, header},
    middleware::Next,
    response::Response,
};
use serde_json::json;

use marquee_core::{AuthMethod, AuthPrincipal};
use marquee_domain::UserId;

use crate::proxy::{ProxyConfigHandle, RequestContext};

use super::ServerState;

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

pub async fn security_audit_middleware(
    State(state): State<Arc<ServerState>>,
    mut req: Request,
    next: Next,
) -> Response {
    let method = req.method().as_str().to_string();
    let raw_path = req
        .extensions()
        .get::<OriginalUri>()
        .map(|u| u.0.path().to_string())
        .unwrap_or_else(|| req.uri().path().to_string());
    let path = marquee_core::redact_http_path_secrets(&raw_path);
    let req_ctx = req.extensions().get::<RequestContext>().cloned();
    let slot = AuditActorSlot::default();
    req.extensions_mut().insert(slot.clone());

    let res = next.run(req).await;

    if res.status() == StatusCode::FORBIDDEN {
        let actor = slot.get().or_else(|| {
            res.extensions().get::<AuthPrincipal>().map(|p| AuditActor {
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
                AuthMethod::DeviceSession => "device_session",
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
    } else if res.status() == StatusCode::TOO_MANY_REQUESTS
        && (path == "/api/v3" || path.contains("/api/v3/"))
        && res.extensions().get::<marquee_core::AuthPrincipal>().is_none()
    {
        let ip_str = req_ctx.as_ref().and_then(RequestContext::client_ip_string);
        let ua = req_ctx.and_then(|c| c.user_agent);
        state
            .record_security_audit(
                None,
                "security.api_key_rate_limited",
                ip_str,
                ua,
                json!({
                    "auth_source": "arr_v3",
                    "method": method,
                    "path": path,
                }),
            )
            .await;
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
    let path_lower = req_path.to_ascii_lowercase();
    let is_api = req_path.contains("/api/v1/")
        || req_path.contains("/api/v3/")
        || path_lower.contains("/mediacover");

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
