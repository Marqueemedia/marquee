//! Background job handler for `routing_reconcile_apply` (`QueueClass::DiskIo`).
//!
//! Owns `RoutingReconcileApplyJobHandler`, sequentially applying approved target relocations with
//! progress updates and cancellation checks. Does *not* own reconcile diffing (`routing::evaluate`)
//! or atomic target/file moves (`targets::relocation`).
//! Invariants: returns cancelled error on shutdown/user abort so incomplete work is never marked
//! `Succeeded`; verifies `routed_by_rule_id` before moving files to avoid post-transfer FK rollback.

use async_trait::async_trait;
use serde_json::{Value, json};

use super::types::{ReconcileApplyItem, ReconcileApplyReport, ReconcileItemError};
use crate::error::CoreError;
use crate::jobs::{JobContext, JobHandler};
use crate::targets::{MoveCollisionAction, MoveTargetRequest};

/// Async job handler for `routing_reconcile_apply` (`QueueClass::DiskIo`).
pub struct RoutingReconcileApplyJobHandler;

fn sanitize_reconcile_error(err: &CoreError) -> String {
    match err {
        CoreError::Internal(_) => "Internal error while relocating target".to_string(),
        other => other.to_string(),
    }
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

            let is_replace = matches!(
                item.collision_action,
                MoveCollisionAction::ReplaceExisting { .. }
            );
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
