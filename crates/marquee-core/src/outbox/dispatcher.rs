//! Concurrent outbox batch claiming, ordered-lane dispatch, lease renewal, and recovery.
//!
//! Owns `process_batch`, `process_batch_with_shutdown`, `recover_all_in_flight_on_startup`,
//! `recover_stale_processing`, and `spawn_loop` on [`OutboxDispatcher`].
//! Does *not* own enqueueing (`outbox::enqueue`) or dead-letter CRUD (`outbox::dead_letter`).
//! Invariants: orders due claims by `(next_attempt_at, id)` matching `idx_outbox_pending_due`;
//! lease renewal uses a child token guarded by `CancelOnDrop` so dropped futures cannot leak
//! immortal renewal tasks; `spawn_loop` probes `ReadDb` before opening idle write transactions.

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration as StdDuration;

use chrono::{Duration, Utc};
use futures::{FutureExt, StreamExt};
use marquee_db::PgLockExt;
use marquee_db::entities::outbox_events;
use marquee_domain::OutboxState;
use marquee_integrations::http::redact_secrets_in_text;
use sea_orm::sea_query::{Expr, ExprTrait};
use sea_orm::{ColumnTrait, Condition, EntityTrait, QueryFilter, QueryOrder, QuerySelect};
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use tracing::Instrument;

use super::types::{
    OutboxBatchSummary, OutboxHandler, classify_outbox_error, compute_retry_backoff_secs,
};
use super::{
    MAX_OUTBOX_ATTEMPTS, OUTBOX_BATCH_SIZE, OUTBOX_CONCURRENCY, OUTBOX_LEASE_RENEW_SECS,
    OUTBOX_LEASE_SECS, OUTBOX_RECOVERY_BATCH_SIZE, OutboxDispatcher,
};
use crate::error::CoreError;
use crate::runtime::AppRuntime;

/// RAII guard that cancels a child token on drop (e.g., if `process_batch` is dropped mid-flight),
/// preventing leaked background lease-renewal tasks from keeping rows locked forever.
struct CancelOnDrop(CancellationToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

impl OutboxDispatcher {
    /// Unconditionally reclaim ALL `processing` outbox rows on single-instance server startup.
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

    /// Recover outbox rows left stuck in `processing` with expired/missing leases.
    pub async fn recover_stale_processing(&self) -> Result<u64, CoreError> {
        let now_fixed = Utc::now().fixed_offset();
        // Cheap ReadDb probe avoids opening idle write transactions every 60s.
        let has_stale = outbox_events::Entity::find()
            .select_only()
            .column(outbox_events::Column::Id)
            .filter(outbox_events::Column::State.eq(OutboxState::Processing.as_str()))
            .filter(
                Condition::any()
                    .add(outbox_events::Column::LeasedUntil.is_null())
                    .add(outbox_events::Column::LeasedUntil.lte(now_fixed)),
            )
            .limit(1)
            .into_tuple::<i64>()
            .one(self.db.read().conn())
            .await?
            .is_some();
        if !has_stale {
            return Ok(0);
        }
        let recovered = self.recover_processing_batch(true).await?;
        if recovered > 0 {
            tracing::warn!(recovered, "recovered stale outbox events from processing state");
        }
        Ok(recovered)
    }

    async fn recover_processing_batch(&self, only_expired: bool) -> Result<u64, CoreError> {
        let now_fixed = Utc::now().fixed_offset();
        let reason = if only_expired {
            "Recovered after stale processing lease"
        } else {
            "Recovered in-flight outbox event on server startup"
        };
        self.db
            .write_tx_retry(|tx| {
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
                    let expired = q
                        .order_by_asc(outbox_events::Column::Id)
                        .limit(OUTBOX_RECOVERY_BATCH_SIZE)
                        .lock_update_skip_locked_pg(tx)
                        .all(tx)
                        .await?;
                    if expired.is_empty() {
                        return Ok::<u64, CoreError>(0);
                    }

                    let mut dead_ids = Vec::new();
                    let mut retry_ids = Vec::new();
                    for row in expired {
                        if row.attempts.saturating_add(1) >= MAX_OUTBOX_ATTEMPTS {
                            dead_ids.push(row.id);
                        } else {
                            retry_ids.push(row.id);
                        }
                    }

                    let mut count = 0u64;
                    if !dead_ids.is_empty() {
                        let mut upd = outbox_events::Entity::update_many()
                            .col_expr(
                                outbox_events::Column::State,
                                Expr::value(OutboxState::Dead.as_str()),
                            )
                            .col_expr(
                                outbox_events::Column::Attempts,
                                Expr::col(outbox_events::Column::Attempts).add(1),
                            )
                            .col_expr(
                                outbox_events::Column::LeasedUntil,
                                Expr::value(Option::<chrono::DateTime<chrono::FixedOffset>>::None),
                            )
                            .col_expr(
                                outbox_events::Column::LastError,
                                Expr::value(Some(reason.to_string())),
                            )
                            .filter(outbox_events::Column::Id.is_in(dead_ids))
                            .filter(
                                outbox_events::Column::State.eq(OutboxState::Processing.as_str()),
                            );
                        if only_expired {
                            upd = upd.filter(
                                Condition::any()
                                    .add(outbox_events::Column::LeasedUntil.is_null())
                                    .add(outbox_events::Column::LeasedUntil.lte(now_fixed)),
                            );
                        }
                        count += upd.exec(tx).await?.rows_affected;
                    }
                    if !retry_ids.is_empty() {
                        let mut upd = outbox_events::Entity::update_many()
                            .col_expr(
                                outbox_events::Column::State,
                                Expr::value(OutboxState::Pending.as_str()),
                            )
                            .col_expr(
                                outbox_events::Column::Attempts,
                                Expr::col(outbox_events::Column::Attempts).add(1),
                            )
                            .col_expr(
                                outbox_events::Column::NextAttemptAt,
                                Expr::value(now_fixed),
                            )
                            .col_expr(
                                outbox_events::Column::LeasedUntil,
                                Expr::value(Option::<chrono::DateTime<chrono::FixedOffset>>::None),
                            )
                            .col_expr(
                                outbox_events::Column::LastError,
                                Expr::value(Some(reason.to_string())),
                            )
                            .filter(outbox_events::Column::Id.is_in(retry_ids))
                            .filter(
                                outbox_events::Column::State.eq(OutboxState::Processing.as_str()),
                            );
                        if only_expired {
                            upd = upd.filter(
                                Condition::any()
                                    .add(outbox_events::Column::LeasedUntil.is_null())
                                    .add(outbox_events::Column::LeasedUntil.lte(now_fixed)),
                            );
                        }
                        count += upd.exec(tx).await?.rows_affected;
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
        self.process_batch_with_shutdown(handler, None).await
    }

    pub async fn process_batch_with_shutdown(
        &self,
        handler: &dyn OutboxHandler,
        shutdown: Option<&CancellationToken>,
    ) -> Result<OutboxBatchSummary, CoreError> {
        let now = Utc::now();
        let now_fixed = now.fixed_offset();

        // Cheap ReadDb probe avoids opening idle write transactions when nothing is due.
        let has_due = outbox_events::Entity::find()
            .select_only()
            .column(outbox_events::Column::Id)
            .filter(outbox_events::Column::State.eq(OutboxState::Pending.as_str()))
            .filter(outbox_events::Column::NextAttemptAt.lte(now_fixed))
            .limit(1)
            .into_tuple::<i64>()
            .one(self.db.read().conn())
            .await?
            .is_some();
        if !has_due {
            return Ok(OutboxBatchSummary::default());
        }

        let lease_until = (now + Duration::seconds(OUTBOX_LEASE_SECS)).fixed_offset();
        let (to_dispatch, coalesced_count) = self
            .db
            .write_tx_retry(|tx| {
                Box::pin(async move {
                    // Order by `(next_attempt_at, id)` to match `idx_outbox_pending_due`.
                    let due = outbox_events::Entity::find()
                        .filter(outbox_events::Column::State.eq(OutboxState::Pending.as_str()))
                        .filter(outbox_events::Column::NextAttemptAt.lte(now_fixed))
                        .order_by_asc(outbox_events::Column::NextAttemptAt)
                        .order_by_asc(outbox_events::Column::Id)
                        .limit(OUTBOX_BATCH_SIZE)
                        .lock_update_skip_locked_pg(tx)
                        .all(tx)
                        .await?;

                    if due.is_empty() {
                        return Ok::<(Vec<outbox_events::Model>, usize), CoreError>((
                            Vec::new(),
                            0,
                        ));
                    }

                    // Coalesce duplicate `(topic, dedup_key)` entries in the same batch so only
                    // the latest runs.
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

        // Coalescing already kept at most one row per `(topic, dedup_key)` in this batch, so each
        // row runs independently with bounded concurrency. Collect unstarted rows cancelled by
        // shutdown into one batched release transaction.
        let unstarted_shutdown_ids = Arc::new(Mutex::new(Vec::<i64>::new()));
        let outcomes: Vec<(usize, usize, usize)> = futures::stream::iter(to_dispatch)
            .map(|row| {
                self.dispatch_one(
                    row,
                    lease_until,
                    handler,
                    shutdown,
                    &unstarted_shutdown_ids,
                )
            })
            .buffer_unordered(OUTBOX_CONCURRENCY)
            .collect()
            .await;

        let to_release = {
            let mut guard = unstarted_shutdown_ids
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *guard)
        };
        if !to_release.is_empty() {
            self.release_rows_on_shutdown(to_release, lease_until).await;
        }

        for (sent, retried, dead_lettered) in outcomes {
            summary.sent += sent;
            summary.retried += retried;
            summary.dead_lettered += dead_lettered;
        }

        Ok(summary)
    }

    async fn dispatch_one(
        &self,
        row: outbox_events::Model,
        expected_lease: chrono::DateTime<chrono::FixedOffset>,
        handler: &dyn OutboxHandler,
        shutdown: Option<&CancellationToken>,
        unstarted_shutdown_ids: &Arc<Mutex<Vec<i64>>>,
    ) -> (usize, usize, usize) {
        let row_id = row.id;
        if shutdown.is_some_and(CancellationToken::is_cancelled) {
            unstarted_shutdown_ids
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(row_id);
            return (0, 0, 0);
        }

        let expected_attempts = row.attempts;
        let next_attempts = row.attempts.saturating_add(1);
        let span = tracing::info_span!(
            "outbox_dispatch",
            outbox_id = row_id,
            topic = %row.topic,
            attempt = next_attempts,
        );

        let dispatch_cancel = shutdown
            .map(CancellationToken::child_token)
            .unwrap_or_default();
        // Child token + CancelOnDrop guarantees the lease-renewal task terminates even if this
        // future is dropped or aborted before completion.
        let renew_stop = dispatch_cancel.child_token();
        let _renew_guard = CancelOnDrop(renew_stop.clone());
        let lease_tracker = Arc::new(Mutex::new(expected_lease));
        let lease_lost = Arc::new(AtomicBool::new(false));
        let renew_db = self.db.clone();
        let renew_stop_clone = renew_stop.clone();
        let renew_cancel = dispatch_cancel.clone();
        let renew_tracker = Arc::clone(&lease_tracker);
        let renew_lost = Arc::clone(&lease_lost);
        let renew_handle = tokio::spawn(async move {
            let mut tick = tokio::time::interval(StdDuration::from_secs(OUTBOX_LEASE_RENEW_SECS));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            tick.tick().await;
            loop {
                tokio::select! {
                    _ = renew_stop_clone.cancelled() => break,
                    _ = tick.tick() => {
                        let old_lease = *renew_tracker.lock().unwrap_or_else(|e| e.into_inner());
                        let extended = (Utc::now() + Duration::seconds(OUTBOX_LEASE_SECS)).fixed_offset();
                        match renew_db.write_tx_retry(|tx| {
                            Box::pin(async move {
                                let res = outbox_events::Entity::update_many()
                                    .col_expr(
                                        outbox_events::Column::LeasedUntil,
                                        Expr::value(Some(extended)),
                                    )
                                    .filter(outbox_events::Column::Id.eq(row_id))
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
                                renew_lost.store(true, Ordering::SeqCst);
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
        let final_lease = *lease_tracker.lock().unwrap_or_else(|e| e.into_inner());

        if lease_lost.load(Ordering::SeqCst) {
            return (0, 0, 0);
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
                                    outbox_events::Column::State.eq(OutboxState::Processing.as_str()),
                                )
                                .filter(outbox_events::Column::Attempts.eq(expected_attempts))
                                .filter(outbox_events::Column::LeasedUntil.eq(final_lease))
                                .exec(tx)
                                .await?;
                            Ok::<u64, CoreError>(res.rows_affected)
                        })
                    })
                    .await;
                match update_res {
                    Ok(n) if n > 0 => (1, 0, 0),
                    Ok(_) => {
                        tracing::warn!(outbox_id = row_id, "outbox lease lost before marking sent");
                        (0, 0, 0)
                    }
                    Err(db_err) => {
                        tracing::error!(outbox_id = row_id, error = ?db_err, "failed to mark outbox event sent");
                        (0, 0, 0)
                    }
                }
            }
            Err(err) => {
                if shutdown.is_some_and(CancellationToken::is_cancelled) {
                    self.release_row_on_shutdown(row_id, expected_attempts, final_lease)
                        .await;
                    span.in_scope(|| {
                        tracing::debug!("outbox event released cleanly due to graceful shutdown");
                    });
                    return (0, 0, 0);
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
                                    outbox_events::Column::State.eq(OutboxState::Processing.as_str()),
                                )
                                .filter(outbox_events::Column::Attempts.eq(expected_attempts))
                                .filter(outbox_events::Column::LeasedUntil.eq(final_lease))
                                .exec(tx)
                                .await?;
                            Ok::<u64, CoreError>(res.rows_affected)
                        })
                    })
                    .await;
                match update_res {
                    Ok(n) if n > 0 => {
                        if is_dead {
                            (0, 0, 1)
                        } else {
                            (0, 1, 0)
                        }
                    }
                    Ok(_) => {
                        tracing::warn!(outbox_id = row_id, "outbox lease lost before updating retry state");
                        (0, 0, 0)
                    }
                    Err(db_err) => {
                        tracing::error!(outbox_id = row_id, error = ?db_err, "failed to update failed outbox event");
                        (0, 0, 0)
                    }
                }
            }
        }
    }

    async fn release_rows_on_shutdown(
        &self,
        row_ids: Vec<i64>,
        expected_lease: chrono::DateTime<chrono::FixedOffset>,
    ) {
        let release_now = Utc::now().fixed_offset();
        if let Err(err) = self
            .db
            .write_tx_retry(|tx| {
                let ids = row_ids.clone();
                Box::pin(async move {
                    outbox_events::Entity::update_many()
                        .col_expr(
                            outbox_events::Column::State,
                            Expr::value(OutboxState::Pending.as_str()),
                        )
                        .col_expr(
                            outbox_events::Column::LeasedUntil,
                            Expr::value(Option::<chrono::DateTime<chrono::FixedOffset>>::None),
                        )
                        .col_expr(
                            outbox_events::Column::NextAttemptAt,
                            Expr::value(release_now),
                        )
                        .filter(outbox_events::Column::Id.is_in(ids))
                        .filter(outbox_events::Column::State.eq(OutboxState::Processing.as_str()))
                        .filter(outbox_events::Column::LeasedUntil.eq(expected_lease))
                        .exec(tx)
                        .await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await
        {
            tracing::warn!(
                count = row_ids.len(),
                error = %err,
                "Failed to release unstarted outbox leases on shutdown"
            );
        }
    }

    async fn release_row_on_shutdown(
        &self,
        row_id: i64,
        expected_attempts: i32,
        expected_lease: chrono::DateTime<chrono::FixedOffset>,
    ) {
        let release_now = Utc::now().fixed_offset();
        if let Err(err) = self
            .db
            .write_tx_retry(|tx| {
                Box::pin(async move {
                    outbox_events::Entity::update_many()
                        .col_expr(
                            outbox_events::Column::State,
                            Expr::value(OutboxState::Pending.as_str()),
                        )
                        .col_expr(
                            outbox_events::Column::LeasedUntil,
                            Expr::value(Option::<chrono::DateTime<chrono::FixedOffset>>::None),
                        )
                        .col_expr(
                            outbox_events::Column::NextAttemptAt,
                            Expr::value(release_now),
                        )
                        .filter(outbox_events::Column::Id.eq(row_id))
                        .filter(outbox_events::Column::State.eq(OutboxState::Processing.as_str()))
                        .filter(outbox_events::Column::Attempts.eq(expected_attempts))
                        .filter(outbox_events::Column::LeasedUntil.eq(expected_lease))
                        .exec(tx)
                        .await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await
        {
            tracing::warn!(
                outbox_id = row_id,
                error = %err,
                "Failed to release outbox lease on shutdown"
            );
        }
    }

    pub fn spawn_loop(runtime: Arc<AppRuntime>, handler: Arc<dyn OutboxHandler>) {
        let rt = runtime.clone();
        runtime.tasks.spawn(async move {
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
