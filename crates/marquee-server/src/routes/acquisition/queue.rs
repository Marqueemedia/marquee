//! Download queue, release grabbing, delayed grabs, and CDH HTTP routes (`/downloads/queue/*`, `/downloads/grab`, `/downloads/delayed/*`).
//!
//! Delegates live queue polling, grab execution, manual import, mark-failed, and delayed grab
//! management to `marquee-core::acquisition` and `marquee-core::jobs`.
//! Invariants: queue reads require `queue.view`; mutations enforce `queue.manage`, `library.manage`, or `library.delete` when deleting files.

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::jobs::{DEDUP_CDH, target_search_dedup_key};
use marquee_core::{
    EnqueueJobRequest, GrabOutcome, GrabReleaseRequest, JOB_COMPLETED_DOWNLOAD_HANDLING,
    JOB_TARGET_SEARCH, MarkFailedResult, PendingDelayedGrabView, QueueEntryView, QueueStatusView,
    TrackedDownloadView,
};
use marquee_db::{PageRequest, Paginated};
use marquee_domain::{
    BlocklistId, DelayedGrabState, DownloadClientId, DownloadProtocol, DownloadState, EpisodeId,
    IndexerId, JobId, MediaItemId, PendingDelayedGrabId, QueueClass, TrackedDownloadId,
    VersionTargetId,
};
use marquee_integrations::QueueItem;
use marquee_integrations::http::redact_url_secrets;

use super::{MAX_EPISODE_IDS, MAX_EXTERNAL_ID_LEN, validate_vec_bound};
use crate::error::ApiError;
use crate::middleware::{AuthUser, ServerState};
use crate::middleware::{RequireManualImportPerms, RequireQueueManage};
use crate::proxy::RequestContext;
use crate::routes::jobs::AsyncJobAcceptedResponse;
use crate::routes::media_management::ImportFileResultResponse;

#[derive(Debug, Serialize, ToSchema)]
pub struct TrackedDownloadResponse {
    pub id: TrackedDownloadId,
    pub client_id: DownloadClientId,
    pub external_id: Option<String>,
    pub protocol: DownloadProtocol,
    pub category: Option<String>,
    pub release_title: String,
    pub indexer_id: Option<IndexerId>,
    pub indexer_name: Option<String>,
    pub media_item_id: Option<MediaItemId>,
    pub version_target_id: Option<VersionTargetId>,
    pub quality: Option<String>,
    pub custom_format_score: Option<i32>,
    pub size_bytes: Option<i64>,
    pub state: DownloadState,
    pub status_message: Option<String>,
    pub retry_count: i32,
    pub fallback_triggered: bool,
    pub files_checked: bool,
    pub episode_ids: Vec<EpisodeId>,
    pub stalled_since: Option<DateTime<Utc>>,
    pub grabbed_at: DateTime<Utc>,
    pub imported_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
}

impl From<TrackedDownloadView> for TrackedDownloadResponse {
    fn from(v: TrackedDownloadView) -> Self {
        Self {
            id: v.id,
            client_id: v.client_id,
            external_id: v.external_id,
            protocol: v.protocol,
            category: v.category,
            release_title: v.release_title,
            indexer_id: v.indexer_id,
            indexer_name: v.indexer_name,
            media_item_id: v.media_item_id,
            version_target_id: v.version_target_id,
            quality: v.quality,
            custom_format_score: v.custom_format_score,
            size_bytes: v.size_bytes,
            state: v.state,
            status_message: v.status_message,
            retry_count: v.retry_count,
            fallback_triggered: v.fallback_triggered,
            files_checked: v.files_checked,
            episode_ids: v.episode_ids,
            stalled_since: v.stalled_since,
            grabbed_at: v.grabbed_at,
            imported_at: v.imported_at,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct QueueEntryResponse {
    pub item: QueueItem,
    pub tracked_download: Option<TrackedDownloadResponse>,
}

impl From<QueueEntryView> for QueueEntryResponse {
    fn from(v: QueueEntryView) -> Self {
        Self {
            item: v.item,
            tracked_download: v.tracked_download.map(Into::into),
        }
    }
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct RemoveQueueQuery {
    #[serde(default)]
    pub delete_files: bool,
    #[serde(default)]
    pub blocklist: bool,
}

#[derive(Deserialize, ToSchema)]
pub struct GrabReleaseBody {
    pub version_target_id: VersionTargetId,
    #[serde(default)]
    pub episode_ids: Vec<EpisodeId>,
    pub release_title: String,
    pub download_url: String,
    pub protocol: DownloadProtocol,
    pub indexer_id: Option<IndexerId>,
    pub indexer_name: Option<String>,
    pub download_client_id: Option<DownloadClientId>,
    pub quality: Option<String>,
    pub custom_format_score: Option<i32>,
    pub size_bytes: Option<i64>,
    pub published_at: Option<DateTime<Utc>>,
    pub info_hash: Option<String>,
    #[serde(default)]
    pub is_season_pack: bool,
    #[serde(default)]
    pub bypass_delay: bool,
}

impl fmt::Debug for GrabReleaseBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GrabReleaseBody")
            .field("version_target_id", &self.version_target_id)
            .field("release_title", &self.release_title)
            .field("download_url", &redact_url_secrets(&self.download_url))
            .field("protocol", &self.protocol)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PendingDelayedGrabResponse {
    pub id: PendingDelayedGrabId,
    pub delay_profile_id: Option<i64>,
    pub media_item_id: MediaItemId,
    pub version_target_id: VersionTargetId,
    pub indexer_id: Option<IndexerId>,
    pub indexer_name: Option<String>,
    pub protocol: DownloadProtocol,
    pub release_title: String,
    pub quality: Option<String>,
    pub custom_format_score: Option<i32>,
    pub size_bytes: Option<i64>,
    pub reason: String,
    pub state: DelayedGrabState,
    pub episode_ids: Vec<EpisodeId>,
    pub published_at: DateTime<Utc>,
    pub grab_after_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<PendingDelayedGrabView> for PendingDelayedGrabResponse {
    fn from(v: PendingDelayedGrabView) -> Self {
        Self {
            id: v.id,
            delay_profile_id: v.delay_profile_id,
            media_item_id: v.media_item_id,
            version_target_id: v.version_target_id,
            indexer_id: v.indexer_id,
            indexer_name: v.indexer_name,
            protocol: v.protocol,
            release_title: v.release_title,
            quality: v.quality,
            custom_format_score: v.custom_format_score,
            size_bytes: v.size_bytes,
            reason: v.reason,
            state: v.state,
            episode_ids: v.episode_ids,
            published_at: v.published_at,
            grab_after_at: v.grab_after_at,
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum GrabOutcomeResponse {
    Grabbed(TrackedDownloadResponse),
    Delayed(PendingDelayedGrabResponse),
}

impl From<GrabOutcome> for GrabOutcomeResponse {
    fn from(o: GrabOutcome) -> Self {
        match o {
            GrabOutcome::Grabbed(t) => Self::Grabbed(t.into()),
            GrabOutcome::Delayed(d) => Self::Delayed(d.into()),
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ManualImportBody {
    pub file_path: String,
    pub version_target_id: VersionTargetId,
    #[serde(default)]
    pub episode_ids: Vec<EpisodeId>,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct DelayedQueryParams {
    pub state: Option<DelayedGrabState>,
    pub media_item_id: Option<MediaItemId>,
    pub page: Option<u64>,
    pub page_size: Option<u64>,
}

#[utoipa::path(
    get,
    path = "/downloads/queue",
    tag = "Downloads",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Live download queue merged with tracked downloads", body = [QueueEntryResponse]))
)]
async fn list_queue(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<Vec<QueueEntryResponse>>, ApiError> {
    principal.require_permission("queue.view")?;
    let rows = state.runtime.acquisition.list_queue().await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    delete,
    path = "/downloads/queue/{client_id}/{external_id}",
    tag = "Downloads",
    params(
        ("client_id" = DownloadClientId, Path, description = "Download client ID"),
        ("external_id" = String, Path, description = "External download ID / hash"),
        RemoveQueueQuery
    ),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 204, description = "Queue item removed"))
)]
async fn remove_queue_item(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Path((client_id, external_id)): Path<(i64, String)>,
    Query(q): Query<RemoveQueueQuery>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("queue.manage")?;
    let trimmed_id = external_id.trim();
    if trimmed_id.is_empty()
        || trimmed_id.chars().count() > MAX_EXTERNAL_ID_LEN
        || external_id.chars().any(char::is_control)
    {
        return Err(ApiError::validation(
            "external_id",
            format!(
                "external_id must be non-empty, at most {MAX_EXTERNAL_ID_LEN} characters, and contain no control characters"
            ),
        ));
    }
    state
        .runtime
        .acquisition
        .remove_queue_item(
            DownloadClientId::new(client_id),
            trimmed_id,
            q.delete_files,
            q.blocklist,
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "queue.item_removed",
            None,
            &ctx,
            json!({
                "client_id": client_id,
                "external_id": trimmed_id,
                "delete_files": q.delete_files,
                "blocklist": q.blocklist,
            }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/downloads/grab",
    tag = "Downloads",
    request_body = GrabReleaseBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Release grabbed or held by delay profile", body = GrabOutcomeResponse))
)]
async fn grab_release(
    State(state): State<Arc<ServerState>>,
    RequireQueueManage(principal): RequireQueueManage,
    Json(body): Json<GrabReleaseBody>,
) -> Result<Json<GrabOutcomeResponse>, ApiError> {
    principal.require_permission("queue.manage")?;
    validate_vec_bound("episode_ids", body.episode_ids.len(), MAX_EPISODE_IDS)?;
    if body.size_bytes.is_some_and(|n| n < 0) {
        return Err(ApiError::validation(
            "size_bytes",
            "size_bytes must be non-negative",
        ));
    }
    let outcome = state
        .runtime
        .acquisition
        .hold_or_grab_release(GrabReleaseRequest {
            version_target_id: body.version_target_id,
            episode_ids: body.episode_ids,
            release_title: body.release_title,
            download_url: body.download_url,
            protocol: body.protocol,
            indexer_id: body.indexer_id,
            indexer_name: body.indexer_name,
            download_client_id: body.download_client_id,
            quality: body.quality,
            custom_format_score: body.custom_format_score,
            size_bytes: body.size_bytes,
            published_at: body.published_at,
            info_hash: body.info_hash,
            is_season_pack: body.is_season_pack,
            bypass_delay: body.bypass_delay,
            fallback_triggered: false,
        })
        .await?;
    Ok(Json(outcome.into()))
}

#[utoipa::path(
    post,
    path = "/downloads/tracked/{id}/manual-import",
    tag = "Downloads",
    params(("id" = TrackedDownloadId, Path, description = "Tracked download ID")),
    request_body = ManualImportBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Manually imported download file", body = ImportFileResultResponse))
)]
async fn manual_import_download(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireManualImportPerms(principal): RequireManualImportPerms,
    Path(id): Path<i64>,
    Json(body): Json<ManualImportBody>,
) -> Result<Json<ImportFileResultResponse>, ApiError> {
    principal.require_permission("queue.manage")?;
    principal.require_permission("library.manage")?;
    principal.require_permission("library.delete")?;
    validate_vec_bound("episode_ids", body.episode_ids.len(), MAX_EPISODE_IDS)?;
    if body.file_path.trim().is_empty() || body.file_path.chars().any(char::is_control) {
        return Err(ApiError::validation(
            "file_path",
            "file_path must be non-empty and contain no control characters",
        ));
    }
    let res = state
        .runtime
        .acquisition
        .manual_import_tracked_download(
            TrackedDownloadId::new(id),
            PathBuf::from(body.file_path),
            body.version_target_id,
            body.episode_ids,
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "media.manual_import",
            None,
            &ctx,
            json!({
                "tracked_download_id": id,
                "version_target_id": body.version_target_id.as_i64(),
            }),
        )
        .await;
    Ok(Json(res.into()))
}

#[utoipa::path(
    post,
    path = "/downloads/cdh/run",
    tag = "Downloads",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 202, description = "Completed download handling job queued", body = AsyncJobAcceptedResponse))
)]
async fn trigger_cdh(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    principal.require_permission("queue.manage")?;
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_COMPLETED_DOWNLOAD_HANDLING.to_string(),
            queue_class: QueueClass::DiskIo,
            dedup_key: Some(DEDUP_CDH.to_string()),
            priority: 5,
            payload: json!({}),
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

#[utoipa::path(
    get,
    path = "/downloads/delayed",
    tag = "Downloads",
    params(DelayedQueryParams),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Paginated pending delayed grabs", body = Paginated<PendingDelayedGrabResponse>))
)]
async fn list_delayed_grabs(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(q): Query<DelayedQueryParams>,
) -> Result<Json<Paginated<PendingDelayedGrabResponse>>, ApiError> {
    principal.require_permission("queue.view")?;
    let page = PageRequest {
        page: q.page,
        page_size: q.page_size,
    };
    let res = state
        .runtime
        .acquisition
        .list_pending_delayed_grabs(q.state, q.media_item_id, page)
        .await?;
    Ok(Json(Paginated {
        items: res.items.into_iter().map(Into::into).collect(),
        page: res.page,
        page_size: res.page_size,
        total: res.total,
        has_more: res.has_more,
        next_cursor: res.next_cursor,
    }))
}

#[utoipa::path(
    post,
    path = "/downloads/delayed/{id}/grab-now",
    tag = "Downloads",
    params(("id" = PendingDelayedGrabId, Path, description = "Delayed grab ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Delayed release grabbed immediately", body = TrackedDownloadResponse))
)]
async fn grab_delayed_now(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<TrackedDownloadResponse>, ApiError> {
    principal.require_permission("queue.manage")?;
    let td = state
        .runtime
        .acquisition
        .grab_delayed_now(PendingDelayedGrabId::new(id))
        .await?;
    Ok(Json(td.into()))
}

#[utoipa::path(
    delete,
    path = "/downloads/delayed/{id}",
    tag = "Downloads",
    params(("id" = PendingDelayedGrabId, Path, description = "Delayed grab ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 204, description = "Delayed grab cancelled"))
)]
async fn cancel_delayed_grab(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("queue.manage")?;
    state
        .runtime
        .acquisition
        .cancel_delayed_grab(PendingDelayedGrabId::new(id))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Serialize, ToSchema)]
pub struct QueueStatusResponse {
    pub total_count: usize,
    pub count: usize,
    pub unknown_count: usize,
    pub errors: bool,
    pub warnings: bool,
    pub unknown_errors: bool,
    pub unknown_warnings: bool,
}

impl From<QueueStatusView> for QueueStatusResponse {
    fn from(v: QueueStatusView) -> Self {
        Self {
            total_count: v.total_count,
            count: v.count,
            unknown_count: v.unknown_count,
            errors: v.errors,
            warnings: v.warnings,
            unknown_errors: v.unknown_errors,
            unknown_warnings: v.unknown_warnings,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct BulkRemoveQueueItem {
    pub client_id: DownloadClientId,
    pub external_id: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct BulkRemoveQueueBody {
    pub items: Vec<BulkRemoveQueueItem>,
    #[serde(default)]
    pub delete_files: bool,
    #[serde(default)]
    pub blocklist: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct BulkRemoveQueueResponse {
    pub removed: usize,
    pub failed: Vec<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct MarkFailedBody {
    #[serde(default = "default_true_bool")]
    pub blocklist: bool,
    #[serde(default)]
    pub trigger_search: bool,
}

fn default_true_bool() -> bool {
    true
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MarkFailedResponse {
    pub blocklisted: bool,
    pub blocklist_entry_id: Option<BlocklistId>,
    pub version_target_id: Option<VersionTargetId>,
    pub media_item_id: Option<MediaItemId>,
    pub release_title: String,
    pub search_job_id: Option<JobId>,
}

impl MarkFailedResponse {
    pub(crate) fn from_result(r: MarkFailedResult, search_job_id: Option<JobId>) -> Self {
        Self {
            blocklisted: r.blocklisted,
            blocklist_entry_id: r.blocklist_entry_id,
            version_target_id: r.version_target_id,
            media_item_id: r.media_item_id,
            release_title: r.release_title,
            search_job_id,
        }
    }
}

#[utoipa::path(
    get,
    path = "/downloads/queue/status",
    tag = "Downloads",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Lightweight download queue summary counts and warning/error flags", body = QueueStatusResponse))
)]
async fn queue_status(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<QueueStatusResponse>, ApiError> {
    principal.require_permission("queue.view")?;
    let status = state.runtime.acquisition.queue_status().await?;
    Ok(Json(status.into()))
}

#[utoipa::path(
    delete,
    path = "/downloads/queue/bulk",
    tag = "Downloads",
    request_body = BulkRemoveQueueBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Bulk queue removal result", body = BulkRemoveQueueResponse))
)]
async fn bulk_remove_queue_items(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireQueueManage(principal): RequireQueueManage,
    Json(body): Json<BulkRemoveQueueBody>,
) -> Result<Json<BulkRemoveQueueResponse>, ApiError> {
    principal.require_permission("queue.manage")?;
    if body.items.is_empty() || body.items.len() > 200 {
        return Err(ApiError::validation(
            "items",
            "items must contain between 1 and 200 entries",
        ));
    }
    let mut removed = 0usize;
    let mut failed = Vec::new();
    for entry in &body.items {
        let ext = entry.external_id.trim();
        if ext.is_empty() || ext.chars().count() > MAX_EXTERNAL_ID_LEN {
            failed.push(format!("{}: invalid external_id", entry.client_id.as_i64()));
            continue;
        }
        match state
            .runtime
            .acquisition
            .remove_queue_item(entry.client_id, ext, body.delete_files, body.blocklist)
            .await
        {
            Ok(()) => removed += 1,
            Err(err) => failed.push(format!("{}:{}: {err}", entry.client_id.as_i64(), ext)),
        }
    }
    state
        .record_audit(
            Some(principal.user_id),
            "queue.bulk_removed",
            None,
            &ctx,
            json!({
                "requested": body.items.len(),
                "removed": removed,
                "failed": failed.len(),
                "delete_files": body.delete_files,
                "blocklist": body.blocklist,
            }),
        )
        .await;
    Ok(Json(BulkRemoveQueueResponse { removed, failed }))
}

#[utoipa::path(
    post,
    path = "/downloads/tracked/{id}/mark-failed",
    tag = "Downloads",
    params(("id" = TrackedDownloadId, Path, description = "Tracked download ID")),
    request_body = MarkFailedBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Tracked download marked failed, optionally blocklisted and re-searched", body = MarkFailedResponse))
)]
async fn mark_tracked_download_failed(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireQueueManage(principal): RequireQueueManage,
    Path(id): Path<i64>,
    Json(body): Json<MarkFailedBody>,
) -> Result<Json<MarkFailedResponse>, ApiError> {
    principal.require_permission("queue.manage")?;
    let res = state
        .runtime
        .acquisition
        .mark_tracked_download_failed(TrackedDownloadId::new(id), body.blocklist)
        .await?;
    let mut search_job_id = None;
    if body.trigger_search
        && let Some(tid) = res.version_target_id
        && let Ok(enqueued) = state
            .runtime
            .jobs
            .enqueue(EnqueueJobRequest {
                kind: JOB_TARGET_SEARCH.to_string(),
                queue_class: QueueClass::ExternalApi,
                dedup_key: Some(target_search_dedup_key(tid.as_i64())),
                priority: 10,
                payload: json!({ "version_target_id": tid.as_i64() }),
                max_attempts: 1,
                created_by_user_id: Some(principal.user_id),
            })
            .await
    {
        search_job_id = Some(enqueued.job_id);
    }
    state
        .record_audit(
            Some(principal.user_id),
            "downloads.marked_failed",
            None,
            &ctx,
            json!({
                "tracked_download_id": id,
                "blocklist": body.blocklist,
                "trigger_search": body.trigger_search,
                "search_job_id": search_job_id.map(|j| j.as_i64()),
            }),
        )
        .await;
    Ok(Json(MarkFailedResponse::from_result(res, search_job_id)))
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(list_queue))
        .routes(routes!(queue_status))
        .routes(routes!(bulk_remove_queue_items))
        .routes(routes!(remove_queue_item))
        .routes(routes!(grab_release))
        .routes(routes!(manual_import_download))
        .routes(routes!(mark_tracked_download_failed))
        .routes(routes!(trigger_cdh))
        .routes(routes!(list_delayed_grabs))
        .routes(routes!(grab_delayed_now))
        .routes(routes!(cancel_delayed_grab))
}
