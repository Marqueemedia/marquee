//! Per-IP authentication/credential rate limiters and bounded security-audit limiter.
//!
//! Owns `AuthRateLimiter`, `SecurityAuditLimiter`, and `auth_rate_limit_middleware`.
//! Does *not* own request extraction (`middleware::extractors`) or CSRF checks (`middleware::csrf`).
//! Invariants: canonicalizes IPv4-mapped IPv6 addresses to IPv4 buckets; records `OriginalUri`
//! paths when auditing `security.rate_limited`.

use std::net::IpAddr;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    extract::{OriginalUri, Request, State},
    http::{HeaderValue, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use governor::{Quota, RateLimiter, clock::DefaultClock, state::InMemoryState, state::NotKeyed};
use moka::future::Cache;
use serde_json::json;

use crate::error::ApiError;
use crate::proxy::RequestContext;

use super::ServerState;

type DirectLimiter = RateLimiter<NotKeyed, InMemoryState, DefaultClock>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum IpBucketKey {
    Ip(IpAddr),
    Unknown,
}

pub struct AuthRateLimiter {
    buckets: Cache<IpBucketKey, Arc<DirectLimiter>>,
    blocked_ips: Cache<IpBucketKey, ()>,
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
        let blocked_ips = Cache::builder()
            .max_capacity(10_000)
            .time_to_live(Duration::from_secs(60))
            .build();
        Self {
            buckets,
            blocked_ips,
            quota,
        }
    }

    fn key_for(client_ip: Option<IpAddr>) -> IpBucketKey {
        client_ip
            .map(|ip| IpBucketKey::Ip(ip.to_canonical()))
            .unwrap_or(IpBucketKey::Unknown)
    }

    /// Returns `true` when `client_ip` is in its 60-second cooldown window after exceeding
    /// the failed-credential quota, allowing callers to reject before hitting `ReadDb`.
    pub async fn is_blocked(&self, client_ip: Option<IpAddr>) -> bool {
        let key = Self::key_for(client_ip);
        self.blocked_ips.get(&key).await.is_some()
    }

    pub async fn check(&self, client_ip: Option<IpAddr>) -> bool {
        let key = Self::key_for(client_ip);
        let quota = self.quota;
        let limiter = self
            .buckets
            .get_with(key, async move { Arc::new(RateLimiter::direct(quota)) })
            .await;
        if limiter.check().is_ok() {
            true
        } else {
            self.blocked_ips.insert(key, ()).await;
            false
        }
    }
}

impl marquee_arr_v3::FailedCredentialLimiter for AuthRateLimiter {
    fn is_blocked(
        &self,
        client_ip: Option<IpAddr>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + '_>> {
        Box::pin(async move { AuthRateLimiter::is_blocked(self, client_ip).await })
    }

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

pub async fn auth_rate_limit_middleware(
    State((limiter, state)): State<(Arc<AuthRateLimiter>, Option<Arc<ServerState>>)>,
    req: Request,
    next: Next,
) -> Response {
    let req_ctx = req.extensions().get::<RequestContext>().cloned();
    let client_ip = req_ctx.as_ref().and_then(|ctx| ctx.client_ip);

    if !limiter.check(client_ip).await {
        let raw_path = req
            .extensions()
            .get::<OriginalUri>()
            .map(|u| u.0.path().to_string())
            .unwrap_or_else(|| req.uri().path().to_string());
        let path = marquee_core::redact_http_path_secrets(&raw_path);
        tracing::warn!(
            client_ip = ?client_ip,
            path = %path,
            "authentication rate limit exceeded"
        );
        if let Some(state) = state {
            let method = req.method().as_str().to_string();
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[tokio::test]
    async fn auth_rate_limiter_canonicalizes_ipv4_mapped_ipv6_and_sets_cooldown() {
        let limiter = AuthRateLimiter::new(1, 1);
        let v4 = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 5));
        let v6_mapped = IpAddr::V6(Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0xcb00, 0x7105));
        assert!(!limiter.is_blocked(Some(v4)).await);
        assert!(limiter.check(Some(v4)).await);
        assert!(!limiter.is_blocked(Some(v4)).await);
        assert!(!limiter.check(Some(v6_mapped)).await);
        assert!(limiter.is_blocked(Some(v4)).await);
        assert!(limiter.is_blocked(Some(v6_mapped)).await);
    }
}
