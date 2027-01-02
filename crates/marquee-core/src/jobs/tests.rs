//! Unit and regression tests for `jobs` (`JobEngine`, worker lifecycle, redaction, and parity).
//!
//! Covers cancellation, stale-lease recovery token isolation (H-1), shutdown completion/panic
//! handling (H-2), secret redaction in results/progress/errors (H-3), and `ALL_JOB_SPECS` handler
//! bijection (H-4).

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration as StdDuration;

use async_trait::async_trait;
use chrono::{Duration, Utc};
use marquee_db::entities::{job_schedules, jobs, outbox_events, pending_delayed_grabs};
use marquee_domain::{JobId, JobState, OutboxState, QueueClass};
use sea_orm::{ActiveModelTrait, EntityTrait, PaginatorTrait, Set};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::crypto::SecretKey;
use crate::events::DomainEvent;
use crate::runtime::AppRuntime;

#[test]
fn schedule_queue_class_maps_disk_external_and_fast_tasks() {
    assert_eq!(schedule_queue_class("library_rescan"), QueueClass::DiskIo);
    assert_eq!(schedule_queue_class("config_backup"), QueueClass::DiskIo);
    assert_eq!(
        schedule_queue_class("completed_download_handling"),
        QueueClass::DiskIo
    );
    assert_eq!(
        schedule_queue_class("metadata_refresh"),
        QueueClass::ExternalApi
    );
    assert_eq!(
        schedule_queue_class("collection_sync"),
        QueueClass::ExternalApi
    );
    assert_eq!(schedule_queue_class("session_cleanup"), QueueClass::Fast);
    assert_eq!(
        schedule_queue_class("housekeeping_pruning"),
        QueueClass::Fast
    );
}

#[test]
fn canonical_dedup_keys_align_across_schedules_and_routes() {
    assert_eq!(
        canonical_schedule_dedup_key("completed_download_handling"),
        DEDUP_CDH
    );
    assert_eq!(canonical_schedule_dedup_key("rss_sync"), DEDUP_RSS_SYNC);
    assert_eq!(
        canonical_schedule_dedup_key("library_rescan"),
        DEDUP_LIBRARY_SCAN_ALL
    );
    assert_eq!(
        canonical_schedule_dedup_key("library_scan_all"),
        DEDUP_LIBRARY_SCAN_ALL
    );
    assert_eq!(target_search_dedup_key(42), "target_search:42");
    assert_eq!(library_scan_dedup_key(7), "scan:library:7");
    assert!(schedule_priority("completed_download_handling") > schedule_priority("collection_sync"));
    assert!(schedule_priority("process_delayed_grabs") > schedule_priority("profile_sync"));
}

async fn temp_runtime() -> (TempDir, Arc<AppRuntime>) {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("jobs_unit.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());
    let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
    let key = Arc::new(SecretKey::ephemeral_for_tests());
    let rt = Arc::new(AppRuntime::new(pools, key));
    (dir, rt)
}

#[tokio::test]
async fn all_job_specs_match_registered_runtime_handlers() {
    let (_dir, rt) = temp_runtime().await;
    let spec_kinds: BTreeSet<String> = ALL_JOB_SPECS.iter().map(|s| s.kind.to_string()).collect();
    let registered: BTreeSet<String> = rt.jobs.registered_handler_kinds().await.into_iter().collect();
    let missing_handlers: Vec<_> = spec_kinds.difference(&registered).collect();
    let unregistered_specs: Vec<_> = registered.difference(&spec_kinds).collect();
    assert!(
        missing_handlers.is_empty() && unregistered_specs.is_empty(),
        "ALL_JOB_SPECS <-> AppRuntime handler mismatch: missing_handlers={missing_handlers:?}, unregistered_specs={unregistered_specs:?}"
    );
}

#[tokio::test]
async fn cancel_queued_scheduled_job_advances_schedule_next_run_at() {
    let (_dir, rt) = temp_runtime().await;
    let past = (Utc::now() - Duration::minutes(10)).fixed_offset();
    rt.db
        .write_tx(|tx| {
            Box::pin(async move {
                let sched = job_schedules::Entity::find_by_id("rss_sync")
                    .one(tx)
                    .await?
                    .unwrap();
                let mut am: job_schedules::ActiveModel = sched.into();
                am.next_run_at = Set(past);
                am.last_duration_ms = Set(Some(1234));
                am.update(tx).await?;
                Ok::<(), CoreError>(())
            })
        })
        .await
        .unwrap();

    let enqueued = rt.jobs.trigger_schedule_now("rss_sync", None).await.unwrap();
    assert_eq!(
        rt.jobs
            .get(enqueued.job_id)
            .await
            .unwrap()
            .dedup_key
            .as_deref(),
        Some(DEDUP_RSS_SYNC)
    );
    let (cancelled, cancelled_now) = rt.jobs.cancel_with_outcome(enqueued.job_id).await.unwrap();
    assert!(cancelled_now);
    assert_eq!(cancelled.state, JobState::Cancelled);

    // Cancelling an already-terminal job reports cancelled_now = false.
    let (_again, cancelled_again) = rt.jobs.cancel_with_outcome(enqueued.job_id).await.unwrap();
    assert!(!cancelled_again);

    let sched = job_schedules::Entity::find_by_id("rss_sync")
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert!(
        sched.next_run_at.with_timezone(&Utc) > Utc::now() + Duration::seconds(60),
        "cancelling queued scheduled job must advance next_run_at"
    );
    assert_eq!(
        sched.last_duration_ms, None,
        "cancelling queued job must clear stale last_duration_ms"
    );
}

#[tokio::test]
async fn startup_recovery_reclaims_unexpired_running_jobs_and_advances_schedule() {
    let (_dir, rt) = temp_runtime().await;
    let now = Utc::now().fixed_offset();
    let future_lease = (Utc::now() + Duration::minutes(5)).fixed_offset();
    let past = (Utc::now() - Duration::minutes(10)).fixed_offset();

    let (retryable_id, single_attempt_id) = rt
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                let sched = job_schedules::Entity::find_by_id("config_backup")
                    .one(tx)
                    .await?
                    .unwrap();
                let mut am: job_schedules::ActiveModel = sched.into();
                am.next_run_at = Set(past);
                am.update(tx).await?;

                let j1 = jobs::ActiveModel {
                    kind: Set("session_cleanup".to_string()),
                    queue_class: Set("fast".to_string()),
                    dedup_key: Set(None),
                    priority: Set(0),
                    payload_json: Set("{}".to_string()),
                    state: Set(JobState::Running.as_str().to_string()),
                    progress_current: Set(0),
                    progress_total: Set(0),
                    progress_message: Set(None),
                    result_json: Set(None),
                    error_message: Set(None),
                    attempts: Set(1),
                    max_attempts: Set(3),
                    run_after: Set(now),
                    leased_until: Set(Some(future_lease)),
                    created_by_user_id: Set(None),
                    created_at: Set(now),
                    started_at: Set(Some(now)),
                    finished_at: Set(None),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                let j2 = jobs::ActiveModel {
                    kind: Set("config_backup".to_string()),
                    queue_class: Set("disk_io".to_string()),
                    dedup_key: Set(Some(DEDUP_CONFIG_BACKUP.to_string())),
                    priority: Set(0),
                    payload_json: Set(json!({ "schedule_task_key": "config_backup" }).to_string()),
                    state: Set(JobState::Running.as_str().to_string()),
                    progress_current: Set(0),
                    progress_total: Set(0),
                    progress_message: Set(None),
                    result_json: Set(None),
                    error_message: Set(None),
                    attempts: Set(1),
                    max_attempts: Set(1),
                    run_after: Set(now),
                    leased_until: Set(Some(future_lease)),
                    created_by_user_id: Set(None),
                    created_at: Set(now),
                    started_at: Set(Some(now)),
                    finished_at: Set(None),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                Ok::<(i64, i64), CoreError>((j1.id, j2.id))
            })
        })
        .await
        .unwrap();

    assert_eq!(rt.jobs.recover_stale_leases().await.unwrap(), 0);
    assert_eq!(rt.jobs.recover_all_in_flight_on_startup().await.unwrap(), 2);

    assert_eq!(
        rt.jobs.get(JobId::new(retryable_id)).await.unwrap().state,
        JobState::Queued
    );
    assert_eq!(
        rt.jobs.get(JobId::new(single_attempt_id)).await.unwrap().state,
        JobState::Failed
    );
    let sched = job_schedules::Entity::find_by_id("config_backup")
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert!(
        sched.next_run_at.with_timezone(&Utc) > Utc::now() + Duration::hours(1),
        "reaping single-attempt scheduled job must advance next_run_at"
    );
}

#[tokio::test]
async fn housekeeping_pruning_deletes_old_terminal_rows_and_preserves_recent() {
    let (_dir, rt) = temp_runtime().await;
    let now = Utc::now().fixed_offset();
    let old_20d = (Utc::now() - Duration::days(20)).fixed_offset();
    let old_70d = (Utc::now() - Duration::days(70)).fixed_offset();

    rt.db
        .write_tx(|tx| {
            Box::pin(async move {
                for (ts, state) in [
                    (old_20d, "succeeded"),
                    (now, "succeeded"),
                    (old_20d, "queued"),
                ] {
                    jobs::ActiveModel {
                        kind: Set("session_cleanup".to_string()),
                        queue_class: Set("fast".to_string()),
                        dedup_key: Set(None),
                        priority: Set(0),
                        payload_json: Set("{}".to_string()),
                        state: Set(state.to_string()),
                        progress_current: Set(0),
                        progress_total: Set(0),
                        progress_message: Set(None),
                        result_json: Set(None),
                        error_message: Set(None),
                        attempts: Set(1),
                        max_attempts: Set(1),
                        run_after: Set(ts),
                        leased_until: Set(None),
                        created_by_user_id: Set(None),
                        created_at: Set(ts),
                        started_at: Set(Some(ts)),
                        finished_at: Set((state != "queued").then_some(ts)),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                }

                for (ts, state) in [
                    (old_20d, OutboxState::Sent.as_str()),
                    (now, OutboxState::Sent.as_str()),
                    (old_70d, OutboxState::Dead.as_str()),
                    (old_20d, OutboxState::Dead.as_str()),
                ] {
                    outbox_events::ActiveModel {
                        topic: Set("test".to_string()),
                        dedup_key: Set(None),
                        payload_json: Set("{}".to_string()),
                        state: Set(state.to_string()),
                        attempts: Set(1),
                        next_attempt_at: Set(ts),
                        leased_until: Set(None),
                        last_error: Set(None),
                        created_at: Set(ts),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                }

                let _ = pending_delayed_grabs::Entity::find().count(tx).await?;
                Ok::<(), CoreError>(())
            })
        })
        .await
        .unwrap();

    let summary = rt
        .jobs
        .prune_housekeeping(&CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(summary.jobs_pruned, 1);
    assert_eq!(summary.outbox_sent_pruned, 1);
    assert_eq!(summary.outbox_dead_pruned, 1);
    assert_eq!(summary.delayed_grabs_pruned, 0);

    assert_eq!(
        jobs::Entity::find().count(rt.db.read().conn()).await.unwrap(),
        2
    );
    assert_eq!(
        outbox_events::Entity::find()
            .count(rt.db.read().conn())
            .await
            .unwrap(),
        2
    );
}

struct CooperativeCancelOkHandler;
#[async_trait]
impl JobHandler for CooperativeCancelOkHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        ctx.cancel.cancel();
        Ok(Some(json!({ "partial": true })))
    }
}

#[tokio::test]
async fn handler_returning_ok_after_cancellation_records_cancelled_state() {
    let (_dir, rt) = temp_runtime().await;
    rt.jobs
        .register_handler("coop_cancel_test", Arc::new(CooperativeCancelOkHandler))
        .await;
    let enq = rt
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: "coop_cancel_test".to_string(),
            queue_class: QueueClass::Fast,
            dedup_key: None,
            priority: 0,
            payload: json!({}),
            max_attempts: 1,
            created_by_user_id: None,
        })
        .await
        .unwrap();
    rt.jobs.dispatch_due_once(&rt).await.unwrap();
    let view = wait_job_terminal(&rt, enq.job_id).await;
    assert!(rt.shutdown_gracefully(StdDuration::from_secs(5)).await);

    assert_eq!(view.state, JobState::Cancelled);
    assert_eq!(view.result, Some(json!({ "partial": true })));
}

struct WaitForShutdownHandler(Arc<tokio::sync::Notify>);
#[async_trait]
impl JobHandler for WaitForShutdownHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        self.0.notify_one();
        ctx.cancel.cancelled().await;
        anyhow::bail!("interrupted by shutdown")
    }
}

#[tokio::test]
async fn shutdown_requeues_running_job_without_burning_attempts_or_advancing_schedule() {
    let (_dir, rt) = temp_runtime().await;
    let started_notify = Arc::new(tokio::sync::Notify::new());
    rt.jobs
        .register_handler(
            "rss_sync",
            Arc::new(WaitForShutdownHandler(started_notify.clone())),
        )
        .await;

    let past = (Utc::now() - Duration::minutes(10)).fixed_offset();
    rt.db
        .write_tx(|tx| {
            Box::pin(async move {
                let sched = job_schedules::Entity::find_by_id("rss_sync")
                    .one(tx)
                    .await?
                    .unwrap();
                let mut am: job_schedules::ActiveModel = sched.into();
                am.next_run_at = Set(past);
                am.update(tx).await?;
                Ok::<(), CoreError>(())
            })
        })
        .await
        .unwrap();

    let enq = rt.jobs.trigger_schedule_now("rss_sync", None).await.unwrap();
    rt.jobs.dispatch_due_once(&rt).await.unwrap();
    started_notify.notified().await;

    assert!(rt.shutdown_gracefully(StdDuration::from_secs(5)).await);

    let view = rt.jobs.get(enq.job_id).await.unwrap();
    assert_eq!(view.state, JobState::Queued);
    assert_eq!(view.attempts, 0);
    assert!(view.error_message.is_none());

    let sched = job_schedules::Entity::find_by_id("rss_sync")
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert!(sched.next_run_at.with_timezone(&Utc) < Utc::now());
}

struct OkOnShutdownHandler(Arc<tokio::sync::Notify>);
#[async_trait]
impl JobHandler for OkOnShutdownHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        self.0.notify_one();
        ctx.cancel.cancelled().await;
        Ok(Some(json!({ "committed": true })))
    }
}

#[tokio::test]
async fn handler_returning_ok_during_shutdown_preserves_succeeded_result() {
    let (_dir, rt) = temp_runtime().await;
    let started = Arc::new(tokio::sync::Notify::new());
    rt.jobs
        .register_handler("ok_on_shutdown", Arc::new(OkOnShutdownHandler(started.clone())))
        .await;
    let enq = rt
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: "ok_on_shutdown".to_string(),
            queue_class: QueueClass::Fast,
            dedup_key: None,
            priority: 0,
            payload: json!({}),
            max_attempts: 1,
            created_by_user_id: None,
        })
        .await
        .unwrap();
    rt.jobs.dispatch_due_once(&rt).await.unwrap();
    started.notified().await;
    assert!(rt.shutdown_gracefully(StdDuration::from_secs(5)).await);

    let view = rt.jobs.get(enq.job_id).await.unwrap();
    assert_eq!(view.state, JobState::Succeeded);
    assert_eq!(view.result, Some(json!({ "committed": true })));
}

struct PanickingHandler;
#[async_trait]
impl JobHandler for PanickingHandler {
    async fn handle(&self, _ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        panic!("boom-secret-https://u:pw@host/?apikey=panicsecret999")
    }
}

async fn wait_job_terminal(rt: &AppRuntime, job_id: JobId) -> JobView {
    let deadline = tokio::time::Instant::now() + StdDuration::from_secs(5);
    loop {
        let view = rt.jobs.get(job_id).await.unwrap();
        if matches!(
            view.state,
            JobState::Succeeded | JobState::Failed | JobState::Cancelled
        ) {
            return view;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for job {job_id} to reach terminal state (last state: {:?})",
            view.state
        );
        tokio::time::sleep(StdDuration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn panicking_handler_fails_instead_of_requeueing_as_shutdown() {
    let (_dir, rt) = temp_runtime().await;
    rt.jobs
        .register_handler("panic_test", Arc::new(PanickingHandler))
        .await;
    let enq = rt
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: "panic_test".to_string(),
            queue_class: QueueClass::Fast,
            dedup_key: None,
            priority: 0,
            payload: json!({}),
            max_attempts: 1,
            created_by_user_id: None,
        })
        .await
        .unwrap();
    rt.jobs.dispatch_due_once(&rt).await.unwrap();
    let view = wait_job_terminal(&rt, enq.job_id).await;
    assert!(rt.shutdown_gracefully(StdDuration::from_secs(5)).await);

    assert_eq!(view.state, JobState::Failed);
    let err_msg = view.error_message.unwrap_or_default();
    assert!(err_msg.contains("panicked"));
    assert!(!err_msg.contains("panicsecret999"));
}

struct SecretLeakingHandler;
#[async_trait]
impl JobHandler for SecretLeakingHandler {
    async fn handle(&self, _ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        anyhow::bail!(
            "Upstream failed at https://admin:topsecret@indexer.local/api?apikey=supersecret12345"
        )
    }
}

#[tokio::test]
async fn failing_job_redacts_secrets_in_error_message_and_schedule_last_message() {
    let (_dir, rt) = temp_runtime().await;
    rt.jobs
        .register_handler("rss_sync", Arc::new(SecretLeakingHandler))
        .await;

    let enq = rt.jobs.trigger_schedule_now("rss_sync", None).await.unwrap();
    rt.jobs.dispatch_due_once(&rt).await.unwrap();
    let view = wait_job_terminal(&rt, enq.job_id).await;
    assert!(rt.shutdown_gracefully(StdDuration::from_secs(5)).await);

    assert_eq!(view.state, JobState::Failed);
    let err_msg = view.error_message.unwrap_or_default();
    assert!(
        !err_msg.contains("topsecret") && !err_msg.contains("supersecret12345"),
        "job error_message leaked secrets: {err_msg}"
    );

    let sched = job_schedules::Entity::find_by_id("rss_sync")
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    let last_msg = sched.last_message.unwrap_or_default();
    assert!(
        !last_msg.contains("topsecret") && !last_msg.contains("supersecret12345"),
        "job_schedules.last_message leaked secrets: {last_msg}"
    );
}

struct SecretInOkResultAndProgressHandler;
#[async_trait]
impl JobHandler for SecretInOkResultAndProgressHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        ctx.report_progress(
            1,
            1,
            Some("Fetched https://u:progpass@example.com/?apikey=progsecret123".to_string()),
        )
        .await?;
        Ok(Some(json!({
            "message": "Done with https://u:msgpass@example.com/?apikey=msgsecret456",
            "errors": ["https://u:arrpass@example.com/?token=arrsecret789"],
            "api_key": "raw-api-key-should-be-redacted"
        })))
    }
}

#[tokio::test]
async fn ok_result_and_progress_redact_secrets_in_db_and_sse() {
    let (_dir, rt) = temp_runtime().await;
    let mut rx = rt.events.subscribe();
    rt.jobs
        .register_handler("rss_sync", Arc::new(SecretInOkResultAndProgressHandler))
        .await;

    let enq = rt.jobs.trigger_schedule_now("rss_sync", None).await.unwrap();
    rt.jobs.dispatch_due_once(&rt).await.unwrap();
    let view = wait_job_terminal(&rt, enq.job_id).await;
    assert!(rt.shutdown_gracefully(StdDuration::from_secs(5)).await);

    assert_eq!(view.state, JobState::Succeeded);
    let prog = view.progress_message.unwrap_or_default();
    assert!(
        !prog.contains("progpass") && !prog.contains("progsecret123"),
        "progress_message leaked secrets: {prog}"
    );
    let res_str = serde_json::to_string(&view.result).unwrap();
    for needle in [
        "msgpass",
        "msgsecret456",
        "arrpass",
        "arrsecret789",
        "raw-api-key-should-be-redacted",
    ] {
        assert!(
            !res_str.contains(needle),
            "result_json leaked secret '{needle}': {res_str}"
        );
    }

    let mut saw_progress = false;
    while let Ok(ev) = rx.try_recv() {
        if let DomainEvent::JobProgress { message: Some(m), .. } = ev {
            saw_progress = true;
            assert!(!m.contains("progpass") && !m.contains("progsecret123"));
        }
    }
    assert!(saw_progress);
}

#[tokio::test]
async fn stale_lease_recovery_cancels_attempt_1_without_removing_attempt_2_token() {
    let (_dir, rt) = temp_runtime().await;
    let job_id = JobId::new(9001);
    let now = Utc::now().fixed_offset();
    let expired_lease = (Utc::now() - Duration::minutes(2)).fixed_offset();
    rt.db
        .write_tx(|tx| {
            Box::pin(async move {
                jobs::ActiveModel {
                    id: Set(job_id.as_i64()),
                    kind: Set("session_cleanup".to_string()),
                    queue_class: Set("fast".to_string()),
                    dedup_key: Set(None),
                    priority: Set(0),
                    payload_json: Set("{}".to_string()),
                    state: Set(JobState::Running.as_str().to_string()),
                    progress_current: Set(0),
                    progress_total: Set(0),
                    progress_message: Set(None),
                    result_json: Set(None),
                    error_message: Set(None),
                    attempts: Set(1),
                    max_attempts: Set(3),
                    run_after: Set(now),
                    leased_until: Set(Some(expired_lease)),
                    created_by_user_id: Set(None),
                    created_at: Set(now),
                    started_at: Set(Some(now)),
                    finished_at: Set(None),
                }
                .insert(tx)
                .await?;
                Ok::<(), CoreError>(())
            })
        })
        .await
        .unwrap();

    let u1 = CancellationToken::new();
    let e1 = u1.child_token();
    rt.jobs.active_cancellations.write().await.insert(
        job_id,
        ActiveJobCancel {
            attempt: 1,
            user_cancel: u1.clone(),
            exec_cancel: e1.clone(),
        },
    );

    assert_eq!(rt.jobs.recover_stale_leases().await.unwrap(), 1);
    assert!(e1.is_cancelled(), "attempt 1 exec_cancel must be cancelled");
    assert!(!u1.is_cancelled(), "user_cancel must remain untouched");

    // Simulate attempt 2 replacing the map entry before attempt 1 cleans up.
    let u2 = CancellationToken::new();
    let e2 = u2.child_token();
    rt.jobs.active_cancellations.write().await.insert(
        job_id,
        ActiveJobCancel {
            attempt: 2,
            user_cancel: u2.clone(),
            exec_cancel: e2.clone(),
        },
    );
    {
        let mut active = rt.jobs.active_cancellations.write().await;
        if active.get(&job_id).is_some_and(|e| e.attempt == 1) {
            active.remove(&job_id);
        }
    }
    assert!(
        rt.jobs.active_cancellations.read().await.contains_key(&job_id),
        "attempt 1 cleanup must not remove attempt 2 token"
    );
}
