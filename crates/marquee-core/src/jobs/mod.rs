//! Persistent background job queue, scheduler, and declarative [`JobSpec`] registry.
//!
//! Owns [`JobEngine`], deduplicated enqueue/cancel lifecycle, schedule triggering/sync, and
//! [`JobSpec`] metadata (queue class, priority, dedup keys, RBAC visibility).
//! Does *not* own domain-specific handler implementations (each domain registers its `JobHandler`
//! in `runtime.rs`).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration as StdDuration;

use chrono::{Duration, Utc};
use marquee_db::entities::{job_schedules, jobs};
use marquee_db::{DbPools, PageRequest, Paginated};
use marquee_domain::{JobId, JobState, UserId};
use moka::future::Cache;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, PaginatorTrait, QueryFilter,
    QueryOrder, QuerySelect, Set,
};
use serde_json::{Value, json};
use tokio::sync::{Notify, RwLock};
use tokio_util::sync::CancellationToken;

use crate::error::{CoreError, is_unique_violation};
use crate::events::{DomainEvent, EventBus};

mod spec;
mod types;
mod worker;

pub use spec::{
    ALL_JOB_SPECS, DEDUP_ANIME_MAPPING_SYNC, DEDUP_AUDIT_LOG_PRUNING, DEDUP_CDH,
    DEDUP_COLLECTION_SYNC, DEDUP_CONFIG_BACKUP, DEDUP_HOUSEKEEPING_PRUNING,
    DEDUP_IMDB_RATINGS_SYNC, DEDUP_IMPORT_LIST_SYNC_ALL, DEDUP_LIBRARY_SCAN_ALL,
    DEDUP_MDBLIST_RATINGS_SYNC, DEDUP_MDBLIST_WATCHLIST_SYNC, DEDUP_METADATA_REFRESH,
    DEDUP_MISSING_UPGRADE_SWEEP, DEDUP_PLEX_WATCHLIST_SYNC, DEDUP_PROCESS_DELAYED_GRABS,
    DEDUP_PROFILE_SYNC, DEDUP_PROWLARR_SYNC, DEDUP_RECYCLE_BIN_CLEANUP, DEDUP_RSS_SYNC,
    DEDUP_SESSION_CLEANUP, DEDUP_TRAKT_WATCHLIST_SYNC, JOB_HOUSEKEEPING_PRUNING, JobSpec,
    JobVisibility, canonical_schedule_dedup_key, find_job_spec, is_library_job_kind,
    is_queue_job_kind, job_visibility, schedule_priority, schedule_queue_class,
};
pub use types::{
    EnqueueJobRequest, EnqueueJobResult, JobContext, JobHandler, JobScheduleView, JobView,
};
pub use worker::{HousekeepingPruneSummary, HousekeepingPruningJobHandler};

use types::row_to_view;

pub fn target_search_dedup_key(target_id: impl std::fmt::Display) -> String {
    format!("target_search:{target_id}")
}

pub fn library_scan_dedup_key(library_id: impl std::fmt::Display) -> String {
    format!("scan:library:{library_id}")
}

pub fn target_move_dedup_key(target_id: impl std::fmt::Display) -> String {
    format!("target_move:{target_id}")
}

pub fn organize_apply_dedup_key(target_id: impl std::fmt::Display) -> String {
    format!("organize_apply:{target_id}")
}

pub fn import_list_sync_dedup_key(list_id: impl std::fmt::Display) -> String {
    format!("import_list_sync:{list_id}")
}

/// Deterministic, length-bounded dedup key for path-scoped completed-download scans
/// (`DownloadedMoviesScan` / `DownloadedEpisodesScan` with an explicit `path`).
pub fn cdh_path_scan_dedup_key(
    scan_path: &str,
    scope_tag: &str,
    arr_command: &str,
    library_id: Option<i64>,
) -> String {
    use sha2::{Digest, Sha256};

    let mut collapsed = String::with_capacity(scan_path.len());
    let mut prev_slash = false;
    for ch in scan_path.trim().chars() {
        let c = if ch == '\\' { '/' } else { ch };
        if c == '/' {
            if !prev_slash {
                collapsed.push('/');
            }
            prev_slash = true;
        } else {
            collapsed.push(c);
            prev_slash = false;
        }
    }
    let trimmed = if collapsed.len() > 1 {
        collapsed.trim_end_matches('/')
    } else {
        collapsed.as_str()
    };
    let mut hasher = Sha256::new();
    hasher.update(arr_command.as_bytes());
    hasher.update(b"\0");
    hasher.update(scope_tag.as_bytes());
    hasher.update(b"\0");
    if let Some(lib_id) = library_id {
        hasher.update(lib_id.to_string().as_bytes());
    }
    hasher.update(b"\0");
    hasher.update(trimmed.as_bytes());
    let digest = hex::encode(hasher.finalize());
    format!("cdh:path:{}", &digest[..32])
}

pub(super) async fn advance_schedule_from_payload_in_tx(
    tx: &DatabaseTransaction,
    payload_json: &str,
    now_fixed: chrono::DateTime<chrono::FixedOffset>,
    status: &str,
    message: Option<String>,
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
        active.last_message = Set(message);
        active.update(tx).await?;
    }
    Ok(())
}

const MAX_JOB_KIND_CHARS: usize = 64;
const MAX_DEDUP_KEY_CHARS: usize = 128;
const MAX_JOB_ATTEMPTS: i32 = 20;

#[derive(Clone)]
pub struct JobEngine {
    pub(super) db: DbPools,
    pub(super) events: EventBus,
    pub(super) notify: Arc<Notify>,
    pub(super) active_cancellations: Arc<RwLock<HashMap<JobId, CancellationToken>>>,
    pub(super) pending_cancellations: Cache<JobId, ()>,
    pub(super) handlers: Arc<RwLock<HashMap<String, Arc<dyn JobHandler>>>>,
}

impl JobEngine {
    pub fn new(db: DbPools, events: EventBus) -> Self {
        Self {
            db,
            events,
            notify: Arc::new(Notify::new()),
            active_cancellations: Arc::new(RwLock::new(HashMap::new())),
            pending_cancellations: Cache::builder()
                .max_capacity(1024)
                .time_to_live(StdDuration::from_secs(60))
                .build(),
            handlers: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub async fn register_handler(&self, kind: impl Into<String>, handler: Arc<dyn JobHandler>) {
        self.handlers.write().await.insert(kind.into(), handler);
    }

    pub fn register_handler_sync(&self, kind: impl Into<String>, handler: Arc<dyn JobHandler>) {
        self.handlers
            .try_write()
            .expect("JobEngine handlers lock uncontended during initialization")
            .insert(kind.into(), handler);
    }

    pub async fn enqueue(&self, req: EnqueueJobRequest) -> Result<EnqueueJobResult, CoreError> {
        if req.kind.chars().any(char::is_control) {
            return Err(CoreError::validation(
                "Job kind cannot contain control characters",
                Some("kind"),
            ));
        }
        let kind = req.kind.trim().to_string();
        let kind_len = kind.chars().count();
        if kind_len == 0 || kind_len > MAX_JOB_KIND_CHARS {
            return Err(CoreError::validation(
                "Job kind must be between 1 and 64 characters",
                Some("kind"),
            ));
        }

        let now = Utc::now().fixed_offset();
        let payload_json =
            serde_json::to_string(&req.payload).map_err(|e| CoreError::Internal(e.into()))?;
        let max_attempts = req.max_attempts.clamp(1, MAX_JOB_ATTEMPTS);
        if let Some(raw_dk) = req.dedup_key.as_deref()
            && raw_dk.chars().any(char::is_control)
        {
            return Err(CoreError::validation(
                "Job dedup_key cannot contain control characters",
                Some("dedup_key"),
            ));
        }
        let dedup_key = req
            .dedup_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if let Some(ref dk) = dedup_key
            && dk.chars().count() > MAX_DEDUP_KEY_CHARS
        {
            return Err(CoreError::validation(
                "Job dedup_key must not exceed 128 characters",
                Some("dedup_key"),
            ));
        }

        enum InsertOutcome {
            Inserted(jobs::Model),
            Deduplicated(jobs::Model),
        }

        let outcome = {
            let mut attempt = 0u8;
            loop {
                attempt += 1;
                let insert_res = self
                    .db
                    .write_tx(|tx| {
                        let kind = kind.clone();
                        let dedup = dedup_key.clone();
                        let payload_json = payload_json.clone();
                        let created_by = req.created_by_user_id.map(|u| u.to_string());
                        Box::pin(async move {
                            jobs::ActiveModel {
                                kind: Set(kind),
                                queue_class: Set(req.queue_class.as_str().to_string()),
                                dedup_key: Set(dedup),
                                priority: Set(req.priority),
                                payload_json: Set(payload_json),
                                state: Set(JobState::Queued.as_str().to_string()),
                                progress_current: Set(0),
                                progress_total: Set(0),
                                progress_message: Set(None),
                                result_json: Set(None),
                                error_message: Set(None),
                                attempts: Set(0),
                                max_attempts: Set(max_attempts),
                                run_after: Set(now),
                                leased_until: Set(None),
                                created_by_user_id: Set(created_by),
                                created_at: Set(now),
                                started_at: Set(None),
                                finished_at: Set(None),
                                ..Default::default()
                            }
                            .insert(tx)
                            .await
                        })
                    })
                    .await;

                match insert_res {
                    Ok(row) => break InsertOutcome::Inserted(row),
                    Err(e) if is_unique_violation(&e) && dedup_key.is_some() => {
                        // Query outside the rolled-back write_tx so PostgreSQL does not return 25P02.
                        let key = dedup_key.as_deref().unwrap();
                        if let Some(existing) = jobs::Entity::find()
                            .filter(jobs::Column::DedupKey.eq(key))
                            .filter(jobs::Column::State.is_in(["queued", "running"]))
                            .one(self.db.read().conn())
                            .await?
                        {
                            break InsertOutcome::Deduplicated(existing);
                        }
                        if attempt < 2 {
                            continue;
                        }
                        return Err(CoreError::Internal(anyhow::anyhow!(
                            "dedup conflict occurred repeatedly without active job"
                        )));
                    }
                    Err(e) => return Err(CoreError::from(e)),
                }
            }
        };

        match outcome {
            InsertOutcome::Inserted(row) => {
                tracing::info!(
                    job_id = row.id,
                    kind = %row.kind,
                    queue = %row.queue_class,
                    "enqueued background job"
                );
                self.notify.notify_one();
                Ok(EnqueueJobResult {
                    job_id: JobId::new(row.id),
                    kind: row.kind,
                    state: row.state.parse()?,
                    deduplicated: false,
                })
            }
            InsertOutcome::Deduplicated(row) => {
                tracing::debug!(
                    job_id = row.id,
                    kind = %row.kind,
                    "deduplicated background job enqueue"
                );
                Ok(EnqueueJobResult {
                    job_id: JobId::new(row.id),
                    kind: row.kind,
                    state: row.state.parse()?,
                    deduplicated: true,
                })
            }
        }
    }

    pub async fn list(
        &self,
        page: PageRequest,
        state: Option<JobState>,
        kind: Option<&str>,
    ) -> Result<Paginated<JobView>, CoreError> {
        let norm = page.normalized();
        let mut q = jobs::Entity::find();
        if let Some(st) = state {
            q = q.filter(jobs::Column::State.eq(st.as_str()));
        }
        if let Some(k) = kind.map(str::trim).filter(|s| !s.is_empty()) {
            q = q.filter(jobs::Column::Kind.eq(k));
        }

        let total = q.clone().count(self.db.read().conn()).await?;
        let rows = q
            .order_by_desc(jobs::Column::CreatedAt)
            .order_by_desc(jobs::Column::Id)
            .offset(norm.offset)
            .limit(norm.page_size)
            .all(self.db.read().conn())
            .await?;

        let items = rows
            .into_iter()
            .map(row_to_view)
            .collect::<Result<Vec<_>, _>>()?;

        Ok(Paginated::new(items, norm, total))
    }

    pub async fn get(&self, id: JobId) -> Result<JobView, CoreError> {
        let Some(row) = jobs::Entity::find_by_id(id.as_i64())
            .one(self.db.read().conn())
            .await?
        else {
            return Err(CoreError::NotFound(format!("Job {} not found", id.as_i64())));
        };
        row_to_view(row)
    }

    pub async fn cancel(&self, id: JobId) -> Result<JobView, CoreError> {
        let now = Utc::now().fixed_offset();
        let (updated, transitioned_queued_to_cancelled) = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let Some(row) = jobs::Entity::find_by_id(id.as_i64()).one(tx).await? else {
                        return Err(CoreError::NotFound(format!("Job {} not found", id.as_i64())));
                    };
                    if row.state == JobState::Queued.as_str() {
                        let res = jobs::Entity::update_many()
                            .col_expr(
                                jobs::Column::State,
                                sea_orm::sea_query::Expr::value(JobState::Cancelled.as_str()),
                            )
                            .col_expr(
                                jobs::Column::FinishedAt,
                                sea_orm::sea_query::Expr::value(Some(now)),
                            )
                            .col_expr(
                                jobs::Column::LeasedUntil,
                                sea_orm::sea_query::Expr::value(
                                    Option::<chrono::DateTime<chrono::FixedOffset>>::None,
                                ),
                            )
                            .col_expr(
                                jobs::Column::ErrorMessage,
                                sea_orm::sea_query::Expr::value(Some("Job cancelled".to_string())),
                            )
                            .filter(jobs::Column::Id.eq(id.as_i64()))
                            .filter(jobs::Column::State.eq(JobState::Queued.as_str()))
                            .exec(tx)
                            .await?;
                        let updated_row = jobs::Entity::find_by_id(id.as_i64())
                            .one(tx)
                            .await?
                            .ok_or_else(|| {
                                CoreError::NotFound(format!("Job {} not found", id.as_i64()))
                            })?;
                        if res.rows_affected == 1 {
                            advance_schedule_from_payload_in_tx(
                                tx,
                                &updated_row.payload_json,
                                now,
                                "cancelled",
                                Some("Job cancelled".to_string()),
                            )
                            .await?;
                            return Ok((updated_row, true));
                        }
                        Ok((updated_row, false))
                    } else {
                        Ok((row, false))
                    }
                })
            })
            .await?;

        if transitioned_queued_to_cancelled {
            self.events.publish(DomainEvent::JobFailed {
                job_id: id,
                kind: updated.kind.clone(),
                error: "Job cancelled".to_string(),
            });
        } else if let Some(token) = self.active_cancellations.read().await.get(&id) {
            token.cancel();
        } else if updated.state == JobState::Running.as_str() {
            // Close the window between `claim_next` committing `running` and `execute_claimed_job`
            // inserting its `CancellationToken`.
            self.pending_cancellations.insert(id, ()).await;
            if let Some(token) = self.active_cancellations.read().await.get(&id) {
                token.cancel();
                self.pending_cancellations.invalidate(&id).await;
            } else {
                // Re-verify DB state so a concurrent completion does not strand `id`.
                let still_running = jobs::Entity::find_by_id(id.as_i64())
                    .one(self.db.read().conn())
                    .await?
                    .is_some_and(|r| r.state == JobState::Running.as_str());
                if !still_running {
                    self.pending_cancellations.invalidate(&id).await;
                }
            }
        }

        row_to_view(updated)
    }

    pub async fn list_schedules(&self) -> Result<Vec<JobScheduleView>, CoreError> {
        let rows = job_schedules::Entity::find()
            .order_by_asc(job_schedules::Column::TaskKey)
            .all(self.db.read().conn())
            .await?;

        Ok(rows
            .into_iter()
            .map(|r| JobScheduleView {
                task_key: r.task_key,
                enabled: r.enabled,
                interval_secs: r.interval_secs,
                last_run_at: r.last_run_at.map(|dt| dt.with_timezone(&Utc)),
                next_run_at: r.next_run_at.with_timezone(&Utc),
                last_status: r.last_status,
                last_message: r.last_message,
                last_duration_ms: r.last_duration_ms,
            })
            .collect())
    }

    pub async fn trigger_schedule_now(
        &self,
        task_key: &str,
        created_by: Option<UserId>,
    ) -> Result<EnqueueJobResult, CoreError> {
        let clean = task_key.trim();
        let Some(sched) = job_schedules::Entity::find_by_id(clean)
            .one(self.db.read().conn())
            .await?
        else {
            return Err(CoreError::NotFound(format!(
                "Schedule '{clean}' not found"
            )));
        };

        self.enqueue(EnqueueJobRequest {
            kind: sched.task_key.clone(),
            queue_class: schedule_queue_class(&sched.task_key),
            dedup_key: Some(canonical_schedule_dedup_key(&sched.task_key)),
            priority: 10,
            payload: json!({ "schedule_task_key": sched.task_key }),
            max_attempts: 1,
            created_by_user_id: created_by,
        })
        .await
    }

    /// Updates an existing scheduled task's `enabled` flag and `interval_secs` (clamping to at
    /// least 60 seconds and pulling `next_run_at` forward if enabling or shortening the interval).
    ///
    /// Canonical Core entry point so sidecars (such as `watchlist`) and `system::backups` never
    /// mutate `job_schedules` directly.
    pub(crate) async fn sync_schedule_db(
        db: &DbPools,
        task_key: &str,
        enabled: bool,
        interval_secs: i32,
    ) -> Result<(), CoreError> {
        let clean = task_key.trim().to_string();
        let interval = interval_secs.clamp(60, 86_400);
        db.write_tx(|tx| {
            let clean = clean.clone();
            Box::pin(async move {
                let Some(row) = job_schedules::Entity::find_by_id(&clean).one(tx).await? else {
                    return Ok::<(), CoreError>(());
                };
                let now = Utc::now();
                let mut am: job_schedules::ActiveModel = row.clone().into();
                am.enabled = Set(enabled);
                am.interval_secs = Set(interval);
                if enabled {
                    let desired_next = (now + Duration::seconds(i64::from(interval))).fixed_offset();
                    if !row.enabled || row.next_run_at > desired_next {
                        am.next_run_at = Set(desired_next);
                    }
                }
                am.update(tx).await?;
                Ok(())
            })
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use marquee_db::entities::{outbox_events, pending_delayed_grabs};
    use marquee_domain::{OutboxState, QueueClass};
    use tempfile::TempDir;

    use super::*;
    use crate::crypto::SecretKey;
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
        assert!(
            schedule_priority("completed_download_handling")
                > schedule_priority("collection_sync")
        );
        assert!(
            schedule_priority("process_delayed_grabs")
                > schedule_priority("profile_sync")
        );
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
                    am.update(tx).await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await
            .unwrap();

        let enqueued = rt.jobs.trigger_schedule_now("rss_sync", None).await.unwrap();
        assert_eq!(
            rt.jobs.get(enqueued.job_id).await.unwrap().dedup_key.as_deref(),
            Some(DEDUP_RSS_SYNC)
        );
        let cancelled = rt.jobs.cancel(enqueued.job_id).await.unwrap();
        assert_eq!(cancelled.state, JobState::Cancelled);

        let sched = job_schedules::Entity::find_by_id("rss_sync")
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert!(
            sched.next_run_at.with_timezone(&Utc) > Utc::now() + Duration::seconds(60),
            "cancelling queued scheduled job must advance next_run_at"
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
                    // Old terminal job -> pruned; recent terminal job -> kept
                    for (ts, state) in [(old_20d, "succeeded"), (now, "succeeded"), (old_20d, "queued")] {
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

                    // Outbox: old sent (20d -> pruned), recent sent (now -> kept), old dead (70d -> pruned), dead 20d -> kept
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

                    // Verify pending_delayed_grabs query works cleanly on empty/populated table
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

        assert_eq!(jobs::Entity::find().count(rt.db.read().conn()).await.unwrap(), 2);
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
        assert!(rt.shutdown_gracefully(StdDuration::from_secs(5)).await);

        let view = rt.jobs.get(enq.job_id).await.unwrap();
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
        assert_eq!(
            view.state,
            JobState::Queued,
            "shutdown-interrupted job must be requeued cleanly"
        );
        assert_eq!(
            view.attempts, 0,
            "shutdown-interrupted job must not burn attempts"
        );
        assert!(view.error_message.is_none());

        let sched = job_schedules::Entity::find_by_id("rss_sync")
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert!(
            sched.next_run_at.with_timezone(&Utc) < Utc::now(),
            "shutdown-interrupted scheduled job must not advance schedule next_run_at"
        );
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
        assert!(rt.shutdown_gracefully(StdDuration::from_secs(5)).await);

        let view = rt.jobs.get(enq.job_id).await.unwrap();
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
}
