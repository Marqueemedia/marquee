use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::{Duration as StdDuration, Instant};

use async_trait::async_trait;
use chrono::{Duration, Utc};
use futures::FutureExt;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, DatabaseBackend,
    DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set,
    sea_query::{Expr, LockBehavior, LockType},
};
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use tracing::Instrument;

use marquee_db::{DbPools, entities::outbox_events};
use marquee_domain::{OutboxEventId, OutboxState};
use marquee_integrations::http::redact_secrets_in_text;

use crate::error::CoreError;
use crate::runtime::AppRuntime;

const MAX_OUTBOX_ATTEMPTS: i32 = 5;
const OUTBOX_LEASE_SECS: i64 = 120;
const OUTBOX_BATCH_SIZE: u64 = 50;
const OUTBOX_RECOVERY_BATCH_SIZE: u64 = 500;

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

    /// Recover outbox rows left stuck in `processing` with expired/missing leases
    /// (for instance after a crash, panic, or mid-batch DB error).
    pub async fn recover_stale_processing(&self) -> Result<u64, CoreError> {
        let now = Utc::now();
        let now_fixed = now.fixed_offset();
        let recovered = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let mut q = outbox_events::Entity::find()
                        .filter(outbox_events::Column::State.eq(OutboxState::Processing.as_str()))
                        .filter(
                            Condition::any()
                                .add(outbox_events::Column::LeasedUntil.is_null())
                                .add(outbox_events::Column::LeasedUntil.lte(now_fixed)),
                        )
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
                                Expr::value(Some(
                                    "Recovered after stale processing lease".to_string(),
                                )),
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
                        q_upd = match row.leased_until {
                            Some(lu) => q_upd.filter(outbox_events::Column::LeasedUntil.eq(lu)),
                            None => q_upd.filter(outbox_events::Column::LeasedUntil.is_null()),
                        };
                        let res = q_upd.exec(tx).await?;
                        if res.rows_affected > 0 {
                            count += 1;
                        }
                    }
                    Ok::<u64, CoreError>(count)
                })
            })
            .await?;

        if recovered > 0 {
            tracing::warn!(recovered, "recovered stale outbox events from processing state");
        }
        Ok(recovered)
    }

    pub async fn process_batch(
        &self,
        handler: &dyn OutboxHandler,
    ) -> Result<OutboxBatchSummary, CoreError> {
        self.process_batch_with_shutdown(handler, None).await
    }

    pub async fn process_batch_with_shutdown(
        &self,
        handler: &dyn OutboxHandler,
        shutdown: Option<&CancellationToken>,
    ) -> Result<OutboxBatchSummary, CoreError> {
        let now = Utc::now();
        let now_fixed = now.fixed_offset();
        let lease_until = (now + Duration::seconds(OUTBOX_LEASE_SECS)).fixed_offset();

        let (to_dispatch, coalesced_count) = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let mut q = outbox_events::Entity::find()
                        .filter(outbox_events::Column::State.eq(OutboxState::Pending.as_str()))
                        .filter(outbox_events::Column::NextAttemptAt.lte(now_fixed))
                        .order_by_asc(outbox_events::Column::Id)
                        .limit(OUTBOX_BATCH_SIZE);
                    if tx.get_database_backend() == DatabaseBackend::Postgres {
                        q = q.lock_with_behavior(LockType::Update, LockBehavior::SkipLocked);
                    }
                    let due = q.all(tx).await?;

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

        let mut current_lease_until = lease_until;
        let mut lease_started = Instant::now();

        for (idx, row) in to_dispatch.iter().enumerate() {
            if shutdown.is_some_and(CancellationToken::is_cancelled) {
                let remaining_ids: Vec<i64> = to_dispatch[idx..].iter().map(|r| r.id).collect();
                let lease_filter = current_lease_until;
                if let Err(err) = self
                    .db
                    .write_tx(|tx| {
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

            if lease_started.elapsed() >= StdDuration::from_secs((OUTBOX_LEASE_SECS as u64) / 2) {
                let remaining_ids: Vec<i64> = to_dispatch[idx..].iter().map(|r| r.id).collect();
                let old_lease = current_lease_until;
                let extended_lease = (Utc::now() + Duration::seconds(OUTBOX_LEASE_SECS)).fixed_offset();
                match self
                    .db
                    .write_tx(|tx| {
                        Box::pin(async move {
                            let res = outbox_events::Entity::update_many()
                                .col_expr(
                                    outbox_events::Column::LeasedUntil,
                                    Expr::value(Some(extended_lease)),
                                )
                                .filter(outbox_events::Column::Id.is_in(remaining_ids))
                                .filter(
                                    outbox_events::Column::State.eq(OutboxState::Processing.as_str()),
                                )
                                .filter(outbox_events::Column::LeasedUntil.eq(old_lease))
                                .exec(tx)
                                .await?;
                            Ok::<u64, CoreError>(res.rows_affected)
                        })
                    })
                    .await
                {
                    Ok(n) if n > 0 => {
                        current_lease_until = extended_lease;
                        lease_started = Instant::now();
                    }
                    Ok(_) => {
                        tracing::warn!(
                            remaining = to_dispatch.len().saturating_sub(idx),
                            "outbox batch lease was reclaimed before renewal; aborting remaining dispatches"
                        );
                        break;
                    }
                    Err(err) => {
                        tracing::warn!(
                            error = %err,
                            "failed to extend outbox batch lease; aborting remaining dispatches"
                        );
                        break;
                    }
                }
            }

            let row_id = row.id;
            let expected_attempts = row.attempts;
            let expected_lease = current_lease_until;
            let next_attempts = row.attempts.saturating_add(1);
            let span = tracing::info_span!(
                "outbox_dispatch",
                outbox_id = row_id,
                topic = %row.topic,
                attempt = next_attempts,
            );

            let payload: Value = serde_json::from_str(&row.payload_json).unwrap_or(Value::Null);
            let res = match AssertUnwindSafe(
                handler.dispatch(&row.topic, &payload).instrument(span.clone()),
            )
            .catch_unwind()
            .await
            {
                Ok(r) => r,
                Err(_) => Err(anyhow::anyhow!("outbox handler panicked")),
            };

            match res {
                Ok(()) => {
                    let update_res = self
                        .db
                        .write_tx(|tx| {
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
                        Ok(n) if n > 0 => summary.sent += 1,
                        Ok(_) => {
                            tracing::warn!(outbox_id = row_id, "outbox lease lost before marking sent");
                        }
                        Err(db_err) => {
                            tracing::error!(outbox_id = row_id, error = ?db_err, "failed to mark outbox event sent");
                        }
                    }
                }
                Err(err) => {
                    let is_dead = next_attempts >= MAX_OUTBOX_ATTEMPTS;
                    let err_str = redact_secrets_in_text(&err.to_string());
                    let exp = (next_attempts - 1).clamp(0, 6) as u32;
                    let backoff_secs = 5i64 * (1i64 << exp);
                    let next_attempt_at = (Utc::now() + Duration::seconds(backoff_secs)).fixed_offset();

                    span.in_scope(|| {
                        if is_dead {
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
                        .write_tx(|tx| {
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
                                summary.dead_lettered += 1;
                            } else {
                                summary.retried += 1;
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

        Ok(summary)
    }

    pub fn spawn_loop(runtime: Arc<AppRuntime>, handler: Arc<dyn OutboxHandler>) {
        let rt = runtime.clone();
        runtime.tasks.spawn(async move {
            if let Err(err) = rt.outbox.recover_stale_processing().await {
                tracing::warn!(error = ?err, "initial outbox stale-lease recovery failed");
            }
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
                                .process_batch_with_shutdown(handler.as_ref(), Some(&rt.shutdown))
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
