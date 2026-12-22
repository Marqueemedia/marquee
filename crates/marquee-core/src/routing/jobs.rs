//! Background job handler for `routing_reconcile_apply` (`QueueClass::DiskIo`).
//!
//! Owns `RoutingReconcileApplyJobHandler`, sequentially applying approved target relocations with
//! progress updates and cancellation checks. Does *not* own reconcile diffing (`routing::evaluate`)
//! or atomic target/file moves (`targets::relocation`).
//! Invariants: respects `ctx.cancel`, delegates every move to `TargetService::move_target`, and
//! records per-target errors without aborting remaining items.

use async_trait::async_trait;
use marquee_domain::RoutingMode;
use serde_json::{Value, json};

use super::types::{ReconcileApplyItem, ReconcileApplyReport, ReconcileItemError};
use crate::jobs::{JobContext, JobHandler};
use crate::targets::{MoveCollisionAction, MoveTargetRequest};

/// Async job handler for `routing_reconcile_apply` (`QueueClass::DiskIo`).
pub struct RoutingReconcileApplyJobHandler;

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
        for (idx, item) in items.into_iter().enumerate() {
            if ctx.cancel.is_cancelled() {
                report.skipped += total_usize.saturating_sub(idx);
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
                routing_mode: Some(RoutingMode::Auto),
                routed_by_rule_id: Some(item.routed_by_rule_id),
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
                Err(err) => {
                    report.errors.push(ReconcileItemError {
                        version_target_id: item.version_target_id,
                        error: err.to_string(),
                    });
                }
            }
        }

        let _ = ctx
            .report_progress(
                total,
                total,
                Some(format!(
                    "Reconcile complete: {} moved, {} errors",
                    report.moved,
                    report.errors.len()
                )),
            )
            .await;

        Ok(Some(json!(report)))
    }
}
