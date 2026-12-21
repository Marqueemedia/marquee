//! Background job worker loop, lease management, housekeeping handler, and scheduler ticker.
//!
//! Owns queue claiming (`write_tx_retry` + `FOR UPDATE SKIP LOCKED` on Postgres), lease heartbeats,
//! shutdown-vs-user-cancel differentiation, secret redaction on persisted job errors, and
//! [`HousekeepingPruningJobHandler`].
//! Does *not* own job metadata definitions (`spec.rs`) or domain handlers.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration as StdDuration, Instant};

use async_trait::async_trait;
use chrono::{Duration, Utc};
use marquee_db::entities::{
    job_schedules, jobs, media_items, outbox_events, pending_delayed_grabs, version_targets,
};
use marquee_domain::{DelayedGrabState, JobId, JobState, LibraryId, OutboxState, QueueClass};
use marquee_integrations::http::{redact_secrets_in_text, redact_urls_in_text};
use sea_orm::sea_query::{Expr, LockBehavior, LockType, Query};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, DatabaseBackend, EntityTrait,
    QueryFilter, QueryOrder, QuerySelect, Set,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use tracing::Instrument;

use super::spec::{schedule_priority, schedule_queue_class};
use super::types::{EnqueueJobRequest, JobContext, JobHandler};
use super::{JobEngine, advance_schedule_from_payload_in_tx, canonical_schedule_dedup_key};
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::runtime::AppRuntime;

const LEASE_DURATION_SECS: i64 = 60;
const LEASE_RENEW_INTERVAL_SECS: u64 = 20;
const HOUSEKEEPING_BATCH_SIZE: u64 = 500;
const HOUSEKEEPING_JOBS_RETENTION_DAYS: i64 = 14;
const HOUSEKEEPING_OUTBOX_SENT_RETENTION_DAYS: i64 = 14;
const HOUSEKEEPING_OUTBOX_DEAD_RETENTION_DAYS: i64 = 60;
const HOUSEKEEPING_DELAYED_GRABS_RETENTION_DAYS: i64 = 30;
const HOUSEKEEPING_ORPHAN_MEDIA_GRACE_HOURS: i64 = 1;
const HEALTH_NOTIFICATION_INTERVAL_SECS: u64 = 300;

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct HousekeepingPruneSummary {
    pub jobs_pruned: u64,
    pub outbox_sent_pruned: u64,
    pub outbox_dead_pruned: u64,
    pub delayed_grabs_pruned: u64,
    pub orphaned_media_items_pruned: u64,
}

/// Registered `JobHandler` for `JOB_HOUSEKEEPING_PRUNING`.
pub struct HousekeepingPruningJobHandler;

#[async_trait]
impl JobHandler for HousekeepingPruningJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        let summary = ctx.runtime.jobs.prune_housekeeping(&ctx.cancel).await?;
        Ok(Some(json!({
            "jobs_pruned": summary.jobs_pruned,
            "outbox_sent_pruned": summary.outbox_sent_pruned,
            "outbox_dead_pruned": summary.outbox_dead_pruned,
            "delayed_grabs_pruned": summary.delayed_grabs_pruned,
            "orphaned_media_items_pruned": summary.orphaned_media_items_pruned,
            "message": format!(
                "Pruned {} jobs, {} sent + {} dead outbox events, {} delayed grabs, {} orphaned media items",
                summary.jobs_pruned,
                summary.outbox_sent_pruned,
                summary.outbox_dead_pruned,
                summary.delayed_grabs_pruned,
                summary.orphaned_media_items_pruned
            ),
        })))
    }
}

fn redact_job_error(raw: &str) -> String {
    redact_secrets_in_text(&redact_urls_in_text(raw))
}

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

        let recovered_jobs = self
            .db
            .write_tx(|tx| {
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
                                )
                                .await?;
                            }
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
                        error: fail_msg.to_string(),
                    });
                }
            }
            if only_expired {
                tracing::warn!(recovered, "recovered stale running jobs");
            } else {
                tracing::warn!(recovered, "reclaimed in-flight running jobs on startup");
            }
            if any_requeued {
                self.notify.notify_one();
            }
        }
        Ok(recovered)
    }

    /// Delete aged terminal `jobs`, `outbox_events`, and `pending_delayed_grabs` in bounded
    /// 500-row transactions so database tables stay bounded without holding long write locks.
    pub async fn prune_housekeeping(
        &self,
        cancel: &CancellationToken,
    ) -> Result<HousekeepingPruneSummary, CoreError> {
        let now = Utc::now();
        let jobs_cutoff = (now - Duration::days(HOUSEKEEPING_JOBS_RETENTION_DAYS)).fixed_offset();
        let outbox_sent_cutoff =
            (now - Duration::days(HOUSEKEEPING_OUTBOX_SENT_RETENTION_DAYS)).fixed_offset();
        let outbox_dead_cutoff =
            (now - Duration::days(HOUSEKEEPING_OUTBOX_DEAD_RETENTION_DAYS)).fixed_offset();
        let delayed_cutoff =
            (now - Duration::days(HOUSEKEEPING_DELAYED_GRABS_RETENTION_DAYS)).fixed_offset();
        let orphan_cutoff =
            (now - Duration::hours(HOUSEKEEPING_ORPHAN_MEDIA_GRACE_HOURS)).fixed_offset();

        let mut summary = HousekeepingPruneSummary::default();

        // 1. Terminal jobs older than 14 days
        while !cancel.is_cancelled() {
            let deleted = self
                .db
                .write_tx(|tx| {
                    Box::pin(async move {
                        let ids: Vec<i64> = jobs::Entity::find()
                            .select_only()
                            .column(jobs::Column::Id)
                            .filter(jobs::Column::State.is_in([
                                JobState::Succeeded.as_str(),
                                JobState::Failed.as_str(),
                                JobState::Cancelled.as_str(),
                            ]))
                            .filter(
                                Condition::any()
                                    .add(jobs::Column::FinishedAt.lt(jobs_cutoff))
                                    .add(
                                        Condition::all()
                                            .add(jobs::Column::FinishedAt.is_null())
                                            .add(jobs::Column::CreatedAt.lt(jobs_cutoff)),
                                    ),
                            )
                            .order_by_asc(jobs::Column::Id)
                            .limit(HOUSEKEEPING_BATCH_SIZE)
                            .into_tuple::<i64>()
                            .all(tx)
                            .await?;
                        if ids.is_empty() {
                            return Ok::<u64, CoreError>(0);
                        }
                        let res = jobs::Entity::delete_many()
                            .filter(jobs::Column::Id.is_in(ids))
                            .exec(tx)
                            .await?;
                        Ok(res.rows_affected)
                    })
                })
                .await?;
            summary.jobs_pruned += deleted;
            if deleted < HOUSEKEEPING_BATCH_SIZE {
                break;
            }
        }

        // 2. Sent outbox events older than 14 days
        while !cancel.is_cancelled() {
            let deleted = self
                .db
                .write_tx(|tx| {
                    Box::pin(async move {
                        let ids: Vec<i64> = outbox_events::Entity::find()
                            .select_only()
                            .column(outbox_events::Column::Id)
                            .filter(outbox_events::Column::State.eq(OutboxState::Sent.as_str()))
                            .filter(outbox_events::Column::CreatedAt.lt(outbox_sent_cutoff))
                            .order_by_asc(outbox_events::Column::Id)
                            .limit(HOUSEKEEPING_BATCH_SIZE)
                            .into_tuple::<i64>()
                            .all(tx)
                            .await?;
                        if ids.is_empty() {
                            return Ok::<u64, CoreError>(0);
                        }
                        let res = outbox_events::Entity::delete_many()
                            .filter(outbox_events::Column::Id.is_in(ids))
                            .exec(tx)
                            .await?;
                        Ok(res.rows_affected)
                    })
                })
                .await?;
            summary.outbox_sent_pruned += deleted;
            if deleted < HOUSEKEEPING_BATCH_SIZE {
                break;
            }
        }

        // 3. Dead outbox events older than 60 days
        while !cancel.is_cancelled() {
            let deleted = self
                .db
                .write_tx(|tx| {
                    Box::pin(async move {
                        let ids: Vec<i64> = outbox_events::Entity::find()
                            .select_only()
                            .column(outbox_events::Column::Id)
                            .filter(outbox_events::Column::State.eq(OutboxState::Dead.as_str()))
                            .filter(outbox_events::Column::CreatedAt.lt(outbox_dead_cutoff))
                            .order_by_asc(outbox_events::Column::Id)
                            .limit(HOUSEKEEPING_BATCH_SIZE)
                            .into_tuple::<i64>()
                            .all(tx)
                            .await?;
                        if ids.is_empty() {
                            return Ok::<u64, CoreError>(0);
                        }
                        let res = outbox_events::Entity::delete_many()
                            .filter(outbox_events::Column::Id.is_in(ids))
                            .exec(tx)
                            .await?;
                        Ok(res.rows_affected)
                    })
                })
                .await?;
            summary.outbox_dead_pruned += deleted;
            if deleted < HOUSEKEEPING_BATCH_SIZE {
                break;
            }
        }

        // 4. Terminal pending_delayed_grabs older than 30 days
        while !cancel.is_cancelled() {
            let deleted = self
                .db
                .write_tx(|tx| {
                    Box::pin(async move {
                        let ids: Vec<i64> = pending_delayed_grabs::Entity::find()
                            .select_only()
                            .column(pending_delayed_grabs::Column::Id)
                            .filter(pending_delayed_grabs::Column::State.is_in([
                                DelayedGrabState::Grabbed.as_str(),
                                DelayedGrabState::Superseded.as_str(),
                                DelayedGrabState::Cancelled.as_str(),
                            ]))
                            .filter(pending_delayed_grabs::Column::UpdatedAt.lt(delayed_cutoff))
                            .order_by_asc(pending_delayed_grabs::Column::Id)
                            .limit(HOUSEKEEPING_BATCH_SIZE)
                            .into_tuple::<i64>()
                            .all(tx)
                            .await?;
                        if ids.is_empty() {
                            return Ok::<u64, CoreError>(0);
                        }
                        let res = pending_delayed_grabs::Entity::delete_many()
                            .filter(pending_delayed_grabs::Column::Id.is_in(ids))
                            .exec(tx)
                            .await?;
                        Ok(res.rows_affected)
                    })
                })
                .await?;
            summary.delayed_grabs_pruned += deleted;
            if deleted < HOUSEKEEPING_BATCH_SIZE {
                break;
            }
        }

        // 5. Orphaned media_items (zero version_targets) older than 1 hour
        while !cancel.is_cancelled() {
            let deleted = self
                .db
                .write_tx(|tx| {
                    Box::pin(async move {
                        use sea_orm::sea_query::ExprTrait;

                        let mut has_target = Query::select();
                        has_target
                            .expr(Expr::val(1))
                            .from(version_targets::Entity)
                            .and_where(
                                Expr::col((
                                    version_targets::Entity,
                                    version_targets::Column::MediaItemId,
                                ))
                                .equals((media_items::Entity, media_items::Column::Id)),
                            );
                        let ids: Vec<i64> = media_items::Entity::find()
                            .select_only()
                            .column(media_items::Column::Id)
                            .filter(media_items::Column::UpdatedAt.lt(orphan_cutoff))
                            .filter(Expr::exists(has_target).not())
                            .order_by_asc(media_items::Column::Id)
                            .limit(HOUSEKEEPING_BATCH_SIZE)
                            .into_tuple::<i64>()
                            .all(tx)
                            .await?;
                        if ids.is_empty() {
                            return Ok::<u64, CoreError>(0);
                        }
                        let res = media_items::Entity::delete_many()
                            .filter(media_items::Column::Id.is_in(ids))
                            .exec(tx)
                            .await?;
                        Ok(res.rows_affected)
                    })
                })
                .await?;
            summary.orphaned_media_items_pruned += deleted;
            if deleted < HOUSEKEEPING_BATCH_SIZE {
                break;
            }
        }

        Ok(summary)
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
            let mut health_tick =
                tokio::time::interval(StdDuration::from_secs(HEALTH_NOTIFICATION_INTERVAL_SECS));
            health_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            // Skip immediate boot tick so startup finishes before health alert evaluation.
            health_tick.tick().await;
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
                    _ = health_tick.tick() => {
                        if let Err(err) = sched_rt.system.check_health_and_notify().await {
                            tracing::warn!(error = ?err, "periodic health notification check failed");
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
            .write_tx_retry(|tx| {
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

        let user_cancel = CancellationToken::new();
        let cancel = user_cancel.child_token();
        self.active_cancellations
            .write()
            .await
            .insert(job_id, user_cancel.clone());
        if self.pending_cancellations.remove(&job_id).await.is_some() {
            user_cancel.cancel();
        }
        // Propagate server shutdown into `cancel` without marking `user_cancel`, so graceful
        // shutdown cleanly requeues interrupted jobs without burning attempts or advancing schedules.
        let shutdown_triggered = Arc::new(AtomicBool::new(false));
        let shutdown_bridge = {
            let shutdown_tok = runtime.shutdown.clone();
            let exec_cancel = cancel.clone();
            let triggered = shutdown_triggered.clone();
            tokio::spawn(async move {
                tokio::select! {
                    biased;
                    _ = exec_cancel.cancelled() => {}
                    _ = shutdown_tok.cancelled() => {
                        if !exec_cancel.is_cancelled() {
                            triggered.store(true, Ordering::SeqCst);
                            exec_cancel.cancel();
                        }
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
        let exec_handle = tokio::spawn(
            async move {
                if let Some(handler) = custom_handler {
                    handler.handle(ctx).await
                } else {
                    anyhow::bail!("Unknown job kind '{missing_kind}' (no handler registered)")
                }
            }
            .instrument(job_span),
        );

        let outcome = match exec_handle.await {
            Ok(res) => res,
            Err(join_err) => Err(anyhow::anyhow!("Job task panicked: {join_err}")),
        };

        heartbeat_handle.abort();
        shutdown_bridge.abort();
        self.active_cancellations.write().await.remove(&job_id);
        self.pending_cancellations.invalidate(&job_id).await;

        let duration_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
        let finished_at = Utc::now().fixed_offset();
        let user_cancelled = user_cancel.is_cancelled();
        let shutdown_interrupted = !user_cancelled && shutdown_triggered.load(Ordering::SeqCst);
        let cancelled = cancel.is_cancelled();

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
                let msg = val
                    .as_ref()
                    .and_then(|v| v.get("message").and_then(Value::as_str))
                    .map(str::to_string);
                let rjson = val.as_ref().and_then(|v| serde_json::to_string(v).ok());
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
                } else if cancelled {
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
                } else if cancelled {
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

async fn enqueue_due_schedules(runtime: &Arc<AppRuntime>) -> Result<(), CoreError> {
    let now = Utc::now().fixed_offset();
    let due = job_schedules::Entity::find()
        .filter(job_schedules::Column::Enabled.eq(true))
        .filter(job_schedules::Column::NextRunAt.lte(now))
        .all(runtime.db.read().conn())
        .await?;

    if due.is_empty() {
        return Ok(());
    }

    // Pre-check active queued/running dedup keys on ReadDb to avoid repetitive
    // unique-violation rollback churn on PostgreSQL every 15s while a job is still running.
    let candidate_keys: Vec<String> = due
        .iter()
        .map(|s| canonical_schedule_dedup_key(&s.task_key))
        .collect();
    let active_keys: HashSet<String> = jobs::Entity::find()
        .select_only()
        .column(jobs::Column::DedupKey)
        .filter(jobs::Column::State.is_in([JobState::Queued.as_str(), JobState::Running.as_str()]))
        .filter(jobs::Column::DedupKey.is_in(candidate_keys))
        .into_tuple::<Option<String>>()
        .all(runtime.db.read().conn())
        .await?
        .into_iter()
        .flatten()
        .collect();

    for sched in due {
        let dedup_key = canonical_schedule_dedup_key(&sched.task_key);
        if active_keys.contains(&dedup_key) {
            continue;
        }
        if let Err(err) = runtime
            .jobs
            .enqueue(EnqueueJobRequest {
                kind: sched.task_key.clone(),
                queue_class: schedule_queue_class(&sched.task_key),
                dedup_key: Some(dedup_key),
                priority: schedule_priority(&sched.task_key),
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
