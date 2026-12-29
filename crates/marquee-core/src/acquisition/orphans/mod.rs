//! Fail-closed orphan `/downloads` scanner, manual reclaimer, and weekly audit job.
//!
//! Owns public orphan hygiene DTOs (`OrphanEntryView`, `OrphanScanReport`,
//! `OrphanScanRootCandidate`, `OrphanDeleteOutcome`), the instance-owned `OrphanReportCache`,
//! and `OrphanDownloadsAuditJobHandler`. Delegates disk scanning to `orphans::scanner` and
//! manual pre-delete re-verification/unlinking to `orphans::reclaim`.
//! Invariants: never deletes files unattended; never stores state in process-global `OnceLock`.

mod reclaim;
mod scanner;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use crate::jobs::{JobContext, JobHandler};

pub const JOB_ORPHAN_DOWNLOADS_AUDIT: &str = "orphan_downloads_audit";

/// Instance-owned cache of the most recent completed orphan scan report (shared between
/// `AcquisitionService` and `SystemService` for zero-I/O `/system/health` reporting).
pub type OrphanReportCache = Arc<RwLock<Option<OrphanScanReport>>>;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OrphanEntryKind {
    File,
    Directory,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OrphanEntryView {
    pub path: String,
    pub scan_root: String,
    pub name: String,
    pub kind: OrphanEntryKind,
    pub size_bytes: u64,
    /// Bytes truly freed on disk (`nlink == 1` regular files). `0` when all files are hardlinked
    /// into the media library (`nlink > 1`).
    pub reclaimable_bytes: u64,
    pub file_count: u64,
    pub hardlinked_file_count: u64,
    pub is_hardlinked: bool,
    pub modified_at: DateTime<Utc>,
    pub age_hours: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OrphanScanRootCandidate {
    pub path: String,
    pub source: String,
    pub opted_in: bool,
    pub eligible: bool,
    pub ineligible_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OrphanScanReport {
    pub scanned_at: DateTime<Utc>,
    pub scan_roots: Vec<String>,
    pub clients_checked: usize,
    pub min_orphan_age_hours: i32,
    pub entries: Vec<OrphanEntryView>,
    pub total_size_bytes: u64,
    pub total_reclaimable_bytes: u64,
    pub total_hardlinked_entries: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OrphanDeleteFailure {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OrphanDeleteOutcome {
    pub deleted_paths: Vec<String>,
    pub freed_bytes: u64,
    pub unlinked_bytes: u64,
    pub failed: Vec<OrphanDeleteFailure>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrphanReportSnapshot {
    pub report: Option<OrphanScanReport>,
    pub candidates: Vec<OrphanScanRootCandidate>,
    pub orphan_scan_roots: Vec<String>,
    pub min_orphan_age_hours: i32,
    pub orphan_health_threshold_gb: i32,
    pub read_only_mode: bool,
}

pub struct OrphanDownloadsAuditJobHandler;

#[async_trait]
impl JobHandler for OrphanDownloadsAuditJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<serde_json::Value>, anyhow::Error> {
        let acq = &ctx.runtime.acquisition;
        let auto_cfg: crate::settings::AutomationSettings = acq
            .config_store
            .get_json(crate::settings::CONFIG_KEY_AUTOMATION)
            .await?
            .map(|(_, v)| v)
            .unwrap_or_default();
        if auto_cfg.orphan_scan_roots.is_empty() {
            ctx.report_progress(1, 1, Some("No orphan scan roots configured".to_string()))
                .await?;
            return Ok(Some(serde_json::json!({
                "skipped": true,
                "reason": "no_scan_roots_configured"
            })));
        }
        ctx.report_progress(
            0,
            1,
            Some("Scanning configured download roots for orphans".to_string()),
        )
        .await?;
        let report = acq.scan_orphan_downloads(ctx.cancel.clone()).await?;
        let summary_msg = format!(
            "Found {} orphan(s) ({} reclaimable bytes)",
            report.entries.len(),
            report.total_reclaimable_bytes
        );
        ctx.report_progress(1, 1, Some(summary_msg)).await?;
        Ok(Some(serde_json::to_value(&report)?))
    }
}
