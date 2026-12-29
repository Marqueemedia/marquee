//! Background job worker loop, lease management, and attempt-scoped cancellation handling.
//!
//! Owns queue claiming (`ReadDb` pre-check + `write_tx_retry` + `FOR UPDATE SKIP LOCKED` on PG),
//! stale-lease recovery, lease heartbeats, shutdown-vs-user-cancel differentiation, and secret
//! redaction on persisted job results and errors.
//! Does *not* own job metadata (`spec.rs`), schedule loops (`scheduler.rs`), or housekeeping
//! (`housekeeping.rs`).

use std::sync::{Arc, Mutex};
use std::time::{Duration as StdDuration, Instant};

use chrono::{Duration, Utc};
use marquee_db::PgLockExt;
use marquee_db::entities::{job_schedules, jobs};
use marquee_domain::{JobId, JobState, LibraryId, QueueClass};
use marquee_integrations::http::redact_secrets_in_text;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, EntityTrait, QueryFilter, QueryOrder, QuerySelect,
    Set,
};
use serde_json::Value;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use tracing::Instrument;

use super::scheduler::{advance_schedule_from_payload_in_tx, spawn_scheduler_loops};
use super::types::{JobContext, redact_job_error, redact_json_value};
use super::{ActiveJobCancel, JobEngine};
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::runtime::AppRuntime;

const LEASE_DURATION_SECS: i64 = 60;
const LEASE_RENEW_INTERVAL_SECS: u64 = 20;
const RECOVERY_BATCH_SIZE: u64 = 500;

impl JobEngine {
    /// Unconditionally reclaim ALL jobs left in `running` state on single-instance server startup.
    pub async fn recover_all_in_flight_on_startup(&self) -> Result<u64, CoreError> {
        self.recover_running_jobs(false).await
    }

    /// Recover any jobs left in `running` state with expired or missing leases.
    pub async fn recover_stale_leases(&self) -> Result<u64, CoreError> {
        self.recover_running_jobs(true).await
    }

    async fn recover_running_jobs(&self, only_expired: bool) -> Result<u64, CoreError> {
        let now = Utc::now().fixed_offset();
        let retry_msg = if only_expired {
            "Recovered after stale lease"
        } else {
            "Recovered in-flight job on server startup"
        };
        let fail_msg = if only_expired {
            "Interrupted by stale lease / server restart"
        } else {
            "Interrupted by server restart"
        };

        let mut total_recovered = 0u64;
        loop {
            let recovered_jobs = self
                .db
                .write_tx_retry(|tx| {
                    Box::pin(async move {
                        let mut q = jobs::Entity::find()
                            .filter(jobs::Column::State.eq(JobState::Running.as_str()));
                        if only_expired {
                            q = q.filter(
                                Condition::any()
                                    .add(jobs::Column::LeasedUntil.is_null())
                                    .add(jobs::Column::LeasedUntil.lte(now)),
                            );
                        }
                        let expired = q
                            .order_by_asc(jobs::Column::Id)
                            .limit(RECOVERY_BATCH_SIZE)
                            .lock_update_skip_locked_pg(tx)
                            .all(tx)
                            .await?;

                        let batch_len = expired.len() as u64;
                        let mut recovered = Vec::new();
                        for row in expired {
                            let can_retry = row.attempts < row.max_attempts;
                            let row_id = row.id;
                            let row_kind = row.kind;
                            let row_attempts = row.attempts;
                            let row_payload = row.payload_json;
                            let mut upd = jobs::Entity::update_many().col_expr(
                                jobs::Column::LeasedUntil,
                                Expr::value(Option::<chrono::DateTime<chrono::FixedOffset>>::None),
                            );
                            if can_retry {
                                upd = upd
                                    .col_expr(
                                        jobs::Column::State,
                                        Expr::value(JobState::Queued.as_str()),
                                    )
                                    .col_expr(jobs::Column::RunAfter, Expr::value(now))
                                    .col_expr(
                                        jobs::Column::ErrorMessage,
                                        Expr::value(Some(retry_msg.to_string())),
                                    );
                            } else {
                                upd = upd
                                    .col_expr(
                                        jobs::Column::State,
                                        Expr::value(JobState::Failed.as_str()),
                                    )
                                    .col_expr(jobs::Column::FinishedAt, Expr::value(Some(now)))
                                    .col_expr(
                                        jobs::Column::ErrorMessage,
                                        Expr::value(Some(fail_msg.to_string())),
                                    );
                            }
                            let mut filter_q = upd
                                .filter(jobs::Column::Id.eq(row_id))
                                .filter(jobs::Column::State.eq(JobState::Running.as_str()))
                                .filter(jobs::Column::Attempts.eq(row_attempts));
                            if only_expired {
                                filter_q = filter_q.filter(
                                    Condition::any()
                                        .add(jobs::Column::LeasedUntil.is_null())
                                        .add(jobs::Column::LeasedUntil.lte(now)),
                                );
                            }
                            let res = filter_q.exec(tx).await?;
                            if res.rows_affected > 0 {
                                if !can_retry {
                                    advance_schedule_from_payload_in_tx(
                                        tx,
                                        &row_payload,
                                        now,
                                        "error",
                                        Some(fail_msg.to_string()),
                                        None,
                                    )
                                    .await?;
                                }
                                recovered.push((JobId::new(row_id), row_attempts, row_kind, can_retry));
                            }
                        }
                        Ok::<(Vec<(JobId, i32, String, bool)>, u64), CoreError>((
                            recovered, batch_len,
                        ))
                    })
                })
                .await?;

            let (batch, batch_len) = recovered_jobs;
            if !batch.is_empty() {
                // Cancel in-process `exec_cancel` for reclaimed attempts BEFORE waking workers
                // so attempt N cannot continue running concurrently alongside attempt N+1.
                {
                    let active = self.active_cancellations.read().await;
                    for (jid, reclaimed_attempt, _, _) in &batch {
                        if let Some(entry) = active.get(jid)
                            && entry.attempt == *reclaimed_attempt
                        {
                            entry.exec_cancel.cancel();
                        }
                    }
                }
                let mut any_requeued = false;
                for (jid, _, kind, can_retry) in &batch {
                    self.pending_cancellations.invalidate(jid).await;
                    if *can_retry {
                        any_requeued = true;
                    } else {
                        self.events.publish(DomainEvent::JobFailed {
                            job_id: *jid,
                            kind: kind.clone(),
                            error: fail_msg.to_string(),
                        });
                    }
                }
                total_recovered += batch.len() as u64;
                if any_requeued {
                    self.notify.notify_one();
                }
            }
            if batch_len < RECOVERY_BATCH_SIZE {
                break;
            }
        }

        if total_recovered > 0 {
            if only_expired {
                tracing::warn!(recovered = total_recovered, "recovered stale running jobs");
            } else {
                tracing::warn!(
                    recovered = total_recovered,
                    "reclaimed in-flight running jobs on startup"
                );
            }
        }
        Ok(total_recovered)
    }

    /// Process all currently due queued jobs across worker pools (useful in tests and tick loops).
    pub async fn dispatch_due_once(&self, runtime: &Arc<AppRuntime>) -> Result<usize, CoreError> {
        let mut dispatched = 0usize;
        for qc in [QueueClass::Fast, QueueClass::DiskIo, QueueClass::ExternalApi] {
            while let Some(job) = self.claim_next(qc).await? {
                dispatched += 1;
                let rt = runtime.clone();
                let engine = self.clone();
                runtime.tasks.spawn(async move {
                    engine.execute_claimed_job(rt, job).await;
                });
            }
        }
        Ok(dispatched)
    }

    pub fn spawn_workers(runtime: Arc<AppRuntime>) {
        let disk_sem = Arc::new(Semaphore::new(2));
        let ext_sem = Arc::new(Semaphore::new(4));
        let fast_sem = Arc::new(Semaphore::new(8));

        let worker_rt = runtime.clone();
        runtime.tasks.spawn(async move {
            let engine = worker_rt.jobs.clone();
            let mut fallback_tick = tokio::time::interval(StdDuration::from_secs(2));
            fallback_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

            loop {
                for (qc, sem) in [
                    (QueueClass::Fast, &fast_sem),
                    (QueueClass::DiskIo, &disk_sem),
                    (QueueClass::ExternalApi, &ext_sem),
                ] {
                    while let Ok(permit) = sem.clone().try_acquire_owned() {
                        if worker_rt.shutdown.is_cancelled() {
                            drop(permit);
                            break;
                        }
                        match engine.claim_next(qc).await {
                            Ok(Some(job)) => {
                                let rt = worker_rt.clone();
                                let eng = engine.clone();
                                worker_rt.tasks.spawn(async move {
                                    eng.execute_claimed_job(rt, job).await;
                                    drop(permit);
                                    eng.notify.notify_one();
                                });
                            }
                            Ok(None) => {
                                drop(permit);
                                break;
                            }
                            Err(err) => {
                                drop(permit);
                                tracing::warn!(error = ?err, queue = qc.as_str(), "job claim failed");
                                break;
                            }
                        }
                    }
                }

                tokio::select! {
                    _ = worker_rt.shutdown.cancelled() => break,
                    _ = engine.notify.notified() => {}
                    _ = fallback_tick.tick() => {}
                }
            }
        });

        spawn_scheduler_loops(&runtime);
    }

    async fn claim_next(&self, queue_class: QueueClass) -> Result<Option<jobs::Model>, CoreError> {
        let now = Utc::now();
        let now_fixed = now.fixed_offset();

        // Cheap ReadDb probe avoids opening idle write transactions when no job is due.
        let has_due = jobs::Entity::find()
            .select_only()
            .column(jobs::Column::Id)
            .filter(jobs::Column::State.eq(JobState::Queued.as_str()))
            .filter(jobs::Column::QueueClass.eq(queue_class.as_str()))
            .filter(jobs::Column::RunAfter.lte(now_fixed))
            .limit(1)
            .into_tuple::<i64>()
            .one(self.db.read().conn())
            .await?
            .is_some();
        if !has_due {
            return Ok(None);
        }

        let lease_until = (now + Duration::seconds(LEASE_DURATION_SECS)).fixed_offset();
        self.db
            .write_tx_retry(|tx| {
                Box::pin(async move {
                    let q = jobs::Entity::find()
                        .filter(jobs::Column::State.eq(JobState::Queued.as_str()))
                        .filter(jobs::Column::QueueClass.eq(queue_class.as_str()))
                        .filter(jobs::Column::RunAfter.lte(now_fixed))
                        .order_by_desc(jobs::Column::Priority)
                        .order_by_asc(jobs::Column::Id)
                        .limit(1);
                    let Some(mut job) = q.lock_update_skip_locked_pg(tx).one(tx).await? else {
                        return Ok(None);
                    };

                    let next_attempts = job.attempts + 1;
                    let res = jobs::Entity::update_many()
                        .col_expr(
                            jobs::Column::State,
                            Expr::value(JobState::Running.as_str()),
                        )
                        .col_expr(jobs::Column::Attempts, Expr::value(next_attempts))
                        .col_expr(jobs::Column::StartedAt, Expr::value(Some(now_fixed)))
                        .col_expr(jobs::Column::LeasedUntil, Expr::value(Some(lease_until)))
                        .filter(jobs::Column::Id.eq(job.id))
                        .filter(jobs::Column::State.eq(JobState::Queued.as_str()))
                        .exec(tx)
                        .await?;
                    if res.rows_affected == 0 {
                        return Ok(None);
                    }

                    job.state = JobState::Running.as_str().to_string();
                    job.attempts = next_attempts;
                    job.started_at = Some(now_fixed);
                    job.leased_until = Some(lease_until);
                    Ok(Some(job))
                })
            })
            .await
    }

    async fn requeue_for_shutdown(&self, job_id: JobId, job_attempt: i32) {
        let now = Utc::now().fixed_offset();
        let _ = self
            .db
            .write_tx_retry(|tx| {
                Box::pin(async move {
                    jobs::Entity::update_many()
                        .col_expr(jobs::Column::State, Expr::value(JobState::Queued.as_str()))
                        .col_expr(
                            jobs::Column::Attempts,
                            Expr::value((job_attempt - 1).max(0)),
                        )
                        .col_expr(
                            jobs::Column::LeasedUntil,
                            Expr::value(Option::<chrono::DateTime<chrono::FixedOffset>>::None),
                        )
                        .col_expr(
                            jobs::Column::StartedAt,
                            Expr::value(Option::<chrono::DateTime<chrono::FixedOffset>>::None),
                        )
                        .col_expr(jobs::Column::RunAfter, Expr::value(now))
                        .filter(jobs::Column::Id.eq(job_id.as_i64()))
                        .filter(jobs::Column::State.eq(JobState::Running.as_str()))
                        .filter(jobs::Column::Attempts.eq(job_attempt))
                        .exec(tx)
                        .await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await;
    }

    async fn execute_claimed_job(&self, runtime: Arc<AppRuntime>, job: jobs::Model) {
        let job_id = JobId::new(job.id);
        let job_attempt = job.attempts;
        let max_attempts = job.max_attempts;
        let kind = job.kind.clone();
        let started = Instant::now();
        let payload: Value = serde_json::from_str(&job.payload_json).unwrap_or(Value::Null);
        let schedule_key = payload
            .get("schedule_task_key")
            .and_then(Value::as_str)
            .map(str::to_string);

        // Synchronous shutdown check before emitting JobStarted or spawning the handler.
        if runtime.shutdown.is_cancelled() {
            self.requeue_for_shutdown(job_id, job_attempt).await;
            return;
        }

        let library_id = payload
            .get("library_id")
            .and_then(|v| {
                v.as_i64()
                    .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
            })
            .map(LibraryId::new);

        let user_cancel = CancellationToken::new();
        let cancel = user_cancel.child_token();
        self.active_cancellations.write().await.insert(
            job_id,
            ActiveJobCancel {
                attempt: job_attempt,
                user_cancel: user_cancel.clone(),
                exec_cancel: cancel.clone(),
            },
        );
        if self.pending_cancellations.remove(&job_id).await.is_some() {
            user_cancel.cancel();
        }
        // Forward server shutdown into `exec_cancel` without touching `user_cancel`.
        let shutdown_bridge = {
            let shutdown_tok = runtime.shutdown.clone();
            let exec_cancel = cancel.clone();
            tokio::spawn(async move {
                tokio::select! {
                    biased;
                    _ = exec_cancel.cancelled() => {}
                    _ = shutdown_tok.cancelled() => {
                        exec_cancel.cancel();
                    }
                }
            })
        };

        tracing::info!(
            job_id = %job_id,
            kind = %kind,
            attempt = job_attempt,
            "starting background job"
        );
        self.events.publish(DomainEvent::JobStarted {
            job_id,
            kind: kind.clone(),
            library_id,
        });

        let heartbeat_db = self.db.clone();
        let heartbeat_cancel = cancel.clone();
        let heartbeat_handle = tokio::spawn(async move {
            let mut ticker =
                tokio::time::interval(StdDuration::from_secs(LEASE_RENEW_INTERVAL_SECS));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            ticker.tick().await;
            loop {
                tokio::select! {
                    _ = heartbeat_cancel.cancelled() => break,
                    _ = ticker.tick() => {
                        let new_lease = (Utc::now() + Duration::seconds(LEASE_DURATION_SECS)).fixed_offset();
                        match heartbeat_db.write_tx_retry(|tx| {
                            let id = job_id.as_i64();
                            Box::pin(async move {
                                let res = jobs::Entity::update_many()
                                    .col_expr(jobs::Column::LeasedUntil, Expr::value(Some(new_lease)))
                                    .filter(jobs::Column::Id.eq(id))
                                    .filter(jobs::Column::State.eq(JobState::Running.as_str()))
                                    .filter(jobs::Column::Attempts.eq(job_attempt))
                                    .exec(tx)
                                    .await?;
                                Ok::<u64, sea_orm::DbErr>(res.rows_affected)
                            })
                        }).await {
                            Ok(0) => {
                                tracing::warn!(
                                    job_id = %job_id,
                                    attempt = job_attempt,
                                    "job lease lost during heartbeat; cancelling execution"
                                );
                                heartbeat_cancel.cancel();
                                break;
                            }
                            Ok(_) => {}
                            Err(err) => {
                                tracing::warn!(
                                    job_id = %job_id,
                                    attempt = job_attempt,
                                    error = ?err,
                                    "job heartbeat renewal failed"
                                );
                            }
                        }
                    }
                }
            }
        });

        let custom_handler = self.handlers.read().await.get(&kind).cloned();
        let ctx = JobContext {
            job_id,
            kind: kind.clone(),
            payload,
            cancel: cancel.clone(),
            runtime: runtime.clone(),
            attempt: job_attempt,
            last_progress_emit: Arc::new(Mutex::new(None)),
        };

        let job_span = tracing::info_span!(
            "job_run",
            job_id = %job_id,
            kind = %kind,
            attempt = job_attempt,
        );
        let missing_kind = kind.clone();
        let exec_user_cancel = user_cancel.clone();
        let exec_cancel_snap = cancel.clone();
        let exec_shutdown_snap = runtime.shutdown.clone();
        let exec_handle = tokio::spawn(
            async move {
                let res = if let Some(handler) = custom_handler {
                    handler.handle(ctx).await
                } else {
                    Err(anyhow::anyhow!(
                        "Unknown job kind '{missing_kind}' (no handler registered)"
                    ))
                };
                // Snapshot cancellation state right when the handler returns (before shutdown_bridge
                // or task scheduling races).
                (
                    res,
                    exec_user_cancel.is_cancelled(),
                    exec_cancel_snap.is_cancelled(),
                    exec_shutdown_snap.is_cancelled(),
                )
            }
            .instrument(job_span),
        );

        let (outcome, is_panic, user_cancelled, exec_cancelled, shutdown_cancelled) =
            match exec_handle.await {
                Ok((res, uc, ec, sc)) => (res, false, uc, ec, sc),
                Err(join_err) => (
                    Err(anyhow::anyhow!("Job task panicked: {join_err}")),
                    true,
                    user_cancel.is_cancelled(),
                    cancel.is_cancelled(),
                    runtime.shutdown.is_cancelled(),
                ),
            };

        heartbeat_handle.abort();
        shutdown_bridge.abort();
        // Guard removal by attempt number so an exiting stale attempt cannot wipe attempt N+1's token.
        {
            let mut active = self.active_cancellations.write().await;
            if active
                .get(&job_id)
                .is_some_and(|e| e.attempt == job_attempt)
            {
                active.remove(&job_id);
            }
        }
        self.pending_cancellations.invalidate(&job_id).await;

        let duration_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
        let finished_at = Utc::now().fixed_offset();

        let (
            final_state,
            retry_run_after,
            requeue_without_attempt,
            result_json,
            error_message,
            sched_status,
            sched_message,
        ) = match outcome {
            Ok(val) => {
                // Recursively redact secrets from persisted result_json and schedule message.
                let redacted_val = val.map(redact_json_value);
                let msg = redacted_val
                    .as_ref()
                    .and_then(|v| v.get("message").and_then(Value::as_str))
                    .map(redact_secrets_in_text);
                let rjson = redacted_val
                    .as_ref()
                    .and_then(|v| serde_json::to_string(v).ok());
                // Only treat Ok as Cancelled when explicitly cancelled by user or cooperatively
                // without a shutdown race; never discard completed work during server shutdown.
                if user_cancelled || (exec_cancelled && !shutdown_cancelled) {
                    (
                        JobState::Cancelled,
                        None,
                        false,
                        rjson,
                        Some("Job cancelled".to_string()),
                        "cancelled".to_string(),
                        msg.or_else(|| Some("Job cancelled".to_string())),
                    )
                } else {
                    (
                        JobState::Succeeded,
                        None,
                        false,
                        rjson,
                        None,
                        "ok".to_string(),
                        msg,
                    )
                }
            }
            Err(err) => {
                let err_str = redact_job_error(&err.to_string());
                let shutdown_interrupted = !is_panic && !user_cancelled && shutdown_cancelled;
                if shutdown_interrupted {
                    (
                        JobState::Queued,
                        Some(finished_at),
                        true,
                        None,
                        None,
                        "requeued".to_string(),
                        None,
                    )
                } else if user_cancelled || (exec_cancelled && !is_panic) {
                    (
                        JobState::Cancelled,
                        None,
                        false,
                        None,
                        Some(err_str.clone()),
                        "error".to_string(),
                        Some(err_str),
                    )
                } else if job_attempt < max_attempts {
                    let exp = (job_attempt - 1).clamp(0, 6) as u32;
                    let backoff_secs = (10i64.saturating_mul(1i64 << exp)).min(600);
                    let next_run = (Utc::now() + Duration::seconds(backoff_secs)).fixed_offset();
                    (
                        JobState::Queued,
                        Some(next_run),
                        false,
                        None,
                        Some(err_str.clone()),
                        "error".to_string(),
                        Some(err_str),
                    )
                } else {
                    (
                        JobState::Failed,
                        None,
                        false,
                        None,
                        Some(err_str.clone()),
                        "error".to_string(),
                        Some(err_str),
                    )
                }
            }
        };

        let commit_applied = match self
            .db
            .write_tx_retry(|tx| {
                let schedule_key = schedule_key.clone();
                let result_json = result_json.clone();
                let error_message = error_message.clone();
                let sched_status = sched_status.clone();
                let sched_message = sched_message.clone();
                Box::pin(async move {
                    let mut q = jobs::Entity::update_many()
                        .col_expr(
                            jobs::Column::LeasedUntil,
                            Expr::value(Option::<chrono::DateTime<chrono::FixedOffset>>::None),
                        )
                        .col_expr(jobs::Column::State, Expr::value(final_state.as_str()))
                        .col_expr(jobs::Column::ResultJson, Expr::value(result_json))
                        .col_expr(jobs::Column::ErrorMessage, Expr::value(error_message));

                    if requeue_without_attempt {
                        q = q.col_expr(
                            jobs::Column::Attempts,
                            Expr::value((job_attempt - 1).max(0)),
                        );
                    }

                    if let Some(next_run) = retry_run_after {
                        q = q
                            .col_expr(jobs::Column::RunAfter, Expr::value(next_run))
                            .col_expr(
                                jobs::Column::FinishedAt,
                                Expr::value(
                                    Option::<chrono::DateTime<chrono::FixedOffset>>::None,
                                ),
                            );
                    } else {
                        q = q.col_expr(jobs::Column::FinishedAt, Expr::value(Some(finished_at)));
                    }

                    let res = q
                        .filter(jobs::Column::Id.eq(job_id.as_i64()))
                        .filter(jobs::Column::State.eq(JobState::Running.as_str()))
                        .filter(jobs::Column::Attempts.eq(job_attempt))
                        .exec(tx)
                        .await?;

                    if res.rows_affected > 0
                        && final_state != JobState::Queued
                        && let Some(sk) = schedule_key
                        && let Some(sched) = job_schedules::Entity::find_by_id(&sk).one(tx).await?
                    {
                        let next_run = (Utc::now()
                            + Duration::seconds(i64::from(sched.interval_secs.max(15))))
                        .fixed_offset();
                        let mut active: job_schedules::ActiveModel = sched.into();
                        active.last_run_at = Set(Some(finished_at));
                        active.next_run_at = Set(next_run);
                        active.last_duration_ms = Set(Some(duration_ms));
                        active.last_status = Set(Some(sched_status));
                        active.last_message = Set(sched_message);
                        active.update(tx).await?;
                    }

                    Ok::<bool, CoreError>(res.rows_affected > 0)
                })
            })
            .await
        {
            Ok(applied) => applied,
            Err(err) => {
                tracing::error!(
                    job_id = %job_id,
                    kind = %kind,
                    error = ?err,
                    "failed committing job completion state"
                );
                false
            }
        };

        if !commit_applied {
            return;
        }

        match final_state {
            JobState::Succeeded => {
                tracing::info!(
                    job_id = %job_id,
                    kind = %kind,
                    duration_ms,
                    message = sched_message.as_deref().unwrap_or(""),
                    "background job succeeded"
                );
                self.events.publish(DomainEvent::JobCompleted { job_id, kind });
            }
            JobState::Queued if requeue_without_attempt => {
                tracing::info!(
                    job_id = %job_id,
                    kind = %kind,
                    "requeued in-flight job cleanly for server shutdown"
                );
            }
            JobState::Queued => {
                tracing::warn!(
                    job_id = %job_id,
                    kind = %kind,
                    attempt = job_attempt,
                    max_attempts,
                    error = %error_message.unwrap_or_default(),
                    "job failed; scheduled retry"
                );
                self.notify.notify_one();
            }
            JobState::Cancelled | JobState::Failed => {
                let err_msg = error_message.unwrap_or_else(|| "Job failed".to_string());
                if final_state == JobState::Failed {
                    tracing::error!(
                        job_id = %job_id,
                        kind = %kind,
                        duration_ms,
                        error = %err_msg,
                        "background job failed"
                    );
                } else {
                    tracing::info!(
                        job_id = %job_id,
                        kind = %kind,
                        duration_ms,
                        "background job cancelled"
                    );
                }
                self.events.publish(DomainEvent::JobFailed {
                    job_id,
                    kind,
                    error: err_msg,
                });
            }
            _ => {}
        }
    }
}
