//! Transactional outbox dispatcher, topic constants, lease management, and dead-letter replay.
//!
//! Owns reliable post-commit delivery of external side effects (`media_server.refresh_path`,
//! `notification.dispatch`, `cross_seed.webhook`) via `outbox_events`, including debounced
//! coalescing, per-`(topic, dedup_key)` ordered lanes dispatched concurrently with bounded
//! parallelism, lease renewal, secret-redacted retries, and dead-letter replay/dismissal.
//! Does *not* own the domain logic of individual consumers (`media_servers`, `notifications`,
//! `settings::cross_seed`); those plug in through [`OutboxHandler`].
//! Invariants: external HTTP dispatch never holds a DB write transaction; independent keys run
//! concurrently (`buffer_unordered(4)`) while rows sharing `(topic, dedup_key)` stay FIFO;
//! startup recovery runs once in `marquee-server` before spawning `spawn_loop`.

use std::collections::HashMap;
use std::fmt;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex};
use std::time::Duration as StdDuration;

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use futures::{FutureExt, StreamExt};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, DatabaseBackend,
    DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set,
    sea_query::{Expr, LockBehavior, LockType},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use tracing::Instrument;
use uuid::Uuid;

use marquee_db::{DbPools, entities::outbox_events};
use marquee_domain::{OutboxEventId, OutboxState};
use marquee_integrations::http::{is_ssrf_blocked_error, redact_secrets_in_text};
use marquee_integrations::resilience::ClassifiedHttpError;

use crate::error::CoreError;
use crate::runtime::AppRuntime;

pub const OUTBOX_TOPIC_MEDIA_SERVER_REFRESH: &str = "media_server.refresh_path";
pub const OUTBOX_TOPIC_NOTIFICATION_DISPATCH: &str = "notification.dispatch";
pub const OUTBOX_TOPIC_CROSS_SEED_WEBHOOK: &str = "cross_seed.webhook";

pub const MAX_OUTBOX_ATTEMPTS: i32 = 8;
pub const MEDIA_SERVER_REFRESH_DEBOUNCE_SECS: i64 = 15;
const OUTBOX_LEASE_SECS: i64 = 120;
const OUTBOX_LEASE_RENEW_SECS: u64 = 40;
const OUTBOX_BATCH_SIZE: u64 = 50;
const OUTBOX_CONCURRENCY: usize = 4;
const OUTBOX_RECOVERY_BATCH_SIZE: u64 = 500;
const MAX_OUTBOX_BACKOFF_SECS: i64 = 1800;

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

fn classify_outbox_error(err: &anyhow::Error) -> (bool, Option<StdDuration>) {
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

fn compute_retry_backoff_secs(attempt: i32, retry_after: Option<StdDuration>) -> i64 {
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

fn model_to_dead_view(row: outbox_events::Model) -> DeadOutboxEventView {
    DeadOutboxEventView {
        id: OutboxEventId::new(row.id),
        topic: row.topic,
        dedup_key: row.dedup_key,
        payload: serde_json::from_str(&row.payload_json).unwrap_or(Value::Null),
        attempts: row.attempts,
        last_error: row.last_error,
        created_at: row.created_at.with_timezone(&Utc),
        next_attempt_at: row.next_attempt_at.with_timezone(&Utc),
    }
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

/// Default no-op handler logging outbox deliveries until IntegrationService consumers attach.
pub struct LoggingOutboxHandler;

#[async_trait]
impl OutboxHandler for LoggingOutboxHandler {
    async fn dispatch(&self, topic: &str, payload: &Value) -> Result<(), anyhow::Error> {
        tracing::debug!(topic = %topic, payload = %payload, "outbox event dispatched");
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
            tracing::debug!(topic = %topic, "unhandled outbox topic; ignoring");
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
            tracing::debug!(topic = %topic, "unhandled outbox topic; ignoring");
            Ok(())
        }
    }
}

#[derive(Clone)]
pub struct OutboxDispatcher {
    db: DbPools,
}

impl OutboxDispatcher {
    pub fn new(db: DbPools) -> Self {
        Self { db }
    }

    pub async fn enqueue_in_tx(
        tx: &DatabaseTransaction,
        event: OutboxEventInput,
    ) -> Result<OutboxEventId, sea_orm::DbErr> {
        let now = Utc::now().fixed_offset();
        let payload_json = serde_json::to_string(&event.payload).unwrap_or_else(|_| "{}".to_string());
        let dedup_key = event
            .dedup_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        // Coalesce pending media-server refreshes with the same dedup_key in-place and slide
        // `created_at` so rapid multi-episode season imports trigger a single refresh.
        if event.topic == OUTBOX_TOPIC_MEDIA_SERVER_REFRESH
            && let Some(ref dk) = dedup_key
            && let Some(existing) = outbox_events::Entity::find()
                .filter(outbox_events::Column::Topic.eq(&event.topic))
                .filter(outbox_events::Column::DedupKey.eq(dk.as_str()))
                .filter(outbox_events::Column::State.eq(OutboxState::Pending.as_str()))
                .filter(outbox_events::Column::Attempts.eq(0))
                .order_by_desc(outbox_events::Column::Id)
                .one(tx)
                .await?
        {
            let existing_id = existing.id;
            let res = outbox_events::Entity::update_many()
                .col_expr(
                    outbox_events::Column::PayloadJson,
                    Expr::value(payload_json.clone()),
                )
                .col_expr(outbox_events::Column::CreatedAt, Expr::value(now))
                .filter(outbox_events::Column::Id.eq(existing_id))
                .filter(outbox_events::Column::State.eq(OutboxState::Pending.as_str()))
                .filter(outbox_events::Column::Attempts.eq(0))
                .exec(tx)
                .await?;
            if res.rows_affected > 0 {
                return Ok(OutboxEventId::new(existing_id));
            }
        }

        let row = outbox_events::ActiveModel {
            topic: Set(event.topic),
            dedup_key: Set(dedup_key),
            payload_json: Set(payload_json),
            state: Set(OutboxState::Pending.as_str().to_string()),
            attempts: Set(0),
            next_attempt_at: Set(now),
            leased_until: Set(None),
            last_error: Set(None),
            created_at: Set(now),
            ..Default::default()
        }
        .insert(tx)
        .await?;
        Ok(OutboxEventId::new(row.id))
    }

    /// Enqueue an outbox event with a sliding debounce window (`debounce_secs`).
    /// If a `pending` row with the same `(topic, dedup_key)` already exists, updates its payload
    /// and slides `next_attempt_at = now + debounce_secs` in-place instead of inserting duplicates.
    pub async fn enqueue_in_tx_debounced(
        tx: &DatabaseTransaction,
        event: OutboxEventInput,
        debounce_secs: i64,
    ) -> Result<OutboxEventId, sea_orm::DbErr> {
        let now_utc = Utc::now();
        let now = now_utc.fixed_offset();
        let next_attempt_at = (now_utc + Duration::seconds(debounce_secs.max(0))).fixed_offset();
        let payload_json = serde_json::to_string(&event.payload).unwrap_or_else(|_| "{}".to_string());
        let dedup_key = event
            .dedup_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        if let Some(ref dk) = dedup_key
            && let Some(existing) = outbox_events::Entity::find()
                .filter(outbox_events::Column::Topic.eq(&event.topic))
                .filter(outbox_events::Column::DedupKey.eq(dk.as_str()))
                .filter(outbox_events::Column::State.eq(OutboxState::Pending.as_str()))
                .order_by_desc(outbox_events::Column::Id)
                .one(tx)
                .await?
        {
            let existing_id = existing.id;
            let res = outbox_events::Entity::update_many()
                .col_expr(
                    outbox_events::Column::PayloadJson,
                    Expr::value(payload_json.clone()),
                )
                .col_expr(
                    outbox_events::Column::NextAttemptAt,
                    Expr::value(next_attempt_at),
                )
                .col_expr(outbox_events::Column::CreatedAt, Expr::value(now))
                .filter(outbox_events::Column::Id.eq(existing_id))
                .filter(outbox_events::Column::State.eq(OutboxState::Pending.as_str()))
                .exec(tx)
                .await?;
            if res.rows_affected > 0 {
                return Ok(OutboxEventId::new(existing_id));
            }
        }

        let row = outbox_events::ActiveModel {
            topic: Set(event.topic),
            dedup_key: Set(dedup_key),
            payload_json: Set(payload_json),
            state: Set(OutboxState::Pending.as_str().to_string()),
            attempts: Set(0),
            next_attempt_at: Set(next_attempt_at),
            leased_until: Set(None),
            last_error: Set(None),
            created_at: Set(now),
            ..Default::default()
        }
        .insert(tx)
        .await?;
        Ok(OutboxEventId::new(row.id))
    }

    /// List dead-lettered outbox events (read-only; newest first).
    pub async fn list_dead_events(&self, limit: u64) -> Result<Vec<DeadOutboxEventView>, CoreError> {
        let bounded = limit.clamp(1, 500);
        let rows = outbox_events::Entity::find()
            .filter(outbox_events::Column::State.eq(OutboxState::Dead.as_str()))
            .order_by_desc(outbox_events::Column::Id)
            .limit(bounded)
            .all(self.db.read().conn())
            .await?;
        Ok(rows.into_iter().map(model_to_dead_view).collect())
    }

    /// Replay a dead-lettered outbox event by resetting it to `pending` with `attempts = 0`.
    pub async fn replay_dead_event(
        &self,
        id: OutboxEventId,
    ) -> Result<DeadOutboxEventView, CoreError> {
        let now = Utc::now().fixed_offset();
        let row = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let Some(existing) = outbox_events::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Outbox event {} not found",
                            id.as_i64()
                        )));
                    };
                    if existing.state != OutboxState::Dead.as_str() {
                        return Err(CoreError::validation(
                            "Only dead-lettered outbox events can be replayed",
                            Some("id"),
                        ));
                    }
                    let mut active: outbox_events::ActiveModel = existing.into();
                    active.state = Set(OutboxState::Pending.as_str().to_string());
                    active.attempts = Set(0);
                    active.next_attempt_at = Set(now);
                    active.leased_until = Set(None);
                    active.last_error = Set(None);
                    let updated = active.update(tx).await?;
                    Ok::<_, CoreError>(updated)
                })
            })
            .await?;
        Ok(model_to_dead_view(row))
    }

    /// Permanently dismiss (delete) a dead-lettered outbox event.
    pub async fn dismiss_dead_event(&self, id: OutboxEventId) -> Result<(), CoreError> {
        self.db
            .write_tx(|tx| {
                Box::pin(async move {
                    let Some(existing) = outbox_events::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Outbox event {} not found",
                            id.as_i64()
                        )));
                    };
                    if existing.state != OutboxState::Dead.as_str() {
                        return Err(CoreError::validation(
                            "Only dead-lettered outbox events can be dismissed",
                            Some("id"),
                        ));
                    }
                    outbox_events::Entity::delete_by_id(id.as_i64())
                        .exec(tx)
                        .await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await
    }

    /// Unconditionally reclaim ALL `processing` outbox rows on single-instance server startup
    /// (since no prior process can legitimately still hold an in-flight lease).
    pub async fn recover_all_in_flight_on_startup(&self) -> Result<u64, CoreError> {
        let mut total = 0u64;
        loop {
            let recovered = self.recover_processing_batch(false).await?;
            total += recovered;
            if recovered < OUTBOX_RECOVERY_BATCH_SIZE {
                break;
            }
        }
        if total > 0 {
            tracing::warn!(
                recovered = total,
                "reclaimed in-flight outbox events on startup"
            );
        }
        Ok(total)
    }

    /// Recover outbox rows left stuck in `processing` with expired/missing leases
    /// (for instance after a crash, panic, or mid-batch DB error).
    pub async fn recover_stale_processing(&self) -> Result<u64, CoreError> {
        let recovered = self.recover_processing_batch(true).await?;
        if recovered > 0 {
            tracing::warn!(recovered, "recovered stale outbox events from processing state");
        }
        Ok(recovered)
    }

    async fn recover_processing_batch(&self, only_expired: bool) -> Result<u64, CoreError> {
        let now = Utc::now();
        let now_fixed = now.fixed_offset();
        let reason = if only_expired {
            "Recovered after stale processing lease"
        } else {
            "Recovered in-flight outbox event on server startup"
        };
        self.db
            .write_tx(|tx| {
                Box::pin(async move {
                    let mut q = outbox_events::Entity::find()
                        .filter(outbox_events::Column::State.eq(OutboxState::Processing.as_str()));
                    if only_expired {
                        q = q.filter(
                            Condition::any()
                                .add(outbox_events::Column::LeasedUntil.is_null())
                                .add(outbox_events::Column::LeasedUntil.lte(now_fixed)),
                        );
                    }
                    q = q
                        .order_by_asc(outbox_events::Column::Id)
                        .limit(OUTBOX_RECOVERY_BATCH_SIZE);
                    if tx.get_database_backend() == DatabaseBackend::Postgres {
                        q = q.lock_with_behavior(LockType::Update, LockBehavior::SkipLocked);
                    }
                    let expired = q.all(tx).await?;

                    let mut count = 0u64;
                    for row in expired {
                        let next_attempts = row.attempts.saturating_add(1);
                        let is_dead = next_attempts >= MAX_OUTBOX_ATTEMPTS;
                        let mut upd = outbox_events::Entity::update_many()
                            .col_expr(outbox_events::Column::Attempts, Expr::value(next_attempts))
                            .col_expr(
                                outbox_events::Column::LeasedUntil,
                                Expr::value(Option::<chrono::DateTime<chrono::FixedOffset>>::None),
                            )
                            .col_expr(
                                outbox_events::Column::LastError,
                                Expr::value(Some(reason.to_string())),
                            );
                        if is_dead {
                            upd = upd.col_expr(
                                outbox_events::Column::State,
                                Expr::value(OutboxState::Dead.as_str()),
                            );
                        } else {
                            upd = upd
                                .col_expr(
                                    outbox_events::Column::State,
                                    Expr::value(OutboxState::Pending.as_str()),
                                )
                                .col_expr(
                                    outbox_events::Column::NextAttemptAt,
                                    Expr::value(now_fixed),
                                );
                        }

                        let mut q_upd = upd
                            .filter(outbox_events::Column::Id.eq(row.id))
                            .filter(
                                outbox_events::Column::State.eq(OutboxState::Processing.as_str()),
                            )
                            .filter(outbox_events::Column::Attempts.eq(row.attempts));
                        if only_expired {
                            q_upd = match row.leased_until {
                                Some(lu) => q_upd.filter(outbox_events::Column::LeasedUntil.eq(lu)),
                                None => q_upd.filter(outbox_events::Column::LeasedUntil.is_null()),
                            };
                        }
                        let res = q_upd.exec(tx).await?;
                        if res.rows_affected > 0 {
                            count += 1;
                        }
                    }
                    Ok::<u64, CoreError>(count)
                })
            })
            .await
    }

    pub async fn process_batch(
        &self,
        handler: &dyn OutboxHandler,
    ) -> Result<OutboxBatchSummary, CoreError> {
        self.process_batch_internal(handler, None, false).await
    }

    pub async fn process_batch_with_shutdown(
        &self,
        handler: &dyn OutboxHandler,
        shutdown: Option<&CancellationToken>,
    ) -> Result<OutboxBatchSummary, CoreError> {
        self.process_batch_internal(handler, shutdown, false).await
    }

    async fn process_batch_internal(
        &self,
        handler: &dyn OutboxHandler,
        shutdown: Option<&CancellationToken>,
        debounce_media_server: bool,
    ) -> Result<OutboxBatchSummary, CoreError> {
        let now = Utc::now();
        let now_fixed = now.fixed_offset();
        let lease_until = (now + Duration::seconds(OUTBOX_LEASE_SECS)).fixed_offset();
        let media_debounce_cutoff =
            (now - Duration::seconds(MEDIA_SERVER_REFRESH_DEBOUNCE_SECS)).fixed_offset();

        let (to_dispatch, coalesced_count) = self
            .db
            .write_tx_retry(|tx| {
                Box::pin(async move {
                    let mut q = outbox_events::Entity::find()
                        .filter(outbox_events::Column::State.eq(OutboxState::Pending.as_str()))
                        .filter(outbox_events::Column::NextAttemptAt.lte(now_fixed))
                        .order_by_asc(outbox_events::Column::Id)
                        .limit(OUTBOX_BATCH_SIZE);
                    if tx.get_database_backend() == DatabaseBackend::Postgres {
                        q = q.lock_with_behavior(LockType::Update, LockBehavior::SkipLocked);
                    }
                    let mut due = q.all(tx).await?;

                    // In background loop mode, hold fresh deduped media-server refresh events for
                    // MEDIA_SERVER_REFRESH_DEBOUNCE_SECS so rapid multi-episode season imports
                    // coalesce into a single media-server scan.
                    if debounce_media_server {
                        due.retain(|row| {
                            !(row.topic == OUTBOX_TOPIC_MEDIA_SERVER_REFRESH
                                && row.attempts == 0
                                && row.dedup_key.as_deref().is_some_and(|s| !s.is_empty())
                                && row.created_at > media_debounce_cutoff
                                && row.next_attempt_at <= row.created_at)
                        });
                    }

                    if due.is_empty() {
                        return Ok::<(Vec<outbox_events::Model>, usize), CoreError>((
                            Vec::new(),
                            0,
                        ));
                    }

                    // Coalesce duplicate `(topic, dedup_key)` entries in the same batch so only the latest runs.
                    let mut latest_by_key: HashMap<(String, String), i64> = HashMap::new();
                    for row in &due {
                        if let Some(dk) = row.dedup_key.as_deref().filter(|s| !s.is_empty()) {
                            latest_by_key.insert((row.topic.clone(), dk.to_string()), row.id);
                        }
                    }

                    let mut superseded_ids = Vec::new();
                    let mut claimed_candidates = Vec::new();
                    for row in due {
                        let is_superseded = row
                            .dedup_key
                            .as_deref()
                            .filter(|s| !s.is_empty())
                            .and_then(|dk| latest_by_key.get(&(row.topic.clone(), dk.to_string())))
                            .is_some_and(|latest_id| *latest_id != row.id);

                        if is_superseded {
                            superseded_ids.push(row.id);
                        } else {
                            claimed_candidates.push(row);
                        }
                    }

                    let mut coalesced = 0usize;
                    if !superseded_ids.is_empty() {
                        let res = outbox_events::Entity::update_many()
                            .col_expr(
                                outbox_events::Column::State,
                                Expr::value(OutboxState::Sent.as_str()),
                            )
                            .col_expr(
                                outbox_events::Column::LeasedUntil,
                                Expr::value(Option::<chrono::DateTime<chrono::FixedOffset>>::None),
                            )
                            .filter(outbox_events::Column::Id.is_in(superseded_ids))
                            .filter(outbox_events::Column::State.eq(OutboxState::Pending.as_str()))
                            .exec(tx)
                            .await?;
                        coalesced = res.rows_affected as usize;
                    }

                    let mut dispatch_rows = Vec::with_capacity(claimed_candidates.len());
                    if !claimed_candidates.is_empty() {
                        let claimed_ids: Vec<i64> =
                            claimed_candidates.iter().map(|r| r.id).collect();
                        let res = outbox_events::Entity::update_many()
                            .col_expr(
                                outbox_events::Column::State,
                                Expr::value(OutboxState::Processing.as_str()),
                            )
                            .col_expr(
                                outbox_events::Column::LeasedUntil,
                                Expr::value(Some(lease_until)),
                            )
                            .filter(outbox_events::Column::Id.is_in(claimed_ids))
                            .filter(outbox_events::Column::State.eq(OutboxState::Pending.as_str()))
                            .exec(tx)
                            .await?;
                        if res.rows_affected as usize == claimed_candidates.len() {
                            for mut claimed in claimed_candidates {
                                claimed.state = OutboxState::Processing.as_str().to_string();
                                claimed.leased_until = Some(lease_until);
                                dispatch_rows.push(claimed);
                            }
                        } else {
                            // Defensive fallback if another writer modified a subset concurrently:
                            // re-read only the rows that carry our exact lease timestamp.
                            let claimed_ids_recheck: Vec<i64> =
                                claimed_candidates.iter().map(|r| r.id).collect();
                            dispatch_rows = outbox_events::Entity::find()
                                .filter(outbox_events::Column::Id.is_in(claimed_ids_recheck))
                                .filter(
                                    outbox_events::Column::State
                                        .eq(OutboxState::Processing.as_str()),
                                )
                                .filter(outbox_events::Column::LeasedUntil.eq(lease_until))
                                .order_by_asc(outbox_events::Column::Id)
                                .all(tx)
                                .await?;
                        }
                    }

                    Ok((dispatch_rows, coalesced))
                })
            })
            .await?;

        let mut summary = OutboxBatchSummary {
            claimed: to_dispatch.len(),
            coalesced: coalesced_count,
            ..Default::default()
        };

        // Partition claimed rows into ordered lanes by `(topic, dedup_key)` when dedup_key is
        // present, or an independent single-row lane when absent. Distinct lanes execute
        // concurrently (`buffer_unordered(OUTBOX_CONCURRENCY)`) so one slow destination cannot
        // head-of-line block unrelated topics/targets while same-key rows preserve FIFO order.
        let mut lane_index: HashMap<(String, String), usize> = HashMap::new();
        let mut lanes: Vec<Vec<outbox_events::Model>> = Vec::with_capacity(to_dispatch.len());
        for row in to_dispatch {
            if let Some(dk) = row.dedup_key.as_deref().filter(|s| !s.is_empty()) {
                let key = (row.topic.clone(), dk.to_string());
                if let Some(&idx) = lane_index.get(&key) {
                    lanes[idx].push(row);
                } else {
                    lane_index.insert(key, lanes.len());
                    lanes.push(vec![row]);
                }
            } else {
                lanes.push(vec![row]);
            }
        }

        let lane_outcomes: Vec<(usize, usize, usize)> = futures::stream::iter(lanes)
            .map(|lane| self.dispatch_lane(lane, lease_until, handler, shutdown))
            .buffer_unordered(OUTBOX_CONCURRENCY)
            .collect()
            .await;

        for (sent, retried, dead_lettered) in lane_outcomes {
            summary.sent += sent;
            summary.retried += retried;
            summary.dead_lettered += dead_lettered;
        }

        Ok(summary)
    }

    async fn dispatch_lane(
        &self,
        lane: Vec<outbox_events::Model>,
        initial_lease_until: chrono::DateTime<chrono::FixedOffset>,
        handler: &dyn OutboxHandler,
        shutdown: Option<&CancellationToken>,
    ) -> (usize, usize, usize) {
        let mut sent = 0usize;
        let mut retried = 0usize;
        let mut dead_lettered = 0usize;
        let mut current_lease_until = initial_lease_until;

        for (idx, row) in lane.iter().enumerate() {
            if shutdown.is_some_and(CancellationToken::is_cancelled) {
                let remaining_ids: Vec<i64> = lane[idx..].iter().map(|r| r.id).collect();
                let lease_filter = current_lease_until;
                if let Err(err) = self
                    .db
                    .write_tx_retry(|tx| {
                        let remaining_ids = remaining_ids.clone();
                        Box::pin(async move {
                            outbox_events::Entity::update_many()
                                .col_expr(
                                    outbox_events::Column::State,
                                    Expr::value(OutboxState::Pending.as_str()),
                                )
                                .col_expr(
                                    outbox_events::Column::LeasedUntil,
                                    Expr::value(
                                        Option::<chrono::DateTime<chrono::FixedOffset>>::None,
                                    ),
                                )
                                .filter(outbox_events::Column::Id.is_in(remaining_ids))
                                .filter(
                                    outbox_events::Column::State.eq(OutboxState::Processing.as_str()),
                                )
                                .filter(outbox_events::Column::LeasedUntil.eq(lease_filter))
                                .exec(tx)
                                .await?;
                            Ok::<(), CoreError>(())
                        })
                    })
                    .await
                {
                    tracing::warn!(
                        error = %err,
                        "Failed to release remaining outbox leases on shutdown"
                    );
                }
                break;
            }

            let row_id = row.id;
            let expected_attempts = row.attempts;
            let next_attempts = row.attempts.saturating_add(1);
            let span = tracing::info_span!(
                "outbox_dispatch",
                outbox_id = row_id,
                topic = %row.topic,
                attempt = next_attempts,
            );

            // Background lease renewal while this row dispatches so slow upstreams do not
            // lose their processing lease mid-request.
            let dispatch_cancel = shutdown
                .map(CancellationToken::child_token)
                .unwrap_or_default();
            let renew_stop = CancellationToken::new();
            let lease_tracker = Arc::new(Mutex::new(current_lease_until));
            let lease_lost = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let remaining_ids_for_renew: Vec<i64> = lane[idx..].iter().map(|r| r.id).collect();
            let renew_db = self.db.clone();
            let renew_stop_clone = renew_stop.clone();
            let renew_cancel = dispatch_cancel.clone();
            let renew_tracker = Arc::clone(&lease_tracker);
            let renew_lost = Arc::clone(&lease_lost);
            let renew_handle = tokio::spawn(async move {
                let mut tick =
                    tokio::time::interval(StdDuration::from_secs(OUTBOX_LEASE_RENEW_SECS));
                tick.tick().await;
                loop {
                    tokio::select! {
                        _ = renew_stop_clone.cancelled() => break,
                        _ = tick.tick() => {
                            let old_lease = *renew_tracker.lock().unwrap_or_else(|e| e.into_inner());
                            let extended = (Utc::now() + Duration::seconds(OUTBOX_LEASE_SECS)).fixed_offset();
                            let ids = remaining_ids_for_renew.clone();
                            match renew_db.write_tx_retry(|tx| {
                                let ids = ids.clone();
                                Box::pin(async move {
                                    let res = outbox_events::Entity::update_many()
                                        .col_expr(
                                            outbox_events::Column::LeasedUntil,
                                            Expr::value(Some(extended)),
                                        )
                                        .filter(outbox_events::Column::Id.is_in(ids))
                                        .filter(
                                            outbox_events::Column::State.eq(OutboxState::Processing.as_str()),
                                        )
                                        .filter(outbox_events::Column::LeasedUntil.eq(old_lease))
                                        .exec(tx)
                                        .await?;
                                    Ok::<u64, CoreError>(res.rows_affected)
                                })
                            }).await {
                                Ok(n) if n > 0 => {
                                    *renew_tracker.lock().unwrap_or_else(|e| e.into_inner()) = extended;
                                }
                                Ok(_) => {
                                    tracing::warn!(
                                        outbox_id = row_id,
                                        "outbox lease lost during background renewal; cancelling dispatch"
                                    );
                                    renew_lost.store(true, std::sync::atomic::Ordering::SeqCst);
                                    renew_cancel.cancel();
                                    break;
                                }
                                Err(err) => {
                                    tracing::warn!(
                                        outbox_id = row_id,
                                        error = %err,
                                        "outbox background lease renewal failed"
                                    );
                                }
                            }
                        }
                    }
                }
            });

            let payload: Value = serde_json::from_str(&row.payload_json).unwrap_or(Value::Null);
            let res = match AssertUnwindSafe(
                handler
                    .dispatch_with_cancel(&row.topic, &payload, &dispatch_cancel)
                    .instrument(span.clone()),
            )
            .catch_unwind()
            .await
            {
                Ok(r) => r,
                Err(_) => Err(anyhow::anyhow!("outbox handler panicked")),
            };

            renew_stop.cancel();
            let _ = renew_handle.await;
            current_lease_until = *lease_tracker.lock().unwrap_or_else(|e| e.into_inner());
            let expected_lease = current_lease_until;

            if lease_lost.load(std::sync::atomic::Ordering::SeqCst) {
                break;
            }

            match res {
                Ok(()) => {
                    let update_res = self
                        .db
                        .write_tx_retry(|tx| {
                            Box::pin(async move {
                                let res = outbox_events::Entity::update_many()
                                    .col_expr(
                                        outbox_events::Column::State,
                                        Expr::value(OutboxState::Sent.as_str()),
                                    )
                                    .col_expr(
                                        outbox_events::Column::Attempts,
                                        Expr::value(next_attempts),
                                    )
                                    .col_expr(
                                        outbox_events::Column::LeasedUntil,
                                        Expr::value(
                                            Option::<chrono::DateTime<chrono::FixedOffset>>::None,
                                        ),
                                    )
                                    .col_expr(
                                        outbox_events::Column::LastError,
                                        Expr::value(Option::<String>::None),
                                    )
                                    .filter(outbox_events::Column::Id.eq(row_id))
                                    .filter(
                                        outbox_events::Column::State
                                            .eq(OutboxState::Processing.as_str()),
                                    )
                                    .filter(outbox_events::Column::Attempts.eq(expected_attempts))
                                    .filter(outbox_events::Column::LeasedUntil.eq(expected_lease))
                                    .exec(tx)
                                    .await?;
                                Ok::<u64, CoreError>(res.rows_affected)
                            })
                        })
                        .await;
                    match update_res {
                        Ok(n) if n > 0 => sent += 1,
                        Ok(_) => {
                            tracing::warn!(outbox_id = row_id, "outbox lease lost before marking sent");
                        }
                        Err(db_err) => {
                            tracing::error!(outbox_id = row_id, error = ?db_err, "failed to mark outbox event sent");
                        }
                    }
                }
                Err(err) => {
                    if !lease_lost.load(std::sync::atomic::Ordering::Acquire)
                        && shutdown.is_some_and(CancellationToken::is_cancelled)
                    {
                        let release_now = Utc::now().fixed_offset();
                        let _ = self
                            .db
                            .write_tx_retry(|tx| {
                                Box::pin(async move {
                                    let _ = outbox_events::Entity::update_many()
                                        .col_expr(
                                            outbox_events::Column::State,
                                            Expr::value(OutboxState::Pending.as_str()),
                                        )
                                        .col_expr(
                                            outbox_events::Column::LeasedUntil,
                                            Expr::value(
                                                Option::<chrono::DateTime<chrono::FixedOffset>>::None,
                                            ),
                                        )
                                        .col_expr(
                                            outbox_events::Column::NextAttemptAt,
                                            Expr::value(release_now),
                                        )
                                        .filter(outbox_events::Column::Id.eq(row_id))
                                        .filter(
                                            outbox_events::Column::State
                                                .eq(OutboxState::Processing.as_str()),
                                        )
                                        .filter(
                                            outbox_events::Column::Attempts.eq(expected_attempts),
                                        )
                                        .filter(
                                            outbox_events::Column::LeasedUntil.eq(expected_lease),
                                        )
                                        .exec(tx)
                                        .await?;
                                    Ok::<(), CoreError>(())
                                })
                            })
                            .await;
                        span.in_scope(|| {
                            tracing::debug!(
                                "outbox event released cleanly due to graceful shutdown"
                            );
                        });
                        continue;
                    }
                    let (is_permanent, retry_after) = classify_outbox_error(&err);
                    let is_dead = is_permanent || next_attempts >= MAX_OUTBOX_ATTEMPTS;
                    let err_str = redact_secrets_in_text(&err.to_string());
                    let backoff_secs = compute_retry_backoff_secs(next_attempts, retry_after);
                    let next_attempt_at = (Utc::now() + Duration::seconds(backoff_secs)).fixed_offset();

                    span.in_scope(|| {
                        if is_permanent {
                            tracing::error!(
                                error = %err_str,
                                "outbox event dead-lettered immediately due to permanent error"
                            );
                        } else if is_dead {
                            tracing::error!(
                                error = %err_str,
                                max_attempts = MAX_OUTBOX_ATTEMPTS,
                                "outbox event dead-lettered after exhausting retries"
                            );
                        } else {
                            tracing::warn!(
                                error = %err_str,
                                backoff_secs,
                                "outbox event dispatch failed; scheduling retry"
                            );
                        }
                    });

                    let update_res = self
                        .db
                        .write_tx_retry(|tx| {
                            let err_msg = err_str.clone();
                            Box::pin(async move {
                                let new_state = if is_dead {
                                    OutboxState::Dead.as_str()
                                } else {
                                    OutboxState::Pending.as_str()
                                };
                                let mut q = outbox_events::Entity::update_many()
                                    .col_expr(outbox_events::Column::State, Expr::value(new_state))
                                    .col_expr(
                                        outbox_events::Column::Attempts,
                                        Expr::value(next_attempts),
                                    )
                                    .col_expr(
                                        outbox_events::Column::LeasedUntil,
                                        Expr::value(
                                            Option::<chrono::DateTime<chrono::FixedOffset>>::None,
                                        ),
                                    )
                                    .col_expr(
                                        outbox_events::Column::LastError,
                                        Expr::value(Some(err_msg)),
                                    );
                                if !is_dead {
                                    q = q.col_expr(
                                        outbox_events::Column::NextAttemptAt,
                                        Expr::value(next_attempt_at),
                                    );
                                }
                                let res = q
                                    .filter(outbox_events::Column::Id.eq(row_id))
                                    .filter(
                                        outbox_events::Column::State
                                            .eq(OutboxState::Processing.as_str()),
                                    )
                                    .filter(outbox_events::Column::Attempts.eq(expected_attempts))
                                    .filter(outbox_events::Column::LeasedUntil.eq(expected_lease))
                                    .exec(tx)
                                    .await?;
                                Ok::<u64, CoreError>(res.rows_affected)
                            })
                        })
                        .await;
                    match update_res {
                        Ok(n) if n > 0 => {
                            if is_dead {
                                dead_lettered += 1;
                            } else {
                                retried += 1;
                            }
                        }
                        Ok(_) => {
                            tracing::warn!(outbox_id = row_id, "outbox lease lost before updating retry state");
                        }
                        Err(db_err) => {
                            tracing::error!(outbox_id = row_id, error = ?db_err, "failed to update failed outbox event");
                        }
                    }
                }
            }
        }

        (sent, retried, dead_lettered)
    }

    pub fn spawn_loop(runtime: Arc<AppRuntime>, handler: Arc<dyn OutboxHandler>) {
        let rt = runtime.clone();
        runtime.tasks.spawn(async move {
            // Startup in-flight recovery runs once synchronously in `marquee-server::main` before
            // spawning this loop; here we only run periodic stale-lease recovery.
            let mut ticker = tokio::time::interval(StdDuration::from_secs(2));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut reaper_tick = tokio::time::interval(StdDuration::from_secs(60));
            reaper_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = rt.shutdown.cancelled() => break,
                    _ = reaper_tick.tick() => {
                        if let Err(err) = rt.outbox.recover_stale_processing().await {
                            tracing::warn!(error = ?err, "periodic outbox stale-lease recovery failed");
                        }
                    }
                    _ = ticker.tick() => {
                        loop {
                            if rt.shutdown.is_cancelled() {
                                break;
                            }
                            match rt
                                .outbox
                                .process_batch_internal(handler.as_ref(), Some(&rt.shutdown), true)
                                .await
                            {
                                Ok(summary)
                                    if summary.claimed + summary.coalesced
                                        >= OUTBOX_BATCH_SIZE as usize =>
                                {
                                    tokio::task::yield_now().await;
                                }
                                Ok(_) => break,
                                Err(err) => {
                                    tracing::warn!(error = ?err, "outbox dispatch batch failed");
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    struct PermanentFailHandler;
    #[async_trait]
    impl OutboxHandler for PermanentFailHandler {
        async fn dispatch(&self, _topic: &str, _payload: &Value) -> Result<(), anyhow::Error> {
            Err(OutboxDispatchError::permanent("HTTP 401 Unauthorized").into())
        }
    }

    struct TransientRetryAfterHandler(StdDuration);
    #[async_trait]
    impl OutboxHandler for TransientRetryAfterHandler {
        async fn dispatch(&self, _topic: &str, _payload: &Value) -> Result<(), anyhow::Error> {
            Err(OutboxDispatchError::transient("HTTP 429 Too Many Requests", Some(self.0)).into())
        }
    }

    async fn temp_outbox() -> (TempDir, DbPools, OutboxDispatcher) {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("outbox_unit.sqlite");
        let url = format!("sqlite://{}?mode=rwc", db_path.display());
        let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
        let dispatcher = OutboxDispatcher::new(pools.clone());
        (dir, pools, dispatcher)
    }

    #[tokio::test]
    async fn permanent_error_dead_letters_immediately_and_supports_replay_and_dismiss() {
        let (_dir, db, dispatcher) = temp_outbox().await;

        let id = db
            .write_tx(|tx| {
                Box::pin(async move {
                    OutboxDispatcher::enqueue_in_tx(
                        tx,
                        OutboxEventInput {
                            topic: "test.topic".to_string(),
                            dedup_key: None,
                            payload: json!({ "k": "v" }),
                        },
                    )
                    .await
                })
            })
            .await
            .unwrap();

        let summary = dispatcher.process_batch(&PermanentFailHandler).await.unwrap();
        assert_eq!(summary.dead_lettered, 1);
        assert_eq!(summary.retried, 0);

        let dead = dispatcher.list_dead_events(50).await.unwrap();
        assert_eq!(dead.len(), 1);
        assert_eq!(dead[0].id, id);
        assert_eq!(dead[0].attempts, 1);

        // Replay resets to pending with attempts = 0.
        let replayed = dispatcher.replay_dead_event(id).await.unwrap();
        assert_eq!(replayed.attempts, 0);
        assert!(dispatcher.list_dead_events(50).await.unwrap().is_empty());

        // Fail permanently again, then dismiss.
        let summary2 = dispatcher.process_batch(&PermanentFailHandler).await.unwrap();
        assert_eq!(summary2.dead_lettered, 1);
        dispatcher.dismiss_dead_event(id).await.unwrap();
        assert!(dispatcher.list_dead_events(50).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn transient_error_honors_retry_after_and_debounced_enqueue_coalesces() {
        let (_dir, db, dispatcher) = temp_outbox().await;

        // 1. Sliding debounce coalesces repeated media server refreshes into 1 row.
        let id1 = db
            .write_tx(|tx| {
                Box::pin(async move {
                    OutboxDispatcher::enqueue_in_tx_debounced(
                        tx,
                        OutboxEventInput {
                            topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                            dedup_key: Some("refresh:season1".to_string()),
                            payload: json!({ "episode": 1 }),
                        },
                        MEDIA_SERVER_REFRESH_DEBOUNCE_SECS,
                    )
                    .await
                })
            })
            .await
            .unwrap();
        let id2 = db
            .write_tx(|tx| {
                Box::pin(async move {
                    OutboxDispatcher::enqueue_in_tx_debounced(
                        tx,
                        OutboxEventInput {
                            topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                            dedup_key: Some("refresh:season1".to_string()),
                            payload: json!({ "episode": 24 }),
                        },
                        MEDIA_SERVER_REFRESH_DEBOUNCE_SECS,
                    )
                    .await
                })
            })
            .await
            .unwrap();
        assert_eq!(id1, id2, "debounced enqueue must coalesce into one row");
        // Not due yet because debounce is 15s in the future.
        let early = dispatcher.process_batch(&LoggingOutboxHandler).await.unwrap();
        assert_eq!(early.claimed, 0);

        // 2. Transient error with Retry-After schedules at least Retry-After seconds out.
        let rate_id = db
            .write_tx(|tx| {
                Box::pin(async move {
                    OutboxDispatcher::enqueue_in_tx(
                        tx,
                        OutboxEventInput {
                            topic: "test.rate".to_string(),
                            dedup_key: None,
                            payload: json!({}),
                        },
                    )
                    .await
                })
            })
            .await
            .unwrap();
        let before = Utc::now();
        let s = dispatcher
            .process_batch(&TransientRetryAfterHandler(StdDuration::from_secs(120)))
            .await
            .unwrap();
        assert_eq!(s.retried, 1);
        assert_eq!(s.dead_lettered, 0);
        let row = outbox_events::Entity::find_by_id(rate_id.as_i64())
            .one(db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.state, OutboxState::Pending.as_str());
        assert!(
            row.next_attempt_at.with_timezone(&Utc) >= before + Duration::seconds(115),
            "next_attempt_at must honor Retry-After"
        );
    }

    #[tokio::test]
    async fn startup_recovery_reclaims_unexpired_processing_rows() {
        let (_dir, db, dispatcher) = temp_outbox().await;
        let future_lease = (Utc::now() + Duration::minutes(10)).fixed_offset();
        let now = Utc::now().fixed_offset();

        let id = db
            .write_tx(|tx| {
                Box::pin(async move {
                    let row = outbox_events::ActiveModel {
                        topic: Set("test.startup".to_string()),
                        dedup_key: Set(None),
                        payload_json: Set("{}".to_string()),
                        state: Set(OutboxState::Processing.as_str().to_string()),
                        attempts: Set(0),
                        next_attempt_at: Set(now),
                        leased_until: Set(Some(future_lease)),
                        last_error: Set(None),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    Ok::<i64, sea_orm::DbErr>(row.id)
                })
            })
            .await
            .unwrap();

        // Stale recovery does NOT reclaim unexpired lease.
        assert_eq!(dispatcher.recover_stale_processing().await.unwrap(), 0);
        // Unconditional startup recovery DOES reclaim it immediately.
        assert_eq!(dispatcher.recover_all_in_flight_on_startup().await.unwrap(), 1);
        let row = outbox_events::Entity::find_by_id(id)
            .one(db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.state, OutboxState::Pending.as_str());
        assert!(row.leased_until.is_none());
    }

    #[tokio::test]
    async fn independent_outbox_events_dispatch_concurrently_without_head_of_line_blocking() {
        let (_dir, db, dispatcher) = temp_outbox().await;

        db.write_tx(|tx| {
            Box::pin(async move {
                OutboxDispatcher::enqueue_in_tx(
                    tx,
                    OutboxEventInput {
                        topic: "test.topic.a".to_string(),
                        dedup_key: Some("dest-a".to_string()),
                        payload: json!({ "n": 1 }),
                    },
                )
                .await?;
                OutboxDispatcher::enqueue_in_tx(
                    tx,
                    OutboxEventInput {
                        topic: "test.topic.b".to_string(),
                        dedup_key: Some("dest-b".to_string()),
                        payload: json!({ "n": 2 }),
                    },
                )
                .await?;
                Ok::<(), sea_orm::DbErr>(())
            })
        })
        .await
        .unwrap();

        // A 2-party barrier inside dispatch only resolves if both lanes execute concurrently.
        struct BarrierHandler(Arc<tokio::sync::Barrier>);
        #[async_trait]
        impl OutboxHandler for BarrierHandler {
            async fn dispatch(&self, _topic: &str, _payload: &Value) -> Result<(), anyhow::Error> {
                self.0.wait().await;
                Ok(())
            }
        }

        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let summary = tokio::time::timeout(
            StdDuration::from_secs(3),
            dispatcher.process_batch(&BarrierHandler(barrier)),
        )
        .await
        .expect("independent outbox lanes must dispatch concurrently")
        .unwrap();
        assert_eq!(summary.claimed, 2);
        assert_eq!(summary.sent, 2);
    }
}
