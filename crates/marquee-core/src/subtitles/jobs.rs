//! Background job handlers for the native Subtitles sidecar.
//!
//! Owns `JOB_SUBTITLE_POST_IMPORT`, `JOB_SUBTITLE_BACKLOG_SWEEP`, `JOB_SUBTITLE_SYNC_TIMING`,
//! `JOB_SUBTITLE_INVENTORY_BACKFILL`, and their `JobHandler` implementations delegating strictly
//! to `ctx.runtime.subtitles`.
//! Does *not* own job scheduling metadata (`jobs/spec.rs`) or pipeline logic (`engine.rs`).
//! Invariants: all error strings are passed through `redact_secrets_in_text`.

use async_trait::async_trait;
use serde_json::{Value, json};

use marquee_domain::{LibraryId, MediaFileId};
use marquee_integrations::http::redact_secrets_in_text;

use crate::jobs::{JobContext, JobHandler};

pub const JOB_SUBTITLE_POST_IMPORT: &str = "subtitle_post_import";
pub const JOB_SUBTITLE_BACKLOG_SWEEP: &str = "subtitle_backlog_sweep";
pub const JOB_SUBTITLE_SYNC_TIMING: &str = "subtitle_sync_timing";
pub const JOB_SUBTITLE_INVENTORY_BACKFILL: &str = "subtitle_inventory_backfill";

pub const DEDUP_SUBTITLE_BACKLOG_SWEEP: &str = "subtitle_backlog_sweep";
pub const DEDUP_SUBTITLE_INVENTORY_BACKFILL: &str = "subtitle_inventory_backfill";

pub struct SubtitlePostImportJobHandler;

#[async_trait]
impl JobHandler for SubtitlePostImportJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        let fid = ctx
            .payload
            .get("media_file_id")
            .and_then(Value::as_i64)
            .ok_or_else(|| anyhow::anyhow!("subtitle_post_import missing media_file_id"))?;
        let force_replace = ctx
            .payload
            .get("force_replace")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let filter_language = ctx
            .payload
            .get("language")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let summary = ctx
            .runtime
            .subtitles
            .run_post_import_for_file(
                MediaFileId::new(fid),
                force_replace,
                filter_language,
                &ctx.cancel,
            )
            .await
            .map_err(|e| anyhow::anyhow!("{}", redact_secrets_in_text(&e.to_string())))?;
        Ok(Some(json!({ "summary": summary })))
    }
}

pub struct SubtitleBacklogSweepJobHandler;

#[async_trait]
impl JobHandler for SubtitleBacklogSweepJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        let summary = ctx
            .runtime
            .subtitles
            .run_backlog_sweep(&ctx.cancel)
            .await
            .map_err(|e| anyhow::anyhow!("{}", redact_secrets_in_text(&e.to_string())))?;
        Ok(Some(json!({
            "summary": summary,
            "message": format!(
                "Checked {} file(s): downloaded {}, skipped {}",
                summary.files_checked, summary.downloaded, summary.skipped_backoff
            ),
        })))
    }
}

pub struct SubtitleSyncTimingJobHandler;

#[async_trait]
impl JobHandler for SubtitleSyncTimingJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        let sid = ctx
            .payload
            .get("media_subtitle_id")
            .and_then(Value::as_i64)
            .ok_or_else(|| anyhow::anyhow!("subtitle_sync_timing missing media_subtitle_id"))?;
        let result = ctx
            .runtime
            .subtitles
            .sync_subtitle_timing(sid, &ctx.cancel)
            .await
            .map_err(|e| anyhow::anyhow!("{}", redact_secrets_in_text(&e.to_string())))?;
        Ok(Some(json!({ "result": result })))
    }
}

pub struct SubtitleInventoryBackfillJobHandler;

#[async_trait]
impl JobHandler for SubtitleInventoryBackfillJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        let library_id = ctx
            .payload
            .get("library_id")
            .and_then(Value::as_i64)
            .map(LibraryId::new);
        let summary = ctx
            .runtime
            .subtitles
            .run_inventory_backfill(library_id, &ctx.cancel)
            .await
            .map_err(|e| anyhow::anyhow!("{}", redact_secrets_in_text(&e.to_string())))?;
        Ok(Some(json!({
            "summary": summary,
            "message": format!(
                "Scanned {} file(s): {} sidecar(s), {} forced extracted, {} error(s)",
                summary.files_scanned,
                summary.sidecars_discovered,
                summary.forced_extracted,
                summary.errors
            ),
        })))
    }
}
