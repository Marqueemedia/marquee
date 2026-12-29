//! Background job handler for `routing_reconcile_apply` (`QueueClass::DiskIo`).
//!
//! Owns `RoutingReconcileApplyJobHandler`, sequentially applying approved target relocations with
//! progress updates and cancellation checks. Does *not* own reconcile diffing (`routing::evaluate`)
//! or atomic target/file moves (`targets::relocation`).
//! Invariants: returns cancelled error on shutdown/user abort so incomplete work is never marked
//! `Succeeded`; verifies `routed_by_rule_id` before moving files to avoid post-transfer FK rollback.

use std::collections::BTreeSet;

use async_trait::async_trait;
use marquee_db::entities::jobs;
use sea_orm::sea_query::Expr;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde_json::{Value, json};

use super::types::{ReconcileApplyItem, ReconcileApplyReport, ReconcileItemError};
use crate::error::CoreError;
use crate::jobs::{JobContext, JobHandler};
use crate::media_fs::load_media_management_config;
use crate::targets::{MoveCollisionAction, MoveTargetRequest};

/// Async job handler for `routing_reconcile_apply` (`QueueClass::DiskIo`).
pub struct RoutingReconcileApplyJobHandler;

fn sanitize_reconcile_error(err: &CoreError) -> String {
    match err {
        CoreError::Internal(_) => "Internal error while relocating target".to_string(),
        other => other.to_string(),
    }
}

async fn persist_completed_targets(
    ctx: &JobContext,
    payload_base: &Value,
    completed: &BTreeSet<i64>,
) {
    let mut updated = payload_base.clone();
    if let Some(obj) = updated.as_object_mut() {
        obj.insert(
            "completed_target_ids".to_string(),
            json!(completed.iter().copied().collect::<Vec<_>>()),
        );
    }
    let Ok(payload_json) = serde_json::to_string(&updated) else {
        return;
    };
    let job_id = ctx.job_id.as_i64();
    let _ = ctx
        .runtime
        .db
        .write_tx_retry(|tx| {
            let payload_json = payload_json.clone();
            Box::pin(async move {
                jobs::Entity::update_many()
                    .col_expr(jobs::Column::PayloadJson, Expr::value(payload_json))
                    .filter(jobs::Column::Id.eq(job_id))
                    .filter(jobs::Column::State.eq("running"))
                    .exec(tx)
                    .await?;
                Ok::<_, CoreError>(())
            })
        })
        .await;
}

#[async_trait]
impl JobHandler for RoutingReconcileApplyJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        let items: Vec<ReconcileApplyItem> = ctx
            .payload
            .get("items")
            .cloned()
            .map(serde_json::from_value)
            .transpose()?
            .unwrap_or_default();
        let mut completed: BTreeSet<i64> = ctx
            .payload
            .get("completed_target_ids")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_i64).collect())
            .unwrap_or_default();
        let prior_completed = completed.len();

        let total_usize = items.len();
        let total = i32::try_from(total_usize).unwrap_or(i32::MAX);
        let _ = ctx
            .report_progress(0, total, Some("Starting routing reconciliation".to_string()))
            .await;

        let mut report = ReconcileApplyReport::default();
        let mut cancelled = false;
        for (idx, item) in items.into_iter().enumerate() {
            if ctx.cancel.is_cancelled() {
                report.skipped += total_usize.saturating_sub(idx);
                cancelled = true;
                break;
            }
            if completed.contains(&item.version_target_id.as_i64()) {
                report.skipped += 1;
                continue;
            }
            let cur = i32::try_from(idx).unwrap_or(i32::MAX);
            let _ = ctx
                .report_progress(
                    cur,
                    total,
                    Some(format!(
                        "Relocating target {} ({}/{})",
                        item.version_target_id,
                        idx + 1,
                        total_usize
                    )),
                )
                .await;

            let is_replace = matches!(
                item.collision_action,
                MoveCollisionAction::ReplaceExisting { .. }
            );
            // Re-check live Read-Only Safe Mode before each disk-touching item so 0-file items
            // in the same batch cannot commit after safe mode is toggled on.
            if item.move_files || is_replace {
                match load_media_management_config(&ctx.runtime.config_store).await {
                    Ok(mm_cfg) if mm_cfg.read_only_mode => {
                        report.errors.push(ReconcileItemError {
                            version_target_id: item.version_target_id,
                            error: "Read-Only Safe Mode is enabled; moving or replacing files on disk is blocked".to_string(),
                        });
                        continue;
                    }
                    Ok(_) => {}
                    Err(err) => {
                        report.errors.push(ReconcileItemError {
                            version_target_id: item.version_target_id,
                            error: sanitize_reconcile_error(&err),
                        });
                        continue;
                    }
                }
            }

            // Avoid transferring files on disk only to hit a FK violation if the rule was deleted
            // between preview_reconcile and job execution.
            let routed_by_rule_id = match item.routed_by_rule_id {
                Some(rid) => match ctx.runtime.routing.get_rule(rid).await {
                    Ok(_) => Some(rid),
                    Err(CoreError::NotFound(_)) => None,
                    Err(err) => {
                        report.errors.push(ReconcileItemError {
                            version_target_id: item.version_target_id,
                            error: sanitize_reconcile_error(&err),
                        });
                        continue;
                    }
                },
                None => None,
            };

            let target_id_raw = item.version_target_id.as_i64();
            let req = MoveTargetRequest {
                version_target_id: item.version_target_id,
                dest_library_id: item.dest_library_id,
                dest_root_folder_id: item.dest_root_folder_id,
                dest_folder_path: item.dest_folder_path,
                new_label: item.new_label,
                new_edition: item.new_edition,
                new_tag_ids: item.new_tag_ids,
                routing_mode: None,
                routed_by_rule_id: Some(routed_by_rule_id),
                collision_action: item.collision_action,
                move_files: item.move_files,
            };

            match ctx
                .runtime
                .targets
                .move_target(req, ctx.cancel.clone())
                .await
            {
                Ok(_) => {
                    report.moved += 1;
                    if is_replace {
                        report.replaced += 1;
                    }
                    completed.insert(target_id_raw);
                    persist_completed_targets(&ctx, &ctx.payload, &completed).await;
                }
                Err(_) if ctx.cancel.is_cancelled() => {
                    report.skipped += total_usize.saturating_sub(idx);
                    cancelled = true;
                    break;
                }
                Err(err) => {
                    report.errors.push(ReconcileItemError {
                        version_target_id: item.version_target_id,
                        error: sanitize_reconcile_error(&err),
                    });
                }
            }
        }

        if cancelled {
            let _ = ctx
                .report_progress(
                    i32::try_from(report.moved).unwrap_or(i32::MAX),
                    total,
                    Some(format!(
                        "Reconcile cancelled: {} moved, {} skipped, {} errors",
                        report.moved,
                        report.skipped,
                        report.errors.len()
                    )),
                )
                .await;
            return Err(anyhow::anyhow!(
                "Routing reconciliation cancelled ({} moved, {} skipped, {} errors)",
                report.moved,
                report.skipped,
                report.errors.len()
            ));
        }

        if total_usize > 0 && report.moved == 0 && prior_completed == 0 && !report.errors.is_empty()
        {
            return Err(anyhow::anyhow!(
                "Routing reconciliation failed for all {} target(s): {}",
                report.errors.len(),
                report.errors[0].error
            ));
        }

        let _ = ctx
            .report_progress(
                total,
                total,
                Some(format!(
                    "Reconcile complete: {} moved, {} skipped, {} errors",
                    report.moved,
                    report.skipped,
                    report.errors.len()
                )),
            )
            .await;

        Ok(Some(json!(report)))
    }
}
