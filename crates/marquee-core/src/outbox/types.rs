//! Outbox handler traits, DTOs, error classification, and default/routing handlers.
//!
//! Owns [`OutboxDispatchError`], [`DeadOutboxEventView`], [`OutboxEventInput`],
//! [`OutboxBatchSummary`], [`OutboxHandler`], [`LoggingOutboxHandler`], and
//! [`RoutingOutboxHandler`]. Does *not* own DB queries or dispatch loops.
//! Invariants: `LoggingOutboxHandler` never logs raw payloads; `RoutingOutboxHandler` logs a
//! warning on unregistered topics so misconfigured topics are visible.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration as StdDuration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use marquee_domain::OutboxEventId;
use marquee_integrations::http::is_ssrf_blocked_error;
use marquee_integrations::resilience::ClassifiedHttpError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::MAX_OUTBOX_BACKOFF_SECS;

/// Typed outbox delivery error distinguishing permanent 4xx/configuration failures (which
/// dead-letter immediately) from transient network/429/5xx failures (which retry with backoff).
#[derive(Debug, Clone)]
pub enum OutboxDispatchError {
    Permanent(String),
    Transient {
        message: String,
        retry_after: Option<StdDuration>,
    },
}

impl OutboxDispatchError {
    pub fn permanent(message: impl Into<String>) -> Self {
        Self::Permanent(message.into())
    }

    pub fn transient(message: impl Into<String>, retry_after: Option<StdDuration>) -> Self {
        Self::Transient {
            message: message.into(),
            retry_after,
        }
    }
}

impl fmt::Display for OutboxDispatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Permanent(msg) => f.write_str(msg),
            Self::Transient { message, .. } => f.write_str(message),
        }
    }
}

impl std::error::Error for OutboxDispatchError {}

pub(super) fn classify_outbox_error(err: &anyhow::Error) -> (bool, Option<StdDuration>) {
    if let Some(dispatch_err) = err.downcast_ref::<OutboxDispatchError>() {
        return match dispatch_err {
            OutboxDispatchError::Permanent(_) => (true, None),
            OutboxDispatchError::Transient { retry_after, .. } => (false, *retry_after),
        };
    }
    if let Some(http_err) = err.downcast_ref::<ClassifiedHttpError>() {
        return (http_err.permanent, http_err.retry_after);
    }
    if is_ssrf_blocked_error(err.as_ref()) {
        return (true, None);
    }
    (false, None)
}

pub(super) fn compute_retry_backoff_secs(attempt: i32, retry_after: Option<StdDuration>) -> i64 {
    let exp = (attempt - 1).clamp(0, 10) as u32;
    let base = 15i64
        .saturating_mul(1i64 << exp)
        .min(MAX_OUTBOX_BACKOFF_SECS);
    // Add 0..=20% bounded jitter to prevent synchronized retry storms.
    let jitter_pct = i64::from(Uuid::new_v4().as_bytes()[0] % 21);
    let jittered = base
        .saturating_add(base.saturating_mul(jitter_pct) / 100)
        .min(MAX_OUTBOX_BACKOFF_SECS);
    if let Some(ra) = retry_after {
        let ra_secs = i64::try_from(ra.as_secs())
            .unwrap_or(MAX_OUTBOX_BACKOFF_SECS)
            .clamp(1, MAX_OUTBOX_BACKOFF_SECS);
        jittered.max(ra_secs).min(MAX_OUTBOX_BACKOFF_SECS)
    } else {
        jittered
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeadOutboxEventView {
    pub id: OutboxEventId,
    pub topic: String,
    pub dedup_key: Option<String>,
    pub payload: Value,
    pub attempts: i32,
    pub last_error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub next_attempt_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct OutboxEventInput {
    pub topic: String,
    pub dedup_key: Option<String>,
    pub payload: Value,
}

#[derive(Debug, Default, Clone)]
pub struct OutboxBatchSummary {
    pub claimed: usize,
    pub coalesced: usize,
    pub sent: usize,
    pub retried: usize,
    pub dead_lettered: usize,
}

#[async_trait]
pub trait OutboxHandler: Send + Sync {
    async fn dispatch(&self, topic: &str, payload: &Value) -> Result<(), anyhow::Error>;

    async fn dispatch_with_cancel(
        &self,
        topic: &str,
        payload: &Value,
        cancel: &CancellationToken,
    ) -> Result<(), anyhow::Error> {
        if cancel.is_cancelled() {
            return Err(OutboxDispatchError::transient("Outbox dispatch cancelled", None).into());
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                Err(OutboxDispatchError::transient("Outbox dispatch cancelled", None).into())
            }
            res = self.dispatch(topic, payload) => res,
        }
    }
}

/// Default no-op handler logging outbox topic metadata without dumping raw payload contents.
pub struct LoggingOutboxHandler;

#[async_trait]
impl OutboxHandler for LoggingOutboxHandler {
    async fn dispatch(&self, topic: &str, _payload: &Value) -> Result<(), anyhow::Error> {
        tracing::debug!(topic = %topic, "outbox event dispatched");
        Ok(())
    }
}

/// Routes outbox events by topic name to registered `OutboxHandler` implementations.
#[derive(Default)]
pub struct RoutingOutboxHandler {
    handlers: HashMap<String, Arc<dyn OutboxHandler>>,
}

impl RoutingOutboxHandler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(mut self, topic: impl Into<String>, handler: Arc<dyn OutboxHandler>) -> Self {
        self.handlers.insert(topic.into(), handler);
        self
    }
}

#[async_trait]
impl OutboxHandler for RoutingOutboxHandler {
    async fn dispatch(&self, topic: &str, payload: &Value) -> Result<(), anyhow::Error> {
        if let Some(handler) = self.handlers.get(topic) {
            handler.dispatch(topic, payload).await
        } else {
            tracing::warn!(topic = %topic, "no outbox handler registered for topic");
            Ok(())
        }
    }

    async fn dispatch_with_cancel(
        &self,
        topic: &str,
        payload: &Value,
        cancel: &CancellationToken,
    ) -> Result<(), anyhow::Error> {
        if let Some(handler) = self.handlers.get(topic) {
            handler.dispatch_with_cancel(topic, payload, cancel).await
        } else {
            tracing::warn!(topic = %topic, "no outbox handler registered for topic");
            Ok(())
        }
    }
}
