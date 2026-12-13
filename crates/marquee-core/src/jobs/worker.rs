use std::sync::{Arc, Mutex};
use std::time::{Duration as StdDuration, Instant};

use chrono::{Duration, Utc};
use marquee_db::entities::{job_schedules, jobs};
use marquee_domain::{JobId, JobState, LibraryId, QueueClass};
use sea_orm::sea_query::{Expr, LockBehavior, LockType};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, DatabaseBackend, EntityTrait,
    QueryFilter, QueryOrder, QuerySelect, Set,
};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tracing::Instrument;

use super::JobEngine;
use super::types::{EnqueueJobRequest, JobContext};
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::runtime::AppRuntime;

const LEASE_DURATION_SECS: i64 = 60;
const LEASE_RENEW_INTERVAL_SECS: u64 = 20;

impl JobEngine {
    /// Recover any jobs left in `running` state with expired or missing leases.
    pub async fn recover_stale_leases(&self) -> Result<u64, CoreError> {
        let now = Utc::now().fixed_offset();
        let recovered_jobs = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let mut q = jobs::Entity::find()
                        .filter(jobs::Column::State.eq(JobState::Running.as_str()))
                        .filter(
                            Condition::any()
                                .add(jobs::Column::LeasedUntil.is_null())
                                .add(jobs::Column::LeasedUntil.lte(now)),
                        );
                    if tx.get_database_backend() == DatabaseBackend::Postgres {
                        q = q.lock_with_behavior(LockType::Update, LockBehavior::SkipLocked);
                    }
                    let expired = q.all(tx).await?;

                    let mut recovered = Vec::new();
                    for row in expired {
                        let can_retry = row.attempts < row.max_attempts;
                        let row_id = row.id;
                        let row_kind = row.kind;
                        let row_attempts = row.attempts;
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
                                    Expr::value(Some("Recovered after stale lease".to_string())),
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
                                    Expr::value(Some(
                                        "Interrupted by stale lease / server restart".to_string(),
                                    )),
                                );
                        }
                        let res = upd
                            .filter(jobs::Column::Id.eq(row_id))
                            .filter(jobs::Column::State.eq(JobState::Running.as_str()))
                            .filter(jobs::Column::Attempts.eq(row_attempts))
                            .filter(
                                Condition::any()
                                    .add(jobs::Column::LeasedUntil.is_null())
                                    .add(jobs::Column::LeasedUntil.lte(now)),
                            )
                            .exec(tx)
                            .await?;
                        if res.rows_affected > 0 {
                            recovered.push((JobId::new(row_id), row_kind, can_retry));
                        }
                    }
                    Ok::<Vec<(JobId, String, bool)>, CoreError>(recovered)
                })
            })
            .await?;

        let recovered = recovered_jobs.len() as u64;
        if !recovered_jobs.is_empty() {
            let mut any_requeued = false;
            for (jid, kind, can_retry) in &recovered_jobs {
                self.pending_cancellations.invalidate(jid).await;
                if *can_retry {
                    any_requeued = true;
                } else {
                    self.events.publish(DomainEvent::JobFailed {
                        job_id: *jid,
                        kind: kind.clone(),
                        error: "Interrupted by stale lease / server restart".to_string(),
                    });
                }
            }
            tracing::warn!(recovered, "recovered stale running jobs");
            if any_requeued {
                self.notify.notify_one();
            }
        }
        Ok(recovered)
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

        let sched_rt = runtime.clone();
        runtime.tasks.spawn(async move {
            let mut ticker = tokio::time::interval(StdDuration::from_secs(15));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut lease_reaper = tokio::time::interval(StdDuration::from_secs(30));
            lease_reaper.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = sched_rt.shutdown.cancelled() => break,
                    _ = lease_reaper.tick() => {
                        if let Err(err) = sched_rt.jobs.recover_stale_leases().await {
                            tracing::warn!(error = ?err, "periodic stale job lease reaper failed");
                        }
                    }
                    _ = ticker.tick() => {
                        if let Err(err) = enqueue_due_schedules(&sched_rt).await {
                            tracing::warn!(error = ?err, "schedule ticker failed");
                        }
                    }
                }
            }
        });
    }

    async fn claim_next(&self, queue_class: QueueClass) -> Result<Option<jobs::Model>, CoreError> {
        let now = Utc::now();
        let now_fixed = now.fixed_offset();
        let lease_until = (now + Duration::seconds(LEASE_DURATION_SECS)).fixed_offset();

        self.db
            .write_tx(|tx| {
                Box::pin(async move {
                    let mut q = jobs::Entity::find()
                        .filter(jobs::Column::State.eq(JobState::Queued.as_str()))
                        .filter(jobs::Column::QueueClass.eq(queue_class.as_str()))
                        .filter(jobs::Column::RunAfter.lte(now_fixed))
                        .order_by_desc(jobs::Column::Priority)
                        .order_by_asc(jobs::Column::Id)
                        .limit(1);
                    if tx.get_database_backend() == DatabaseBackend::Postgres {
                        q = q.lock_with_behavior(LockType::Update, LockBehavior::SkipLocked);
                    }
                    let Some(mut job) = q.one(tx).await? else {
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

        let library_id = payload
            .get("library_id")
            .and_then(|v| {
                v.as_i64()
                    .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
            })
            .map(LibraryId::new);

        let cancel = runtime.shutdown.child_token();
        self.active_cancellations
            .write()
            .await
            .insert(job_id, cancel.clone());
        if self.pending_cancellations.remove(&job_id).await.is_some() {
            cancel.cancel();
        }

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
            ticker.tick().await;
            loop {
                tokio::select! {
                    _ = heartbeat_cancel.cancelled() => break,
                    _ = ticker.tick() => {
                        let new_lease = (Utc::now() + Duration::seconds(LEASE_DURATION_SECS)).fixed_offset();
                        match heartbeat_db.write_tx(|tx| {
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
        let exec_handle = tokio::spawn(
            async move {
                if let Some(handler) = custom_handler {
                    handler.handle(ctx).await
                } else {
                    run_builtin_job(ctx).await
                }
            }
            .instrument(job_span),
        );

        let outcome = match exec_handle.await {
            Ok(res) => res,
            Err(join_err) => Err(anyhow::anyhow!("Job task panicked: {join_err}")),
        };

        heartbeat_handle.abort();
        self.active_cancellations.write().await.remove(&job_id);
        self.pending_cancellations.invalidate(&job_id).await;

        let duration_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
        let finished_at = Utc::now().fixed_offset();
        let cancelled = cancel.is_cancelled();

        let (final_state, retry_run_after, result_json, error_message, sched_status, sched_message) =
            match outcome {
                Ok(val) => {
                    let msg = val
                        .as_ref()
                        .and_then(|v| v.get("message").and_then(Value::as_str))
                        .map(str::to_string);
                    let rjson = val.as_ref().and_then(|v| serde_json::to_string(v).ok());
                    (
                        JobState::Succeeded,
                        None,
                        rjson,
                        None,
                        "ok".to_string(),
                        msg,
                    )
                }
                Err(err) => {
                    let err_str = err.to_string();
                    if cancelled {
                        (
                            JobState::Cancelled,
                            None,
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
                            None,
                            Some(err_str.clone()),
                            "error".to_string(),
                            Some(err_str),
                        )
                    } else {
                        (
                            JobState::Failed,
                            None,
                            None,
                            Some(err_str.clone()),
                            "error".to_string(),
                            Some(err_str),
                        )
                    }
                }
            };

        let mut commit_applied = false;
        for attempt_idx in 0..2 {
            let db_res = self
                .db
                .write_tx(|tx| {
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
                .await;

            match db_res {
                Ok(applied) => {
                    commit_applied = applied;
                    break;
                }
                Err(err) => {
                    tracing::error!(
                        job_id = %job_id,
                        kind = %kind,
                        attempt_idx,
                        error = ?err,
                        "failed committing job completion state"
                    );
                    if attempt_idx == 0 {
                        tokio::time::sleep(StdDuration::from_millis(250)).await;
                    }
                }
            }
        }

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

async fn run_builtin_job(ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
    match ctx.kind.as_str() {
        "session_cleanup" => {
            let removed = ctx.runtime.auth.cleanup_expired_sessions().await?;
            Ok(Some(json!({
                "removed": removed,
                "message": format!("Removed {removed} expired session(s)"),
            })))
        }
        "audit_log_pruning" => {
            let removed = ctx.runtime.auth.prune_audit_logs(90).await?;
            Ok(Some(json!({
                "removed": removed,
                "message": format!("Pruned {removed} audit log entry(ies) older than 90 days"),
            })))
        }
        other => anyhow::bail!("Unknown job kind '{other}' (no handler registered)"),
    }
}

async fn enqueue_due_schedules(runtime: &Arc<AppRuntime>) -> Result<(), CoreError> {
    let now = Utc::now().fixed_offset();
    let due = job_schedules::Entity::find()
        .filter(job_schedules::Column::Enabled.eq(true))
        .filter(job_schedules::Column::NextRunAt.lte(now))
        .all(runtime.db.read().conn())
        .await?;

    for sched in due {
        if let Err(err) = runtime
            .jobs
            .enqueue(EnqueueJobRequest {
                kind: sched.task_key.clone(),
                queue_class: schedule_queue_class(&sched.task_key),
                dedup_key: Some(format!("schedule:{}", sched.task_key)),
                priority: 0,
                payload: json!({ "schedule_task_key": sched.task_key }),
                max_attempts: 1,
                created_by_user_id: None,
            })
            .await
        {
            tracing::warn!(
                task_key = %sched.task_key,
                error = %err,
                "failed enqueuing due scheduled job"
            );
        }
    }
    Ok(())
}

pub(super) fn schedule_queue_class(task_key: &str) -> QueueClass {
    match task_key {
        "library_rescan" | "config_backup" | "recycle_bin_cleanup" => QueueClass::DiskIo,
        "rss_sync"
        | "missing_upgrade_sweep"
        | "profile_sync"
        | "prowlarr_sync"
        | "anime_mapping_sync"
        | "metadata_refresh"
        | "collection_sync"
        | "completed_download_handling"
        | "process_delayed_grabs" => QueueClass::ExternalApi,
        _ => QueueClass::Fast,
    }
}
