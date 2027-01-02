//! Background job handler for `library_scan`, `library_rescan`, and `library_scan_all`.
//!
//! Owns `LibraryScanJobHandler`, dispatching single-target, per-media-item, single-library, and
//! all-enabled-library scans with bounded result previews (`compact_scan_report_json`). Does *not*
//! own scan execution logic (`scanner::library_scan`, `scanner::target_scan`).
//! Invariants: reads library/target rosters via `ReadDb`, honors `ctx.cancel`, and truncates job
//! result arrays to `MAX_JOB_RESULT_PREVIEW_ITEMS`.

use async_trait::async_trait;
use marquee_db::entities::{libraries, version_targets};
use marquee_domain::{LibraryId, VersionTargetId};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};
use serde_json::{Value, json};

use crate::jobs::{JobContext, JobHandler};
use super::JOB_LIBRARY_RESCAN;
use super::types::{LibraryScanReport, ScanOptions};

const MAX_JOB_RESULT_PREVIEW_ITEMS: usize = 50;

fn compact_scan_report_json(report: &LibraryScanReport) -> Value {
    let unmatched_preview: Vec<&str> = report
        .unmatched_files
        .iter()
        .take(MAX_JOB_RESULT_PREVIEW_ITEMS)
        .map(|u| u.relative_path.as_str())
        .collect();
    let warnings_preview: Vec<&str> = report
        .warnings
        .iter()
        .take(MAX_JOB_RESULT_PREVIEW_ITEMS)
        .map(String::as_str)
        .collect();
    json!({
        "library_id": report.library_id,
        "targets_scanned": report.targets_scanned,
        "items_discovered": report.items_discovered,
        "tmdb_matched": report.tmdb_matched,
        "files_scanned": report.files_scanned,
        "files_added": report.files_added,
        "files_updated": report.files_updated,
        "files_unchanged": report.files_unchanged,
        "files_probed": report.files_probed,
        "files_pruned": report.files_pruned,
        "unmatched_files_count": report.unmatched_files.len(),
        "unmatched_files_preview": unmatched_preview,
        "warnings_count": report.warnings.len(),
        "warnings_preview": warnings_preview,
    })
}

pub(super) async fn report_scan_progress(
    progress: Option<&JobContext>,
    slice: Option<(i32, i32, i32)>,
    current: i32,
    total: i32,
    message: Option<String>,
) {
    let Some(ctx) = progress else {
        return;
    };
    if let Some((base, span, grand_total)) = slice {
        let safe_total = total.max(1) as i64;
        let clamped_cur = current.clamp(0, total.max(1)) as i64;
        let offset = (clamped_cur * span.max(0) as i64) / safe_total;
        let mut mapped = base.saturating_add(i32::try_from(offset).unwrap_or(span));
        // Keep intermediate libraries strictly below 100% until scan_all completes.
        if base.saturating_add(span) < grand_total && grand_total > 0 {
            mapped = mapped.min(grand_total - 1);
        }
        let _ = ctx.report_progress(mapped, grand_total, message).await;
    } else {
        let _ = ctx.report_progress(current, total, message).await;
    }
}

pub struct LibraryScanJobHandler;

#[async_trait]
impl JobHandler for LibraryScanJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        let force_reprobe = ctx
            .payload
            .get("force_reprobe")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| ctx.kind == JOB_LIBRARY_RESCAN);
        let prune_missing = ctx
            .payload
            .get("prune_missing")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let refresh_media_servers = ctx
            .payload
            .get("refresh_media_servers")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let opts = ScanOptions {
            force_reprobe,
            prune_missing,
            refresh_media_servers,
        };

        let multi_target_ids: Option<Vec<i64>> = ctx
            .payload
            .get("version_target_ids")
            .and_then(Value::as_array)
            .map(|arr| {
                let mut ids: Vec<i64> = arr
                    .iter()
                    .filter_map(|v| v.as_i64().or_else(|| v.as_str()?.parse::<i64>().ok()))
                    .filter(|&id| id > 0)
                    .collect();
                ids.sort_unstable();
                ids.dedup();
                ids
            })
            .filter(|v| !v.is_empty());

        if let Some(target_ids) = multi_target_ids {
            let total = i32::try_from(target_ids.len()).unwrap_or(i32::MAX);
            let mut reports = Vec::with_capacity(target_ids.len());
            let mut total_added = 0usize;
            let mut total_updated = 0usize;
            let mut total_reconciled = 0usize;
            let mut total_pruned = 0usize;
            for (idx, tid) in target_ids.iter().copied().enumerate() {
                if ctx.cancel.is_cancelled() {
                    anyhow::bail!("Target rescan job cancelled");
                }
                let current = i32::try_from(idx).unwrap_or(i32::MAX);
                ctx.report_progress(
                    current,
                    total,
                    Some(format!("Scanning target {}/{} ({tid})", idx + 1, total)),
                )
                .await?;
                let report = ctx
                    .runtime
                    .scanner
                    .scan_target(VersionTargetId::new(tid), opts, ctx.cancel.clone())
                    .await?;
                total_added += report.files_added;
                total_updated += report.files_updated;
                total_reconciled += report.files_reconciled;
                total_pruned += report.files_pruned;
                reports.push(report);
            }
            ctx.report_progress(
                total,
                total,
                Some(format!(
                    "Scanned {} target(s) ({} added, {} updated, {} reconciled, {} pruned)",
                    reports.len(),
                    total_added,
                    total_updated,
                    total_reconciled,
                    total_pruned
                )),
            )
            .await?;
            return Ok(Some(json!({
                "targets_scanned": reports.len(),
                "reports": reports,
                "message": format!(
                    "Scanned {} target(s) ({} added, {} updated, {} reconciled, {} pruned)",
                    reports.len(),
                    total_added,
                    total_updated,
                    total_reconciled,
                    total_pruned
                ),
            })));
        }

        if let Some(tid) = ctx
            .payload
            .get("version_target_id")
            .and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse::<i64>().ok()))
        {
            ctx.report_progress(0, 1, Some(format!("Scanning target {tid}")))
                .await?;
            let report = ctx
                .runtime
                .scanner
                .scan_target(VersionTargetId::new(tid), opts, ctx.cancel.clone())
                .await?;
            ctx.report_progress(1, 1, Some("Target scan completed".to_string()))
                .await?;
            return Ok(Some(json!({
                "report": report,
                "message": format!("Scanned target {tid}"),
            })));
        }

        if let Some(mid) = ctx
            .payload
            .get("media_item_id")
            .and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse::<i64>().ok()))
        {
            let targets = {
                let conn = ctx.runtime.db.read().conn();
                version_targets::Entity::find()
                    .filter(version_targets::Column::MediaItemId.eq(mid))
                    .order_by_asc(version_targets::Column::Id)
                    .all(conn)
                    .await?
            };
            let total = i32::try_from(targets.len().max(1)).unwrap_or(i32::MAX);
            let mut reports = Vec::with_capacity(targets.len());
            let mut total_added = 0usize;
            let mut total_updated = 0usize;
            let mut total_pruned = 0usize;
            for (idx, target) in targets.into_iter().enumerate() {
                if ctx.cancel.is_cancelled() {
                    anyhow::bail!("Media rescan job cancelled");
                }
                let current = i32::try_from(idx).unwrap_or(i32::MAX);
                ctx.report_progress(
                    current,
                    total,
                    Some(format!("Rescanning target {}/{}", idx + 1, total)),
                )
                .await?;
                let report = ctx
                    .runtime
                    .scanner
                    .scan_target(VersionTargetId::new(target.id), opts, ctx.cancel.clone())
                    .await?;
                total_added += report.files_added;
                total_updated += report.files_updated;
                total_pruned += report.files_pruned;
                reports.push(report);
            }
            ctx.report_progress(
                total,
                total,
                Some(format!(
                    "Rescanned {} target(s) ({} added, {} updated, {} pruned)",
                    reports.len(),
                    total_added,
                    total_updated,
                    total_pruned
                )),
            )
            .await?;
            return Ok(Some(json!({
                "media_item_id": mid,
                "targets_scanned": reports.len(),
                "reports": reports,
                "message": format!(
                    "Rescanned {} target(s) for media item {} ({} added, {} updated, {} pruned)",
                    reports.len(),
                    mid,
                    total_added,
                    total_updated,
                    total_pruned
                ),
            })));
        }

        if let Some(lid) = ctx
            .payload
            .get("library_id")
            .and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse::<i64>().ok()))
        {
            let report = ctx
                .runtime
                .scanner
                .scan_library_with_progress(
                    LibraryId::new(lid),
                    opts,
                    ctx.cancel.clone(),
                    Some(&ctx),
                )
                .await?;
            return Ok(Some(json!({
                "report": compact_scan_report_json(&report),
                "message": format!(
                    "Scanned library {} ({} discovered, {} file(s) added, {} pruned)",
                    lid, report.items_discovered, report.files_added, report.files_pruned
                ),
            })));
        }

        let refresh_metadata = ctx
            .payload
            .get("refresh_metadata")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let media_type_filter: Option<Vec<String>> = ctx
            .payload
            .get("media_types")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .filter(|v: &Vec<String>| !v.is_empty());

        let enabled_libs = {
            let conn = ctx.runtime.db.read().conn();
            let mut q = libraries::Entity::find()
                .filter(libraries::Column::Enabled.eq(true))
                .order_by_asc(libraries::Column::Id);
            if let Some(ref mts) = media_type_filter {
                q = q.filter(libraries::Column::MediaType.is_in(mts.clone()));
            }
            q.all(conn).await?
        };
        if refresh_metadata
            && let Some(mids) = ctx.payload.get("media_item_ids").and_then(Value::as_array)
        {
            for mid_val in mids {
                if ctx.cancel.is_cancelled() {
                    anyhow::bail!("Library scan job cancelled");
                }
                if let Some(mid) = mid_val.as_i64() {
                    let _ = tokio::time::timeout(
                        std::time::Duration::from_secs(10),
                        ctx.runtime.catalog.refresh_media_metadata(
                            marquee_domain::MediaItemId::new(mid),
                            Some(&ctx.runtime.quality),
                            &ctx.runtime.settings,
                        ),
                    )
                    .await;
                }
            }
        }
        const PROGRESS_SLICE: i32 = 1_000;
        let total = i32::try_from(enabled_libs.len()).unwrap_or(i32::MAX);
        let grand_total = total.max(1).saturating_mul(PROGRESS_SLICE);
        let mut reports = Vec::with_capacity(enabled_libs.len());
        for (idx, lib) in enabled_libs.into_iter().enumerate() {
            if ctx.cancel.is_cancelled() {
                anyhow::bail!("Library scan job cancelled");
            }
            let base = i32::try_from(idx)
                .unwrap_or(0)
                .saturating_mul(PROGRESS_SLICE);
            let slice = (base, PROGRESS_SLICE, grand_total);
            report_scan_progress(
                Some(&ctx),
                Some(slice),
                0,
                1,
                Some(format!("Scanning library '{}'", lib.name)),
            )
            .await;
            let report = ctx
                .runtime
                .scanner
                .scan_library_with_slice(
                    LibraryId::new(lib.id),
                    opts,
                    ctx.cancel.clone(),
                    Some(&ctx),
                    Some(slice),
                )
                .await?;
            reports.push(compact_scan_report_json(&report));
        }
        ctx.report_progress(
            grand_total,
            grand_total,
            Some("All enabled libraries scanned".to_string()),
        )
        .await?;

        Ok(Some(json!({
            "libraries": reports,
            "message": format!("Scanned {} enabled library(ies)", total),
        })))
    }
}

