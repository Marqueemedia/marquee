//! CSRF guard, credential header extraction, and Forward-Auth header parsing.
//!
//! Owns `csrf_guard_middleware`, `extract_forward_auth_headers`, and cookie-only route matching.
//! Does *not* own auth extractors (`middleware::extractors`) or audit/security headers
//! (`middleware::headers_audit`).
//! Invariants: cookie-only / session-only endpoints always enforce `X-Requested-With: Marquee`
//! and `Origin`/`Referer` checks even if `X-Api-Key` or `Bearer` is injected; `matches_https_upgrade`
//! applies ONLY when both `public_origin` and `trusted_proxies` are empty.

use std::sync::Arc;

use axum::{
    extract::{OriginalUri, Request, State},
    http::{HeaderMap, HeaderValue, Method, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde_json::json;
use url::Url;

use crate::error::ApiError;
use crate::proxy::RequestContext;

use super::{API_KEY_HEADER_NAME, CSRF_HEADER_NAME, CSRF_HEADER_VALUE, ServerState};

async fn reject_csrf(
    state: &ServerState,
    method: &str,
    path: &str,
    req_ctx: Option<RequestContext>,
    reason: &'static str,
    message: String,
) -> Response {
    let redacted_path = marquee_core::redact_http_path_secrets(path);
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
                "path": redacted_path,
                "reason": reason,
            }),
        )
        .await;
    tracing::warn!(path = %redacted_path, reason, detail = %message, "CSRF guard rejected request");
    ApiError::Forbidden(message).into_response()
}

pub(super) fn extract_api_key_header(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(API_KEY_HEADER_NAME)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub(super) fn extract_bearer_token(headers: &HeaderMap) -> Option<&str> {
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

pub(crate) fn has_bearer_authorization_header(headers: &HeaderMap) -> bool {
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
fn is_session_only_mutation_path(method: &Method, raw_path: &str) -> bool {
    let path = raw_path.strip_prefix("/api/v1").unwrap_or(raw_path);
    matches!(
        path,
        "/auth/logout"
            | "/auth/login"
            | "/auth/setup"
            | "/auth/change-password"
            | "/auth/me/preferences"
            | "/auth/jellyfin/login"
            | "/auth/device/pair"
            | "/auth/device/approve"
            | "/auth/device/logout"
            | "/auth/device/claim"
            | "/auth/device/code"
            | "/auth/device/poll"
            | "/auth/device/login"
            | "/auth/device/jellyfin/login"
            | "/auth/device/oidc/start"
            | "/auth/device/oidc/callback"
            | "/auth/device/plex/start"
            | "/auth/device/plex/poll"
            | "/auth/device/refresh"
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
            | "/account/request-preferences"
            | "/import-lists/multi-user-sharing"
            | "/calendar/feed-token/rotate"
            | "/media-management/config"
            | "/media-management/recycle-bin/cleanup"
            | "/media-servers/plex/pin"
            | "/schedules/config_backup/run"
            | "/settings/auth"
            | "/settings/email"
            | "/settings/requests"
            | "/system/backups/restore-upload"
            | "/system/backups/staged-db-restore"
            | "/system/artwork/cache"
    ) || path.starts_with("/auth/invites/")
        || path.starts_with("/iam/")
        || path == "/invites"
        || path.starts_with("/invites/")
        || path == "/retention/rules"
        || path.starts_with("/retention/rules/")
        || path == "/retention/evaluate"
        || path == "/retention/execute"
        || path == "/subtitles/providers"
        || path.starts_with("/subtitles/providers/")
        || path == "/account/lists"
        || path.starts_with("/account/lists/")
        || path.starts_with("/security/")
        || path.starts_with("/media-servers/plex/pin/")
        || path.starts_with("/settings/auth/")
        || path.starts_with("/settings/email/")
        || path == "/settings/mobile"
        || path.starts_with("/mobile/")
        || path.starts_with("/discover/matchmaker/rooms")
        || path.starts_with("/system/migrations/")
        || path.starts_with("/system/outbox/dead")
        || (path.starts_with("/import-lists/providers/")
            && (path.ends_with("/oauth/start") || path.ends_with("/oauth/poll")))
        || (*method == Method::DELETE && path.starts_with("/system/backups/"))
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
    let inner_path = req.uri().path().to_string();
    let path = req
        .extensions()
        .get::<OriginalUri>()
        .map(|u| u.0.path().to_string())
        .unwrap_or_else(|| inner_path.clone());
    let req_ctx = req.extensions().get::<RequestContext>().cloned();
    let is_cookie_only_auth_endpoint = is_session_only_mutation_path(req.method(), &inner_path);

    // Native mobile device sessions (`Authorization: Bearer mqd_...`) and public mobile auth
    // endpoints that never touch cookies are exempt from cookie CSRF checks when no browser
    // `Origin`/`Referer` headers are attached.
    let is_public_device_auth = matches!(
        inner_path.strip_prefix("/api/v1").unwrap_or(&inner_path),
        "/auth/device/claim"
            | "/auth/device/code"
            | "/auth/device/poll"
            | "/auth/device/login"
            | "/auth/device/jellyfin/login"
            | "/auth/device/oidc/start"
            | "/auth/device/oidc/callback"
            | "/auth/device/plex/start"
            | "/auth/device/plex/poll"
            | "/auth/device/refresh"
    );
    let has_no_browser_origin = req.headers().get(header::ORIGIN).is_none()
        && req.headers().get(header::REFERER).is_none();
    if has_no_browser_origin
        && (is_public_device_auth
            || extract_bearer_token(req.headers())
                .is_some_and(|t| t.starts_with(marquee_core::DEVICE_ACCESS_TOKEN_PREFIX)))
    {
        return next.run(req).await;
    }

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
        let effective_origin = req_ctx.as_ref().and_then(RequestContext::effective_origin);

        let matches_public = proxy
            .public_origin
            .as_deref()
            .is_some_and(|p| p.eq_ignore_ascii_case(&origin));
        let matches_effective = effective_origin
            .as_deref()
            .is_some_and(|e| e.eq_ignore_ascii_case(&origin));
        // Allow zero-config TLS-terminating reverse proxies ONLY when neither PUBLIC_URL nor
        // TRUSTED_PROXIES is configured (L-8). Once either is set, strict origin matching applies.
        let matches_https_upgrade = proxy.public_origin.is_none()
            && proxy.trusted_proxies.is_empty()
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

#[cfg(test)]
mod tests {
    use super::*;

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
            &Method::POST,
            "/import-lists/providers/trakt/oauth/start"
        ));
        assert!(is_session_only_mutation_path(
            &Method::POST,
            "/import-lists/providers/trakt/oauth/poll"
        ));
        assert!(is_session_only_mutation_path(
            &Method::POST,
            "/api/v1/import-lists/providers/tmdb/oauth/start"
        ));
        assert!(is_session_only_mutation_path(
            &Method::POST,
            "/api/v1/import-lists/providers/mdblist/oauth/poll"
        ));
        assert!(!is_session_only_mutation_path(
            &Method::POST,
            "/import-lists/providers/trakt/browse"
        ));
        assert!(is_session_only_mutation_path(
            &Method::PUT,
            "/import-lists/multi-user-sharing"
        ));
        assert!(is_session_only_mutation_path(&Method::POST, "/account/lists"));
        assert!(is_session_only_mutation_path(
            &Method::PUT,
            "/api/v1/account/lists/shared/42/visibility"
        ));
        assert!(is_session_only_mutation_path(
            &Method::POST,
            "/api/v1/account/lists/providers/trakt/oauth/start"
        ));
        assert!(is_session_only_mutation_path(
            &Method::PUT,
            "/settings/requests"
        ));
        assert!(is_session_only_mutation_path(
            &Method::PUT,
            "/api/v1/settings/requests"
        ));
        assert!(is_session_only_mutation_path(
            &Method::PUT,
            "/api/v1/media-management/config"
        ));
        assert!(is_session_only_mutation_path(
            &Method::POST,
            "/api/v1/media-management/recycle-bin/cleanup"
        ));
        assert!(is_session_only_mutation_path(
            &Method::POST,
            "/api/v1/schedules/config_backup/run"
        ));
        assert!(is_session_only_mutation_path(
            &Method::DELETE,
            "/api/v1/system/backups/snap.json"
        ));
        assert!(!is_session_only_mutation_path(
            &Method::POST,
            "/api/v1/system/backups"
        ));
        assert!(is_session_only_mutation_path(
            &Method::POST,
            "/api/v1/mobile/devices"
        ));
        assert!(is_session_only_mutation_path(
            &Method::POST,
            "/api/v1/mobile/inbox/read"
        ));
        assert!(is_session_only_mutation_path(
            &Method::PUT,
            "/api/v1/settings/mobile"
        ));
        assert!(is_session_only_mutation_path(
            &Method::POST,
            "/api/v1/system/migrations/arr/start"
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
}
