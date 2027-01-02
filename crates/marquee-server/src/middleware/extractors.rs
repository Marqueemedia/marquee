//! Axum authentication and permission extractors (`AuthUser`, `SessionUser`, `AdminSessionUser`).
//!
//! Owns `FromRequestParts` implementations for credential extraction, continuous Forward-Auth
//! re-validation (FED-04), failed-credential/cookie rate limiting, and typed permission extractors.
//! Does *not* own CSRF enforcement (`middleware::csrf`) or audit headers (`middleware::headers_audit`).
//! Invariants: checks `api_key_failure_limiter` on invalid/disabled API keys and
//! `cookie_failure_limiter` on invalid/disabled session cookies; uses `get_auth_public()` once
//! and passes `&auth_cfg.forward_auth` into `verify_forward_auth_live_groups_with_config`.

use std::sync::Arc;

use axum::{
    extract::{FromRequestParts, OriginalUri},
    http::request::Parts,
};
use axum_extra::extract::cookie::CookieJar;
use serde_json::json;

use marquee_core::AuthPrincipal;

use crate::error::ApiError;
use crate::proxy::RequestContext;

use super::csrf::{
    extract_api_key_header, extract_bearer_token, extract_forward_auth_headers,
    has_bearer_authorization_header,
};
use super::headers_audit::{AuditActor, AuditActorSlot};
use super::{API_KEY_HEADER_NAME, SESSION_COOKIE_NAME, ServerState};

/// Authenticated principal extractor checking `X-Api-Key`, `Authorization: Bearer`,
/// and finally the `marquee_v2_session` cookie.
pub struct AuthUser(pub AuthPrincipal);

/// Authenticated principal extractor requiring an interactive `AuthMethod::Session` cookie
/// or paired mobile `AuthMethod::DeviceSession` (rejecting API keys with `403 Forbidden`).
pub struct SessionUser(pub AuthPrincipal);

/// Authenticated principal extractor requiring an interactive session held by an active effective
/// system `Admin` (rejecting API keys and non-Admins with `403`).
pub struct AdminSessionUser(pub AuthPrincipal);

/// Authenticated principal extractor requiring strictly a browser-cookie `AuthMethod::Session`
/// (rejecting both API keys and mobile `AuthMethod::DeviceSession` Bearer tokens).
pub struct WebSessionUser(pub AuthPrincipal);

/// Authenticated principal extractor requiring a browser-cookie `AuthMethod::Session` held by an
/// active effective system `Admin` (used for destructive server recovery endpoints).
pub struct AdminWebSessionUser(pub AuthPrincipal);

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

pub async fn reject_if_credential_rate_limited(
    state: &ServerState,
    req_ctx: Option<&RequestContext>,
    auth_source: &'static str,
    path: &str,
) -> Result<(), ApiError> {
    let client_ip = req_ctx.and_then(|c| c.client_ip);
    let limiter = if auth_source == "cookie" {
        &state.cookie_failure_limiter
    } else {
        &state.api_key_failure_limiter
    };
    if limiter.is_blocked(client_ip).await {
        tracing::warn!(
            auth_source,
            client_ip = ?client_ip,
            path,
            "request rejected by pre-auth failed-credential cooldown"
        );
        let ip_str = req_ctx.and_then(RequestContext::client_ip_string);
        let ua = req_ctx.and_then(|c| c.user_agent.clone());
        let event_type = if auth_source == "cookie" {
            "security.cookie_rate_limited"
        } else {
            "security.api_key_rate_limited"
        };
        state
            .record_security_audit(
                None,
                event_type,
                ip_str,
                ua,
                json!({
                    "auth_source": auth_source,
                    "path": path,
                    "cooldown": true,
                }),
            )
            .await;
        return Err(ApiError::TooManyRequests(
            "Too many failed authentication attempts; please try again later".to_string(),
        ));
    }
    Ok(())
}

pub async fn check_failed_credential_rate_limit(
    state: &ServerState,
    req_ctx: Option<&RequestContext>,
    auth_source: &'static str,
    path: &str,
    default_err: ApiError,
) -> ApiError {
    let client_ip = req_ctx.and_then(|c| c.client_ip);
    let limiter = if auth_source == "cookie" {
        &state.cookie_failure_limiter
    } else {
        &state.api_key_failure_limiter
    };
    if !limiter.check(client_ip).await {
        tracing::warn!(
            auth_source,
            client_ip = ?client_ip,
            path,
            "failed credential rate limit exceeded"
        );
        let ip_str = req_ctx.and_then(RequestContext::client_ip_string);
        let ua = req_ctx.and_then(|c| c.user_agent.clone());
        let event_type = if auth_source == "cookie" {
            "security.cookie_rate_limited"
        } else {
            "security.api_key_rate_limited"
        };
        state
            .record_security_audit(
                None,
                event_type,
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
        let req_path = parts
            .extensions
            .get::<OriginalUri>()
            .map(|u| u.0.path().to_string())
            .unwrap_or_else(|| parts.uri.path().to_string());

        if parts.headers.contains_key(API_KEY_HEADER_NAME) {
            reject_if_credential_rate_limited(state, req_ctx.as_ref(), "x-api-key", &req_path)
                .await?;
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
            reject_if_credential_rate_limited(state, req_ctx.as_ref(), "bearer", &req_path).await?;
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
            if token.starts_with(marquee_core::DEVICE_ACCESS_TOKEN_PREFIX) {
                match state.runtime.auth.authenticate_device_session(token).await {
                    Ok(principal) => return Ok(finalize_auth(parts, principal)),
                    Err(marquee_core::CoreError::Unauthorized(msg)) => {
                        tracing::warn!(auth_source = "bearer_device", "device session auth failed");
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
                        tracing::warn!(auth_source = "bearer_device", "device session auth forbidden");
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
                        tracing::warn!(auth_source = "bearer_device", "device session auth failed");
                        return Err(err.into());
                    }
                }
            }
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
        reject_if_credential_rate_limited(state, req_ctx.as_ref(), "cookie", &req_path).await?;
        let principal = match state.runtime.auth.authenticate_session(cookie.value()).await {
            Ok(p) => p,
            Err(marquee_core::CoreError::Unauthorized(msg)) => {
                tracing::debug!(auth_source = "cookie", "session cookie authentication failed");
                return Err(check_failed_credential_rate_limit(
                    state,
                    req_ctx.as_ref(),
                    "cookie",
                    &req_path,
                    ApiError::Unauthorized(msg),
                )
                .await);
            }
            Err(marquee_core::CoreError::Forbidden(msg)) => {
                tracing::debug!(auth_source = "cookie", "session cookie authentication forbidden");
                return Err(check_failed_credential_rate_limit(
                    state,
                    req_ctx.as_ref(),
                    "cookie",
                    &req_path,
                    ApiError::Forbidden(msg),
                )
                .await);
            }
            Err(err) => return Err(err.into()),
        };

        // Continuous Forward-Auth re-validation (FED-04): uses `get_auth_public()` once and
        // passes `&auth_cfg.forward_auth` directly into `verify_forward_auth_live_groups_with_config`.
        if principal.session_provider.as_deref() == Some("forward_auth") {
            let is_trusted = req_ctx.as_ref().is_some_and(|c| c.is_trusted_proxy);
            let auth_cfg = state.runtime.settings.get_auth_public().await?;
            let fa = &auth_cfg.forward_auth;
            let expected_subject = principal.session_subject.as_deref().unwrap_or("");
            let live_matches = if is_trusted && fa.enabled && !expected_subject.is_empty() {
                match extract_forward_auth_headers(&parts.headers, fa) {
                    Ok(extracted) if extracted.user == expected_subject => state
                        .runtime
                        .external_auth
                        .verify_forward_auth_live_groups_with_config(
                            principal.user_id,
                            &extracted.groups,
                            fa,
                        )
                        .await
                        .unwrap_or(false),
                    _ => false,
                }
            } else {
                false
            };
            if !live_matches {
                // Tombstone and evict the session in memory immediately so replaying the cookie
                // fails closed right away, then offload the DB session row deletion to a bounded
                // background task so HTTP GET handlers never synchronously execute a `write_tx`.
                if let Some(ref token_hash) = principal.session_token_hash {
                    state
                        .runtime
                        .auth
                        .sessions()
                        .revoke_token_hash_immediately(token_hash.clone())
                        .await;
                } else {
                    state
                        .runtime
                        .auth
                        .sessions()
                        .invalidate_user(principal.user_id)
                        .await;
                }
                if let Ok(permit) = state.security_audit_semaphore.clone().try_acquire_owned() {
                    let auth = state.runtime.auth.clone();
                    let raw_cookie = cookie.value().to_string();
                    state.runtime.tasks.spawn(async move {
                        let _permit = permit;
                        let _ = auth.logout(&raw_cookie).await;
                    });
                }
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

impl FromRequestParts<Arc<ServerState>> for WebSessionUser {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<ServerState>,
    ) -> Result<Self, Self::Rejection> {
        let AuthUser(principal) = AuthUser::from_request_parts(parts, state).await?;
        principal.require_web_session()?;
        Ok(Self(principal))
    }
}

impl FromRequestParts<Arc<ServerState>> for AdminWebSessionUser {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<ServerState>,
    ) -> Result<Self, Self::Rejection> {
        let AuthUser(principal) = AuthUser::from_request_parts(parts, state).await?;
        principal.require_admin_web_session()?;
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
    /// Authenticated principal with `queue.view`, enforced before Path/Query/JSON extraction.
    pub struct RequireQueueView(AuthUser, ["queue.view"]);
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
    /// Authenticated principal with `library.delete`, enforced before Path/Query/JSON extraction.
    pub struct RequireLibraryDelete(AuthUser, ["library.delete"]);
);
define_perm_extractor!(
    /// Authenticated principal with `calendar.view`, enforced before Path/Query/JSON extraction.
    pub struct RequireCalendarView(AuthUser, ["calendar.view"]);
);
define_perm_extractor!(
    /// Interactive session principal with `calendar.view`, enforced before Path/Query/JSON extraction.
    pub struct SessionCalendarView(SessionUser, ["calendar.view"]);
);
define_perm_extractor!(
    /// Interactive session principal with `library.view`, enforced before JSON body extraction.
    pub struct SessionLibraryView(SessionUser, ["library.view"]);
);

/// Authenticated principal with `library.view` OR `requests.create`, enforced before Path/Query extraction.
pub struct RequireDiscoverView(pub AuthPrincipal);

impl FromRequestParts<Arc<ServerState>> for RequireDiscoverView {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<ServerState>,
    ) -> Result<Self, Self::Rejection> {
        let AuthUser(principal) = AuthUser::from_request_parts(parts, state).await?;
        if !principal.has_permission("library.view")
            && !principal.has_permission("requests.create")
        {
            principal.require_permission("library.view")?;
        }
        Ok(Self(principal))
    }
}

/// Interactive session principal with `library.view` OR `requests.create`, enforced before Path/Query/JSON extraction.
pub struct SessionDiscoverView(pub AuthPrincipal);

impl FromRequestParts<Arc<ServerState>> for SessionDiscoverView {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<ServerState>,
    ) -> Result<Self, Self::Rejection> {
        let SessionUser(principal) = SessionUser::from_request_parts(parts, state).await?;
        if !principal.has_permission("library.view")
            && !principal.has_permission("requests.create")
        {
            principal.require_permission("library.view")?;
        }
        Ok(Self(principal))
    }
}

/// Authenticated principal with `library.view` OR `requests.manage`, enforced before Query extraction.
pub struct RequireLibraryViewOrRequestsManage(pub AuthPrincipal);

impl FromRequestParts<Arc<ServerState>> for RequireLibraryViewOrRequestsManage {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<ServerState>,
    ) -> Result<Self, Self::Rejection> {
        let AuthUser(principal) = AuthUser::from_request_parts(parts, state).await?;
        if !principal.has_permission("library.view")
            && !principal.has_permission("requests.manage")
        {
            principal.require_permission("library.view")?;
        }
        Ok(Self(principal))
    }
}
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
    /// Interactive session principal with `requests.manage` + `library.delete` + `queue.manage`.
    pub struct SessionRequestsManageLibraryDeleteQueueManage(
        SessionUser,
        ["requests.manage", "library.delete", "queue.manage"]
    );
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
define_perm_extractor!(
    /// Browser-cookie effective-Admin session principal with `system.settings` + `system.users`, rejecting API keys and mobile DeviceSessions.
    pub struct AdminWebSessionSystemSettingsAndUsers(AdminWebSessionUser, ["system.settings", "system.users"]);
);
define_perm_extractor!(
    /// Authenticated principal with `queue.manage` + `system.settings`, enforced before JSON body extraction.
    pub struct RequireQueueManageAndSystemSettings(AuthUser, ["queue.manage", "system.settings"]);
);
define_perm_extractor!(
    /// Interactive session principal with `queue.manage` + `library.delete`, enforced before JSON body extraction.
    pub struct SessionQueueManageAndLibraryDelete(SessionUser, ["queue.manage", "library.delete"]);
);
define_perm_extractor!(
    /// Authenticated principal with `library.view` + `system.settings`, enforced before Path/Query extraction.
    pub struct RequireLibraryViewAndSystemSettings(AuthUser, ["library.view", "system.settings"]);
);
define_perm_extractor!(
    /// Interactive session principal with `system.settings` + `library.delete`, enforced before Path/JSON extraction.
    pub struct SessionSystemSettingsAndLibraryDelete(SessionUser, ["system.settings", "library.delete"]);
);

/// Authenticated principal with `library.manage` OR `requests.manage`, enforced before Path/JSON extraction.
pub struct RequireLibraryManageOrRequestsManage(pub AuthPrincipal);

impl FromRequestParts<Arc<ServerState>> for RequireLibraryManageOrRequestsManage {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<ServerState>,
    ) -> Result<Self, Self::Rejection> {
        let AuthUser(principal) = AuthUser::from_request_parts(parts, state).await?;
        if !principal.has_permission("library.manage")
            && !principal.has_permission("requests.manage")
        {
            principal.require_permission("library.manage")?;
        }
        Ok(Self(principal))
    }
}
