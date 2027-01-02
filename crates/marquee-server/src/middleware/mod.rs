//! HTTP authentication, RBAC extractors, CSRF guard, rate limiting, and security audit facade.
//!
//! Owns `ServerState`, constants, and re-exports `middleware::{rate_limit, csrf, headers_audit,
//! extractors}` so routes continue importing from `crate::middleware::*`.
//! Does *not* own business rules or session persistence (`marquee-core::auth`).
//! Invariants: `ServerState` holds separate bounded limiters for auth endpoints, API-key
//! failures, failed session cookies (60/min burst 20), and security audit writes.

mod csrf;
mod extractors;
mod headers_audit;
mod rate_limit;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use marquee_core::{AppRuntime, AuditContext};
use marquee_domain::UserId;
use tokio::sync::Semaphore;

use crate::proxy::{ProxyConfigHandle, RequestContext};

pub use self::csrf::csrf_guard_middleware;
pub(crate) use self::csrf::{extract_forward_auth_headers, has_bearer_authorization_header};
pub use self::extractors::{
    AdminSessionSystemSettingsAndUsers, AdminSessionUser, AdminWebSessionSystemSettingsAndUsers,
    AdminWebSessionUser, AuthUser, RequireCalendarView, RequireDiscoverView, RequireLibraryDelete,
    RequireLibraryManage, RequireLibraryManageAndSystemSettings,
    RequireLibraryManageOrRequestsManage, RequireLibraryManageOrSystemSettings, RequireLibraryView,
    RequireLibraryViewAndSystemSettings, RequireLibraryViewOrRequestsManage,
    RequireManualImportPerms, RequireQueueManage, RequireQueueManageAndSystemSettings,
    RequireQueueView, RequireRequestsManage, RequireSystemSettings, SessionCalendarView,
    SessionDiscoverView, SessionLibraryView, SessionPersonalLists,
    SessionQueueManageAndLibraryDelete,
    SessionRequestsManageLibraryDeleteQueueManage, SessionSystemSettings,
    SessionSystemSettingsAndLibraryDelete, SessionSystemSettingsAndUsers, SessionSystemUsers,
    SessionUser, WebSessionUser,
    check_failed_credential_rate_limit, reject_if_credential_rate_limited,
};
pub use self::headers_audit::{
    AuditActor, AuditActorSlot, security_audit_middleware, security_headers_middleware,
};
pub use self::rate_limit::{AuthRateLimiter, SecurityAuditLimiter, auth_rate_limit_middleware};

pub const SESSION_COOKIE_NAME: &str = "marquee_v2_session";
pub const CSRF_HEADER_NAME: &str = "x-requested-with";
pub const CSRF_HEADER_VALUE: &str = "Marquee";
pub const API_KEY_HEADER_NAME: &str = "x-api-key";
pub const MAX_SSE_CONNECTIONS: usize = 256;
pub const MAX_SSE_ADMIN_OVERFLOW: usize = 32;
pub const MAX_SSE_CONNECTIONS_PER_USER: usize = 16;
pub const MAX_PENDING_SECURITY_AUDITS: usize = 16;

#[derive(Clone)]
pub struct ServerState {
    pub runtime: Arc<AppRuntime>,
    pub proxy: ProxyConfigHandle,
    pub sse_semaphore: Arc<Semaphore>,
    pub sse_admin_semaphore: Arc<Semaphore>,
    pub sse_user_counts: Arc<Mutex<HashMap<UserId, usize>>>,
    pub auth_rate_limiter: Arc<AuthRateLimiter>,
    pub api_key_failure_limiter: Arc<AuthRateLimiter>,
    pub cookie_failure_limiter: Arc<AuthRateLimiter>,
    pub security_audit_limiter: Arc<SecurityAuditLimiter>,
    pub ops_rate_limiter: Arc<SecurityAuditLimiter>,
    pub interactive_rate_limiter: Arc<SecurityAuditLimiter>,
    pub security_audit_semaphore: Arc<Semaphore>,
    pub general_settings_lock: Arc<tokio::sync::Mutex<()>>,
}

impl ServerState {
    /// Checks the per-(operation, user) rate limit for expensive outbound/I/O endpoints
    /// (connectivity tests, forced update refreshes, full log downloads).
    pub async fn check_ops_rate_limit(
        &self,
        op: &str,
        user_id: UserId,
    ) -> Result<(), crate::error::ApiError> {
        if !self.ops_rate_limiter.allow(op, &user_id.to_string()).await {
            return Err(crate::error::ApiError::TooManyRequests(
                "Too many requests for this operation; please wait and try again".to_string(),
            ));
        }
        Ok(())
    }

    /// Checks the higher-frequency per-(operation, user) rate limit for interactive/polling
    /// endpoints (request submission/options/moderation, invite creation, OAuth polling).
    pub async fn check_interactive_rate_limit(
        &self,
        op: &str,
        user_id: UserId,
    ) -> Result<(), crate::error::ApiError> {
        if !self
            .interactive_rate_limiter
            .allow(op, &user_id.to_string())
            .await
        {
            return Err(crate::error::ApiError::TooManyRequests(
                "Too many requests; please wait and try again".to_string(),
            ));
        }
        Ok(())
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use marquee_core::{AuditLogFilter, SecretKey};
    use serde_json::json;

    #[tokio::test]
    async fn record_security_audit_offloads_to_background_and_drops_when_saturated() {
        let db = marquee_core::connect_migrate_and_bootstrap("sqlite::memory:")
            .await
            .unwrap();
        let secret = Arc::new(SecretKey::ephemeral_for_tests());
        let runtime = Arc::new(AppRuntime::new(db, secret));
        let state = ServerState {
            runtime: runtime.clone(),
            proxy: ProxyConfigHandle::new(crate::proxy::ProxyConfig::default()),
            sse_semaphore: Arc::new(Semaphore::new(MAX_SSE_CONNECTIONS)),
            sse_admin_semaphore: Arc::new(Semaphore::new(MAX_SSE_ADMIN_OVERFLOW)),
            sse_user_counts: Arc::new(Mutex::new(HashMap::new())),
            auth_rate_limiter: Arc::new(AuthRateLimiter::new(20, 10)),
            api_key_failure_limiter: Arc::new(AuthRateLimiter::new(20, 10)),
            cookie_failure_limiter: Arc::new(AuthRateLimiter::new(60, 20)),
            security_audit_limiter: Arc::new(SecurityAuditLimiter::new(20, 10)),
            ops_rate_limiter: Arc::new(SecurityAuditLimiter::new(10, 5)),
            interactive_rate_limiter: Arc::new(SecurityAuditLimiter::new(60, 20)),
            security_audit_semaphore: Arc::new(Semaphore::new(2)),
            general_settings_lock: Arc::new(tokio::sync::Mutex::new(())),
        };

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
