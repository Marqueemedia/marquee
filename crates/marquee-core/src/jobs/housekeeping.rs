//! Bounded housekeeping pruning for terminal jobs, outbox rows, delayed grabs, and orphan media.
//!
//! Owns [`HousekeepingPruneSummary`], [`HousekeepingPruningJobHandler`], and
//! `JobEngine::prune_housekeeping`. Does *not* own job execution (`jobs::worker`) or scheduling
//! (`jobs::scheduler`).
//! Invariants: selects candidate IDs on `ReadDb` in bounded 500-row batches before deleting by
//! primary key inside `write_tx_retry`, keeping write locks short and avoiding full-table scans
//! inside write transactions.

use async_trait::async_trait;
use chrono::{Duration, Utc};
use marquee_db::entities::{
    jobs, media_items, outbox_events, pending_delayed_grabs, version_targets,
};
use marquee_domain::{DelayedGrabState, JobState, OutboxState};
use sea_orm::sea_query::{Expr, ExprTrait, Query};
use sea_orm::{ColumnTrait, Condition, EntityTrait, QueryFilter, QueryOrder, QuerySelect};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::JobEngine;
use super::types::{JobContext, JobHandler};
use crate::error::CoreError;

const HOUSEKEEPING_BATCH_SIZE: u64 = 500;
const HOUSEKEEPING_JOBS_RETENTION_DAYS: i64 = 14;
const HOUSEKEEPING_OUTBOX_SENT_RETENTION_DAYS: i64 = 14;
const HOUSEKEEPING_OUTBOX_DEAD_RETENTION_DAYS: i64 = 60;
const HOUSEKEEPING_DELAYED_GRABS_RETENTION_DAYS: i64 = 30;
const HOUSEKEEPING_ORPHAN_MEDIA_GRACE_HOURS: i64 = 1;

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct HousekeepingPruneSummary {
    pub jobs_pruned: u64,
    pub outbox_sent_pruned: u64,
    pub outbox_dead_pruned: u64,
    pub delayed_grabs_pruned: u64,
    pub orphaned_media_items_pruned: u64,
    pub orphaned_artwork_dirs_pruned: u64,
    #[serde(default)]
    pub http_cache_pruned: u64,
}

/// Registered `JobHandler` for `JOB_HOUSEKEEPING_PRUNING`.
pub struct HousekeepingPruningJobHandler;

#[async_trait]
impl JobHandler for HousekeepingPruningJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        let mut summary = ctx.runtime.jobs.prune_housekeeping(&ctx.cancel).await?;
        summary.orphaned_artwork_dirs_pruned = ctx
            .runtime
            .artwork
            .prune_orphans(&ctx.cancel)
            .await
            .unwrap_or_else(|err| {
                tracing::warn!(error = %err, "failed pruning orphaned artwork cache dirs");
                0
            });
        Ok(Some(json!({
            "jobs_pruned": summary.jobs_pruned,
            "outbox_sent_pruned": summary.outbox_sent_pruned,
            "outbox_dead_pruned": summary.outbox_dead_pruned,
            "delayed_grabs_pruned": summary.delayed_grabs_pruned,
            "orphaned_media_items_pruned": summary.orphaned_media_items_pruned,
            "orphaned_artwork_dirs_pruned": summary.orphaned_artwork_dirs_pruned,
            "message": format!(
                "Pruned {} jobs, {} sent + {} dead outbox events, {} delayed grabs, {} orphaned media items, {} orphaned artwork dirs",
                summary.jobs_pruned,
                summary.outbox_sent_pruned,
                summary.outbox_dead_pruned,
                summary.delayed_grabs_pruned,
                summary.orphaned_media_items_pruned,
                summary.orphaned_artwork_dirs_pruned
            ),
        })))
    }
}

impl JobEngine {
    /// Delete aged terminal `jobs`, `outbox_events`, and `pending_delayed_grabs` in bounded
    /// 500-row batches, scanning candidate IDs on `ReadDb` before deleting inside `write_tx_retry`.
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
                .all(self.db.read().conn())
                .await?;
            if ids.is_empty() {
                break;
            }
            let batch_len = ids.len() as u64;
            let deleted = self
                .db
                .write_tx_retry(|tx| {
                    let ids = ids.clone();
                    Box::pin(async move {
                        let res = jobs::Entity::delete_many()
                            .filter(jobs::Column::Id.is_in(ids))
                            .filter(jobs::Column::State.is_in([
                                JobState::Succeeded.as_str(),
                                JobState::Failed.as_str(),
                                JobState::Cancelled.as_str(),
                            ]))
                            .exec(tx)
                            .await?;
                        Ok::<u64, CoreError>(res.rows_affected)
                    })
                })
                .await?;
            summary.jobs_pruned += deleted;
            if batch_len < HOUSEKEEPING_BATCH_SIZE {
                break;
            }
        }

        // 2. Sent outbox events older than 14 days
        while !cancel.is_cancelled() {
            let ids: Vec<i64> = outbox_events::Entity::find()
                .select_only()
                .column(outbox_events::Column::Id)
                .filter(outbox_events::Column::State.eq(OutboxState::Sent.as_str()))
                .filter(outbox_events::Column::CreatedAt.lt(outbox_sent_cutoff))
                .order_by_asc(outbox_events::Column::Id)
                .limit(HOUSEKEEPING_BATCH_SIZE)
                .into_tuple::<i64>()
                .all(self.db.read().conn())
                .await?;
            if ids.is_empty() {
                break;
            }
            let batch_len = ids.len() as u64;
            let deleted = self
                .db
                .write_tx_retry(|tx| {
                    let ids = ids.clone();
                    Box::pin(async move {
                        let res = outbox_events::Entity::delete_many()
                            .filter(outbox_events::Column::Id.is_in(ids))
                            .filter(outbox_events::Column::State.eq(OutboxState::Sent.as_str()))
                            .exec(tx)
                            .await?;
                        Ok::<u64, CoreError>(res.rows_affected)
                    })
                })
                .await?;
            summary.outbox_sent_pruned += deleted;
            if batch_len < HOUSEKEEPING_BATCH_SIZE {
                break;
            }
        }

        // 3. Dead outbox events older than 60 days
        while !cancel.is_cancelled() {
            let ids: Vec<i64> = outbox_events::Entity::find()
                .select_only()
                .column(outbox_events::Column::Id)
                .filter(outbox_events::Column::State.eq(OutboxState::Dead.as_str()))
                .filter(outbox_events::Column::CreatedAt.lt(outbox_dead_cutoff))
                .order_by_asc(outbox_events::Column::Id)
                .limit(HOUSEKEEPING_BATCH_SIZE)
                .into_tuple::<i64>()
                .all(self.db.read().conn())
                .await?;
            if ids.is_empty() {
                break;
            }
            let batch_len = ids.len() as u64;
            let deleted = self
                .db
                .write_tx_retry(|tx| {
                    let ids = ids.clone();
                    Box::pin(async move {
                        let res = outbox_events::Entity::delete_many()
                            .filter(outbox_events::Column::Id.is_in(ids))
                            .filter(outbox_events::Column::State.eq(OutboxState::Dead.as_str()))
                            .exec(tx)
                            .await?;
                        Ok::<u64, CoreError>(res.rows_affected)
                    })
                })
                .await?;
            summary.outbox_dead_pruned += deleted;
            if batch_len < HOUSEKEEPING_BATCH_SIZE {
                break;
            }
        }

        // 4. Terminal pending_delayed_grabs older than 30 days
        while !cancel.is_cancelled() {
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
                .all(self.db.read().conn())
                .await?;
            if ids.is_empty() {
                break;
            }
            let batch_len = ids.len() as u64;
            let deleted = self
                .db
                .write_tx_retry(|tx| {
                    let ids = ids.clone();
                    Box::pin(async move {
                        let res = pending_delayed_grabs::Entity::delete_many()
                            .filter(pending_delayed_grabs::Column::Id.is_in(ids))
                            .filter(pending_delayed_grabs::Column::State.is_in([
                                DelayedGrabState::Grabbed.as_str(),
                                DelayedGrabState::Superseded.as_str(),
                                DelayedGrabState::Cancelled.as_str(),
                            ]))
                            .exec(tx)
                            .await?;
                        Ok::<u64, CoreError>(res.rows_affected)
                    })
                })
                .await?;
            summary.delayed_grabs_pruned += deleted;
            if batch_len < HOUSEKEEPING_BATCH_SIZE {
                break;
            }
        }

        // 5. Orphaned media_items (zero version_targets) older than 1 hour
        while !cancel.is_cancelled() {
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
                .all(self.db.read().conn())
                .await?;
            if ids.is_empty() {
                break;
            }
            let batch_len = ids.len() as u64;
            let deleted = self
                .db
                .write_tx_retry(|tx| {
                    let ids = ids.clone();
                    Box::pin(async move {
                        let mut still_has_target = Query::select();
                        still_has_target
                            .expr(Expr::val(1))
                            .from(version_targets::Entity)
                            .and_where(
                                Expr::col((
                                    version_targets::Entity,
                                    version_targets::Column::MediaItemId,
                                ))
                                .equals((media_items::Entity, media_items::Column::Id)),
                            );
                        let res = media_items::Entity::delete_many()
                            .filter(media_items::Column::Id.is_in(ids))
                            .filter(Expr::exists(still_has_target).not())
                            .exec(tx)
                            .await?;
                        Ok::<u64, CoreError>(res.rows_affected)
                    })
                })
                .await?;
            summary.orphaned_media_items_pruned += deleted;
            if batch_len < HOUSEKEEPING_BATCH_SIZE {
                break;
            }
        }

        // 6. Expired HTTP ETag cache entries
        if !cancel.is_cancelled() {
            summary.http_cache_pruned = crate::http_cache::prune_expired(&self.db, cancel).await?;
        }

        Ok(summary)
    }
}
