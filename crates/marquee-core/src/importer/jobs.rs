//! Persistent job handlers for recycle-bin cleanup and single/bulk file organization.
//!
//! Owns `RecycleBinCleanupJobHandler`, `OrganizeApplyJobHandler`, and
//! `OrganizeApplyBulkJobHandler` wired to `ImportService`. Does *not* own rename planning
//! (`importer::organize`) or recycle-bin I/O (`media_fs::transfer`).
//! Invariant: checks `ctx.cancel` before and during long-running disk operations.

use std::collections::HashSet;

use async_trait::async_trait;
use marquee_domain::{MediaFileId, VersionTargetId};
use serde_json::{Value, json};

use crate::importer::BulkOrganizeApplyRequest;
use crate::jobs::{JobContext, JobHandler};

pub struct RecycleBinCleanupJobHandler;

#[async_trait]
impl JobHandler for RecycleBinCleanupJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        if ctx.cancel.is_cancelled() {
            anyhow::bail!("Recycle bin cleanup cancelled");
        }
        ctx.report_progress(0, 1, Some("Cleaning up recycle bin".to_string()))
            .await?;
        let summary = tokio::select! {
            _ = ctx.cancel.cancelled() => anyhow::bail!("Recycle bin cleanup cancelled"),
            res = ctx.runtime.importer.cleanup_recycle_bin() => res?,
        };
        if ctx.cancel.is_cancelled() {
            anyhow::bail!("Recycle bin cleanup cancelled");
        }
        ctx.report_progress(
            1,
            1,
            Some(format!(
                "Removed {} expired file(s), freed {} byte(s)",
                summary.deleted_files, summary.freed_bytes
            )),
        )
        .await?;
        Ok(Some(json!({
            "summary": summary,
            "message": format!(
                "Removed {} expired recycle bin file(s)",
                summary.deleted_files
            ),
        })))
    }
}

/// Async job handler for `organize_apply`.
pub struct OrganizeApplyJobHandler;

#[async_trait]
impl JobHandler for OrganizeApplyJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        if ctx.cancel.is_cancelled() {
            anyhow::bail!("Organize apply cancelled");
        }
        let target_id = ctx
            .payload
            .get("target_id")
            .and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse::<i64>().ok()))
            .ok_or_else(|| anyhow::anyhow!("organize_apply payload missing target_id"))?;
        let file_filter: Option<HashSet<MediaFileId>> = match ctx.payload.get("file_ids") {
            None | Some(Value::Null) => None,
            Some(Value::Array(arr)) => {
                let mut set = HashSet::with_capacity(arr.len());
                for v in arr {
                    let id = v.as_i64().filter(|&n| n > 0).ok_or_else(|| {
                        anyhow::anyhow!(
                            "organize_apply file_ids entries must be positive integers"
                        )
                    })?;
                    set.insert(MediaFileId::new(id));
                }
                if set.is_empty() {
                    anyhow::bail!("organize_apply file_ids must not be empty when provided");
                }
                Some(set)
            }
            Some(_) => anyhow::bail!("organize_apply file_ids must be a JSON array"),
        };
        let report = ctx
            .runtime
            .importer
            .apply_organize_filtered(VersionTargetId::new(target_id), file_filter.as_ref())
            .await?;
        Ok(Some(json!({
            "target_id": report.target_id.as_i64(),
            "renamed_count": report.renamed_count,
            "skipped_count": report.skipped_count,
        })))
    }
}

/// Async job handler for `organize_apply_bulk`.
pub struct OrganizeApplyBulkJobHandler;

#[async_trait]
impl JobHandler for OrganizeApplyBulkJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        let req: BulkOrganizeApplyRequest = serde_json::from_value(ctx.payload.clone())
            .map_err(|e| anyhow::anyhow!("invalid organize_apply_bulk payload: {e}"))?;
        let report = ctx
            .runtime
            .importer
            .apply_organize_bulk(req, Some(&ctx))
            .await?;
        // Return Ok(Some(report)) even when `report.cancelled` is true so JobEngine's worker
        // marks the job Cancelled (not Error) while preserving partial `result_json` stats.
        Ok(Some(serde_json::to_value(report)?))
    }
}
