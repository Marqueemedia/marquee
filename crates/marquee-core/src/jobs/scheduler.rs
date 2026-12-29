//! Background schedule ticker, `job_schedules` advancement, and independent health check loop.
//!
//! Owns `advance_schedule_from_payload_in_tx`, `enqueue_due_schedules`, and spawning the
//! scheduler/lease-reaper loop plus the decoupled health notification loop.
//! Does *not* own job claiming/execution (`jobs::worker`) or housekeeping (`jobs::housekeeping`).
//! Invariants: health evaluation runs on its own task so slow filesystem stats (e.g. NFS) never
//! stall job scheduling, stale-lease recovery, or graceful shutdown.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration as StdDuration;

use chrono::{Duration, Utc};
use marquee_db::entities::{job_schedules, jobs};
use marquee_domain::JobState;
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, QuerySelect, Set};
use serde_json::{Value, json};

use super::spec::{canonical_schedule_dedup_key, schedule_priority, schedule_queue_class};
use super::types::{EnqueueJobRequest, redact_job_error};
use crate::error::CoreError;
use crate::runtime::AppRuntime;

const HEALTH_NOTIFICATION_INTERVAL_SECS: u64 = 300;

/// Advances the `job_schedules` row referenced by `payload_json.schedule_task_key` (if any).
/// Clears `last_duration_ms` when no duration is provided so stale prior run timings never persist.
pub(super) async fn advance_schedule_from_payload_in_tx(
    tx: &DatabaseTransaction,
    payload_json: &str,
    now_fixed: chrono::DateTime<chrono::FixedOffset>,
    status: &str,
    message: Option<String>,
    duration_ms: Option<i64>,
) -> Result<(), CoreError> {
    let payload: Value = serde_json::from_str(payload_json).unwrap_or(Value::Null);
    let Some(sk) = payload
        .get("schedule_task_key")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return Ok(());
    };
    if let Some(sched) = job_schedules::Entity::find_by_id(sk).one(tx).await? {
        let next_run = (Utc::now() + Duration::seconds(i64::from(sched.interval_secs.max(15))))
            .fixed_offset();
        let mut active: job_schedules::ActiveModel = sched.into();
        active.last_run_at = Set(Some(now_fixed));
        active.next_run_at = Set(next_run);
        active.last_status = Set(Some(status.to_string()));
        active.last_message = Set(message.map(|m| redact_job_error(&m)));
        active.last_duration_ms = Set(duration_ms);
        active.update(tx).await?;
    }
    Ok(())
}

/// Spawns the schedule/lease-reaper loop and a decoupled health-notification loop.
pub(super) fn spawn_scheduler_loops(runtime: &Arc<AppRuntime>) {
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

    // Run health checks in an independent task so slow disk/NFS stats cannot block scheduling
    // or stale-lease recovery.
    let health_rt = runtime.clone();
    runtime.tasks.spawn(async move {
        let mut health_tick =
            tokio::time::interval(StdDuration::from_secs(HEALTH_NOTIFICATION_INTERVAL_SECS));
        health_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Skip immediate boot tick so startup finishes before health alert evaluation.
        health_tick.tick().await;
        loop {
            tokio::select! {
                _ = health_rt.shutdown.cancelled() => break,
                _ = health_tick.tick() => {
                    if let Err(err) = health_rt.system.check_health_and_notify().await {
                        tracing::warn!(error = ?err, "periodic health notification check failed");
                    }
                }
            }
        }
    });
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
