//! Orphan `/downloads` storage hygiene HTTP routes (`/downloads/orphans/*`).
//!
//! Exposes read-only orphan report snapshots, async `202 Accepted` disk scan enqueueing,
//! interactive Admin scan-root configuration, and interactive 1-click orphan deletion.
//! Delegates all scanning, root disjointness checks, and pre-delete live client verification to
//! `marquee-core::acquisition::orphans`.
//! Invariants: `GET /downloads/orphans/report` uses `ReadDb` + instance cache only (zero writes);
//! `POST /downloads/orphans/delete` requires interactive `SessionUser` with `queue.manage` +
//! `library.delete`; `PUT /downloads/orphans/config` requires interactive `AdminSessionUser`.

use std::sync::Arc;

use axum::{Extension, Json, extract::State, http::StatusCode};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::{
    EnqueueJobRequest, JOB_ORPHAN_DOWNLOADS_AUDIT, OrphanDeleteFailure, OrphanDeleteOutcome,
    OrphanEntryKind, OrphanEntryView, OrphanReportSnapshot, OrphanScanReport,
    OrphanScanRootCandidate, UpdateAutomationSettingsInput, jobs::DEDUP_ORPHAN_DOWNLOADS_AUDIT,
};
use marquee_domain::{JobId, QueueClass};

use super::validate_vec_bound;
use crate::error::ApiError;
use crate::extractors::JsonObject;
use crate::middleware::{
    AdminSessionUser, RequireQueueManageAndSystemSettings, ServerState,
    SessionQueueManageAndLibraryDelete,
};
use crate::proxy::RequestContext;

const MAX_ORPHAN_DELETE_PATHS: usize = 500;
const MAX_ORPHAN_SCAN_ROOTS: usize = 32;

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OrphanEntryKindDto {
    File,
    Directory,
}

impl From<OrphanEntryKind> for OrphanEntryKindDto {
    fn from(v: OrphanEntryKind) -> Self {
        match v {
            OrphanEntryKind::File => Self::File,
            OrphanEntryKind::Directory => Self::Directory,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct OrphanEntryResponse {
    pub path: String,
    pub scan_root: String,
    pub name: String,
    pub kind: OrphanEntryKindDto,
    pub size_bytes: u64,
    pub reclaimable_bytes: u64,
    pub file_count: u64,
    pub hardlinked_file_count: u64,
    pub is_hardlinked: bool,
    pub modified_at: DateTime<Utc>,
    pub age_hours: i64,
}

impl From<OrphanEntryView> for OrphanEntryResponse {
    fn from(v: OrphanEntryView) -> Self {
        Self {
            path: v.path,
            scan_root: v.scan_root,
            name: v.name,
            kind: v.kind.into(),
            size_bytes: v.size_bytes,
            reclaimable_bytes: v.reclaimable_bytes,
            file_count: v.file_count,
            hardlinked_file_count: v.hardlinked_file_count,
            is_hardlinked: v.is_hardlinked,
            modified_at: v.modified_at,
            age_hours: v.age_hours,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct OrphanScanRootCandidateResponse {
    pub path: String,
    pub source: String,
    pub opted_in: bool,
    pub eligible: bool,
    pub ineligible_reason: Option<String>,
}

impl From<OrphanScanRootCandidate> for OrphanScanRootCandidateResponse {
    fn from(v: OrphanScanRootCandidate) -> Self {
        Self {
            path: v.path,
            source: v.source,
            opted_in: v.opted_in,
            eligible: v.eligible,
            ineligible_reason: v.ineligible_reason,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct OrphanScanReportResponse {
    pub scanned_at: DateTime<Utc>,
    pub scan_roots: Vec<String>,
    pub clients_checked: usize,
    pub min_orphan_age_hours: i32,
    pub entries: Vec<OrphanEntryResponse>,
    pub total_size_bytes: u64,
    pub total_reclaimable_bytes: u64,
    pub total_hardlinked_entries: usize,
}

impl From<OrphanScanReport> for OrphanScanReportResponse {
    fn from(v: OrphanScanReport) -> Self {
        Self {
            scanned_at: v.scanned_at,
            scan_roots: v.scan_roots,
            clients_checked: v.clients_checked,
            min_orphan_age_hours: v.min_orphan_age_hours,
            entries: v.entries.into_iter().map(Into::into).collect(),
            total_size_bytes: v.total_size_bytes,
            total_reclaimable_bytes: v.total_reclaimable_bytes,
            total_hardlinked_entries: v.total_hardlinked_entries,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct OrphanReportSnapshotResponse {
    pub report: Option<OrphanScanReportResponse>,
    pub candidates: Vec<OrphanScanRootCandidateResponse>,
    pub orphan_scan_roots: Vec<String>,
    pub min_orphan_age_hours: i32,
    pub orphan_health_threshold_gb: i32,
    pub read_only_mode: bool,
}

impl From<OrphanReportSnapshot> for OrphanReportSnapshotResponse {
    fn from(v: OrphanReportSnapshot) -> Self {
        Self {
            report: v.report.map(Into::into),
            candidates: v.candidates.into_iter().map(Into::into).collect(),
            orphan_scan_roots: v.orphan_scan_roots,
            min_orphan_age_hours: v.min_orphan_age_hours,
            orphan_health_threshold_gb: v.orphan_health_threshold_gb,
            read_only_mode: v.read_only_mode,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct OrphanScanAcceptedResponse {
    pub job_id: JobId,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct DeleteOrphansBody {
    pub paths: Vec<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct OrphanDeleteFailureResponse {
    pub path: String,
    pub reason: String,
}

impl From<OrphanDeleteFailure> for OrphanDeleteFailureResponse {
    fn from(v: OrphanDeleteFailure) -> Self {
        Self {
            path: v.path,
            reason: v.reason,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct OrphanDeleteOutcomeResponse {
    pub deleted_paths: Vec<String>,
    pub freed_bytes: u64,
    pub unlinked_bytes: u64,
    pub failed: Vec<OrphanDeleteFailureResponse>,
}

impl From<OrphanDeleteOutcome> for OrphanDeleteOutcomeResponse {
    fn from(v: OrphanDeleteOutcome) -> Self {
        Self {
            deleted_paths: v.deleted_paths,
            freed_bytes: v.freed_bytes,
            unlinked_bytes: v.unlinked_bytes,
            failed: v.failed.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateOrphanConfigBody {
    pub orphan_scan_roots: Vec<String>,
    pub min_orphan_age_hours: i32,
    pub orphan_health_threshold_gb: i32,
}

#[utoipa::path(
    get,
    path = "/downloads/orphans/report",
    tag = "Downloads",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Latest orphan downloads report and root candidates", body = OrphanReportSnapshotResponse))
)]
async fn get_orphan_report(
    State(state): State<Arc<ServerState>>,
    RequireQueueManageAndSystemSettings(_principal): RequireQueueManageAndSystemSettings,
) -> Result<Json<OrphanReportSnapshotResponse>, ApiError> {
    let snapshot = state
        .runtime
        .acquisition
        .get_orphan_report_snapshot()
        .await?;
    Ok(Json(snapshot.into()))
}

#[utoipa::path(
    post,
    path = "/downloads/orphans/scan",
    tag = "Downloads",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 202, description = "Orphan downloads scan job enqueued", body = OrphanScanAcceptedResponse))
)]
async fn trigger_orphan_scan(
    State(state): State<Arc<ServerState>>,
    RequireQueueManageAndSystemSettings(principal): RequireQueueManageAndSystemSettings,
) -> Result<(StatusCode, Json<OrphanScanAcceptedResponse>), ApiError> {
    let auto_cfg = state.runtime.settings.get_automation().await?;
    if auto_cfg.orphan_scan_roots.is_empty() {
        return Err(ApiError::validation(
            "orphan_scan_roots",
            "Configure at least one opted-in download root before scanning for orphans",
        ));
    }
    let job = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_ORPHAN_DOWNLOADS_AUDIT.to_string(),
            queue_class: QueueClass::DiskIo,
            dedup_key: Some(DEDUP_ORPHAN_DOWNLOADS_AUDIT.to_string()),
            priority: 0,
            payload: json!({}),
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(OrphanScanAcceptedResponse { job_id: job.job_id }),
    ))
}

#[utoipa::path(
    post,
    path = "/downloads/orphans/delete",
    tag = "Downloads",
    request_body = DeleteOrphansBody,
    security(("CookieAuth" = []), ("BearerAuth" = [])),
    responses((status = 200, description = "Selected orphan downloads deleted", body = OrphanDeleteOutcomeResponse))
)]
async fn delete_orphans(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionQueueManageAndLibraryDelete(principal): SessionQueueManageAndLibraryDelete,
    JsonObject(body): JsonObject<DeleteOrphansBody>,
) -> Result<Json<OrphanDeleteOutcomeResponse>, ApiError> {
    validate_vec_bound("paths", body.paths.len(), MAX_ORPHAN_DELETE_PATHS)?;
    let outcome = state
        .runtime
        .acquisition
        .delete_selected_orphans(body.paths)
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "downloads.orphans_deleted",
            None,
            &ctx,
            json!({
                "deleted_count": outcome.deleted_paths.len(),
                "failed_count": outcome.failed.len(),
                "freed_bytes": outcome.freed_bytes,
                "unlinked_bytes": outcome.unlinked_bytes,
            }),
        )
        .await;
    Ok(Json(outcome.into()))
}

#[utoipa::path(
    put,
    path = "/downloads/orphans/config",
    tag = "Downloads",
    request_body = UpdateOrphanConfigBody,
    security(("CookieAuth" = []), ("BearerAuth" = [])),
    responses((status = 200, description = "Orphan hygiene configuration updated", body = OrphanReportSnapshotResponse))
)]
async fn update_orphan_config(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AdminSessionUser(principal): AdminSessionUser,
    JsonObject(body): JsonObject<UpdateOrphanConfigBody>,
) -> Result<Json<OrphanReportSnapshotResponse>, ApiError> {
    validate_vec_bound(
        "orphan_scan_roots",
        body.orphan_scan_roots.len(),
        MAX_ORPHAN_SCAN_ROOTS,
    )?;
    state
        .runtime
        .acquisition
        .validate_orphan_scan_roots(&body.orphan_scan_roots)
        .await?;

    let mut next = state.runtime.settings.get_automation().await?;
    let roots_changed = next.orphan_scan_roots != body.orphan_scan_roots;
    let threshold_changed = next.orphan_health_threshold_gb != body.orphan_health_threshold_gb;
    next.orphan_scan_roots = body.orphan_scan_roots;
    next.min_orphan_age_hours = body.min_orphan_age_hours;
    next.orphan_health_threshold_gb = body.orphan_health_threshold_gb;

    let updated = state
        .runtime
        .settings
        .update_automation_with_secrets(UpdateAutomationSettingsInput {
            settings: next,
            cross_seed_api_key: None,
        })
        .await?;
    state
        .runtime
        .acquisition
        .on_orphan_config_changed(roots_changed, threshold_changed)
        .await;
    state
        .record_audit(
            Some(principal.user_id),
            "settings.orphan_hygiene_updated",
            None,
            &ctx,
            json!({
                "orphan_scan_roots": updated.settings.orphan_scan_roots,
                "min_orphan_age_hours": updated.settings.min_orphan_age_hours,
                "orphan_health_threshold_gb": updated.settings.orphan_health_threshold_gb,
            }),
        )
        .await;

    let snapshot = state
        .runtime
        .acquisition
        .get_orphan_report_snapshot()
        .await?;
    Ok(Json(snapshot.into()))
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(get_orphan_report))
        .routes(routes!(trigger_orphan_scan))
        .routes(routes!(delete_orphans))
        .routes(routes!(update_orphan_config))
}
