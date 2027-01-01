//! Persistent background job queue, scheduler, and declarative [`JobSpec`] registry.
//!
//! Owns [`JobEngine`], deduplicated enqueue/cancel lifecycle, schedule listing/triggering/sync,
//! and re-exports [`JobSpec`], `housekeeping`, and `types`.
//! Does *not* own worker execution (`worker.rs`), schedule loops (`scheduler.rs`), or domain
//! handler implementations (registered in `runtime.rs`).
//! Invariants: `active_cancellations` tracks `(attempt, user_cancel, exec_cancel)` so stale-lease
//! recovery cancels attempt N without invalidating attempt N+1's token.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration as StdDuration;

use chrono::{Duration, Utc};
use marquee_db::entities::{job_schedules, jobs};
use marquee_db::{DbPools, PageRequest, Paginated, acquire_tx_advisory_locks};
use marquee_domain::{JobId, JobState, UserId};
use moka::future::Cache;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder,
    QuerySelect, Set,
};
use serde_json::json;
use tokio::sync::{Notify, RwLock};
use tokio_util::sync::CancellationToken;

use crate::error::{CoreError, is_unique_violation};
use crate::events::{DomainEvent, EventBus};

mod housekeeping;
mod scheduler;
mod spec;
#[cfg(test)]
mod tests;
mod types;
mod worker;

pub use housekeeping::{HousekeepingPruneSummary, HousekeepingPruningJobHandler};
pub use spec::{
    ALL_JOB_SPECS, DEDUP_ANIME_MAPPING_SYNC, DEDUP_ARTWORK_SYNC, DEDUP_AUDIT_LOG_PRUNING,
    DEDUP_CDH, DEDUP_COLLECTION_SYNC, DEDUP_CONFIG_BACKUP, DEDUP_HOUSEKEEPING_PRUNING,
    DEDUP_IMDB_RATINGS_SYNC, DEDUP_IMPORT_LIST_SYNC_ALL, DEDUP_LIBRARY_SCAN_ALL,
    DEDUP_MDBLIST_WATCHLIST_SYNC, DEDUP_METADATA_REFRESH, DEDUP_MISSING_UPGRADE_SWEEP,
    DEDUP_MOBILE_CLEANUP, DEDUP_ORPHAN_DOWNLOADS_AUDIT, DEDUP_PLEX_WATCHLIST_SYNC,
    DEDUP_PROCESS_DELAYED_GRABS, DEDUP_PROFILE_SYNC, DEDUP_PROWLARR_SYNC,
    DEDUP_RECYCLE_BIN_CLEANUP, DEDUP_RSS_SYNC, DEDUP_SESSION_CLEANUP,
    DEDUP_TRAKT_WATCHLIST_SYNC, JOB_HOUSEKEEPING_PRUNING, JOB_MOBILE_CLEANUP, JobSpec,
    JobVisibility,
    canonical_schedule_dedup_key, cdh_path_scan_dedup_key, find_job_spec,
    import_list_sync_dedup_key, is_library_job_kind, is_queue_job_kind, job_visibility,
    library_scan_dedup_key, organize_apply_bulk_dedup_key, organize_apply_bulk_scope_dedup_key,
    organize_apply_dedup_key,
    routing_reconcile_dedup_key, schedule_priority, schedule_queue_class, target_move_dedup_key,
    target_search_dedup_key, target_search_scoped_dedup_key,
};
pub use types::{
    EnqueueJobRequest, EnqueueJobResult, JobContext, JobHandler, JobScheduleView, JobView,
};
pub(crate) use types::redact_json_value;

use scheduler::advance_schedule_from_payload_in_tx;
use types::row_to_view;

const MAX_JOB_KIND_CHARS: usize = 64;
const MAX_DEDUP_KEY_CHARS: usize = 128;
const MAX_JOB_PAYLOAD_BYTES: usize = 256 * 1024;
const MAX_JOB_ATTEMPTS: i32 = 20;
const MAX_SCHEDULE_INTERVAL_SECS: i32 = 30 * 86_400;

/// Per-attempt cancellation tokens for an actively running job.
///
/// `user_cancel` is triggered only by explicit user cancellation; `exec_cancel` is a child of
/// `user_cancel` and may also be triggered by stale-lease recovery or server shutdown.
#[derive(Clone)]
pub(super) struct ActiveJobCancel {
    pub(super) attempt: i32,
    pub(super) user_cancel: CancellationToken,
    pub(super) exec_cancel: CancellationToken,
}

#[derive(Clone)]
pub struct JobEngine {
    pub(super) db: DbPools,
    pub(super) events: EventBus,
    pub(super) notify: Arc<Notify>,
    pub(super) active_cancellations: Arc<RwLock<HashMap<JobId, ActiveJobCancel>>>,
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

    /// Returns the sorted list of registered job handler kinds (used by parity guard tests).
    pub async fn registered_handler_kinds(&self) -> Vec<String> {
        let mut kinds: Vec<String> = self.handlers.read().await.keys().cloned().collect();
        kinds.sort();
        kinds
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
        if payload_json.len() > MAX_JOB_PAYLOAD_BYTES {
            return Err(CoreError::validation(
                format!("Job payload exceeds maximum size of {MAX_JOB_PAYLOAD_BYTES} bytes"),
                Some("payload"),
            ));
        }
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
                let tx_res = self
                    .db
                    .write_tx_retry(|tx| {
                        let kind = kind.clone();
                        let dedup = dedup_key.clone();
                        let payload_json = payload_json.clone();
                        let created_by = req.created_by_user_id.map(|u| u.to_string());
                        Box::pin(async move {
                            // Serialize concurrent deduplicated enqueues on PostgreSQL to avoid
                            // unique-violation transaction aborts and log noise.
                            if let Some(ref dk) = dedup {
                                let lock_key = format!("job_dedup:{dk}");
                                acquire_tx_advisory_locks(tx, &[&lock_key]).await?;
                                if let Some(existing) = jobs::Entity::find()
                                    .filter(jobs::Column::DedupKey.eq(dk.as_str()))
                                    .filter(jobs::Column::State.is_in(["queued", "running"]))
                                    .one(tx)
                                    .await?
                                {
                                    return Ok::<InsertOutcome, sea_orm::DbErr>(
                                        InsertOutcome::Deduplicated(existing),
                                    );
                                }
                            }
                            let row = jobs::ActiveModel {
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
                            .await?;
                            Ok(InsertOutcome::Inserted(row))
                        })
                    })
                    .await;

                match tx_res {
                    Ok(out) => break out,
                    Err(e) if is_unique_violation(&e) && dedup_key.is_some() => {
                        let key = dedup_key.as_deref().unwrap();
                        if let Some(existing) = jobs::Entity::find()
                            .filter(jobs::Column::DedupKey.eq(key))
                            .filter(jobs::Column::State.is_in(["queued", "running"]))
                            .one(self.db.read().conn())
                            .await?
                        {
                            break InsertOutcome::Deduplicated(existing);
                        }
                        if attempt < 3 {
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
        let (view, _) = self.cancel_with_outcome(id).await?;
        Ok(view)
    }

    /// Cancels a queued or running job, returning `(view, cancelled_now)` where `cancelled_now` is
    /// `false` if the job was already in a terminal state (`succeeded`, `failed`, `cancelled`).
    pub async fn cancel_with_outcome(&self, id: JobId) -> Result<(JobView, bool), CoreError> {
        let now = Utc::now().fixed_offset();
        let (updated, transitioned_queued_to_cancelled) = self
            .db
            .write_tx_retry(|tx| {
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
                                None,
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

        let mut cancelled_now = transitioned_queued_to_cancelled;
        if transitioned_queued_to_cancelled {
            self.events.publish(DomainEvent::JobFailed {
                job_id: id,
                kind: updated.kind.clone(),
                error: "Job cancelled".to_string(),
            });
        } else if updated.state == JobState::Running.as_str() {
            cancelled_now = true;
            if let Some(entry) = self.active_cancellations.read().await.get(&id) {
                entry.user_cancel.cancel();
            } else {
                // Close the window between `claim_next` committing `running` and
                // `execute_claimed_job` inserting its `ActiveJobCancel`.
                self.pending_cancellations.insert(id, ()).await;
                if let Some(entry) = self.active_cancellations.read().await.get(&id) {
                    entry.user_cancel.cancel();
                    self.pending_cancellations.invalidate(&id).await;
                } else {
                    let still_running = jobs::Entity::find_by_id(id.as_i64())
                        .one(self.db.read().conn())
                        .await?
                        .is_some_and(|r| r.state == JobState::Running.as_str());
                    if !still_running {
                        self.pending_cancellations.invalidate(&id).await;
                        cancelled_now = false;
                    }
                }
            }
        }

        Ok((row_to_view(updated)?, cancelled_now))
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

    /// Updates an existing scheduled task's `enabled` flag and `interval_secs` (clamping to
    /// `[60s, 30d]` and pulling `next_run_at` forward if enabling or shortening the interval).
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
        let interval = interval_secs.clamp(60, MAX_SCHEDULE_INTERVAL_SECS);
        db.write_tx_retry(|tx| {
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
