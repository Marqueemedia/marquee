use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration as StdDuration;

use chrono::Utc;
use marquee_db::entities::{job_schedules, jobs};
use marquee_db::{DbPools, PageRequest, Paginated};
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

mod types;
mod worker;

pub use types::{
    EnqueueJobRequest, EnqueueJobResult, JobContext, JobHandler, JobScheduleView, JobView,
};

use types::row_to_view;
use worker::schedule_queue_class;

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
                        let mut active: jobs::ActiveModel = row.into();
                        active.state = Set(JobState::Cancelled.as_str().to_string());
                        active.finished_at = Set(Some(now));
                        active.leased_until = Set(None);
                        active.error_message = Set(Some("Job cancelled".to_string()));
                        Ok((active.update(tx).await?, true))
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
            dedup_key: Some(format!("schedule:{}", sched.task_key)),
            priority: 10,
            payload: json!({ "schedule_task_key": sched.task_key }),
            max_attempts: 1,
            created_by_user_id: created_by,
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use marquee_domain::QueueClass;

    use super::*;

    #[test]
    fn schedule_queue_class_maps_disk_external_and_fast_tasks() {
        assert_eq!(schedule_queue_class("library_rescan"), QueueClass::DiskIo);
        assert_eq!(schedule_queue_class("config_backup"), QueueClass::DiskIo);
        assert_eq!(
            schedule_queue_class("metadata_refresh"),
            QueueClass::ExternalApi
        );
        assert_eq!(
            schedule_queue_class("collection_sync"),
            QueueClass::ExternalApi
        );
        assert_eq!(schedule_queue_class("session_cleanup"), QueueClass::Fast);
    }
}
