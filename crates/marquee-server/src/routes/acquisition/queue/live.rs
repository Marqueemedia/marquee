//! Live download queue, removal, manual import, mark-failed, and CDH HTTP handlers.
//!
//! Delegates live queue polling, item removal, manual imports, and CDH job triggers to
//! `marquee-core::acquisition` and `marquee-core::jobs`. Does *not* own release grabbing or
//! delayed grabs (`queue::grabs`).
//! Invariants: RBAC extractors run before Path/Query/JSON parsing; bulk removal deduplicates
//! `(client_id, external_id)` case-insensitively and redacts internal/secret errors.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde_json::json;
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::jobs::{DEDUP_CDH, target_search_scoped_dedup_key};
use marquee_core::{
    CoreError, EnqueueJobRequest, JOB_COMPLETED_DOWNLOAD_HANDLING, JOB_TARGET_SEARCH,
};
use marquee_domain::{DownloadClientId, QueueClass, TrackedDownloadId};
use marquee_integrations::http::redact_secrets_in_text;

use super::super::{MAX_EPISODE_IDS, MAX_EXTERNAL_ID_LEN, MAX_FILE_PATH_LEN, validate_vec_bound};
use super::{
    BulkRemoveQueueBody, BulkRemoveQueueResponse, ManualImportBody, MarkFailedBody,
    MarkFailedResponse, QueueEntryResponse, QueueStatusResponse, RemoveQueueQuery,
};
use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{
    RequireManualImportPerms, RequireQueueManage, RequireQueueView, ServerState,
};
use crate::proxy::RequestContext;
use crate::routes::jobs::AsyncJobAcceptedResponse;
use crate::routes::media_management::ImportFileResultResponse;

fn format_bulk_remove_error(err: &CoreError) -> String {
    match err {
        CoreError::Internal(inner) => {
            let safe = redact_secrets_in_text(&format!("{inner:?}"));
            tracing::error!(error = %safe, "bulk queue removal internal error");
            "Internal server error".to_string()
        }
        other => redact_secrets_in_text(&other.to_string()),
    }
}

#[utoipa::path(
    get,
    path = "/downloads/queue",
    tag = "Downloads",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Live download queue merged with tracked downloads", body = [QueueEntryResponse]),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn list_queue(
    State(state): State<Arc<ServerState>>,
    RequireQueueView(principal): RequireQueueView,
) -> Result<Json<Vec<QueueEntryResponse>>, ApiError> {
    state
        .check_interactive_rate_limit("downloads.queue.list", principal.user_id)
        .await?;
    let rows = state.runtime.acquisition.list_queue().await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    get,
    path = "/downloads/queue/status",
    tag = "Downloads",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Lightweight download queue summary counts and warning/error flags", body = QueueStatusResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn queue_status(
    State(state): State<Arc<ServerState>>,
    RequireQueueView(principal): RequireQueueView,
) -> Result<Json<QueueStatusResponse>, ApiError> {
    state
        .check_interactive_rate_limit("downloads.queue.status", principal.user_id)
        .await?;
    let status = state.runtime.acquisition.queue_status().await?;
    Ok(Json(status.into()))
}

#[utoipa::path(
    delete,
    path = "/downloads/queue/bulk",
    tag = "Downloads",
    request_body = BulkRemoveQueueBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Bulk queue removal result", body = BulkRemoveQueueResponse),
        (status = 400, description = "Invalid items payload", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn bulk_remove_queue_items(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireQueueManage(principal): RequireQueueManage,
    JsonObject(body): JsonObject<BulkRemoveQueueBody>,
) -> Result<Json<BulkRemoveQueueResponse>, ApiError> {
    state
        .check_ops_rate_limit("downloads.queue.bulk_remove", principal.user_id)
        .await?;
    if body.items.is_empty() || body.items.len() > 200 {
        return Err(ApiError::validation(
            "items",
            "items must contain between 1 and 200 entries",
        ));
    }
    let mut removed = 0usize;
    let mut failed = Vec::new();
    let mut seen = HashSet::with_capacity(body.items.len());
    for entry in &body.items {
        let ext = entry.external_id.trim();
        if ext.is_empty()
            || ext.chars().count() > MAX_EXTERNAL_ID_LEN
            || entry.external_id.chars().any(char::is_control)
        {
            failed.push(format!("{}: invalid external_id", entry.client_id.as_i64()));
            continue;
        }
        if !seen.insert((entry.client_id.as_i64(), ext.to_ascii_lowercase())) {
            continue;
        }
        match state
            .runtime
            .acquisition
            .remove_queue_item(entry.client_id, ext, body.delete_files, body.blocklist)
            .await
        {
            Ok(()) => removed += 1,
            Err(err) => failed.push(format!(
                "{}:{}: {}",
                entry.client_id.as_i64(),
                redact_secrets_in_text(ext),
                format_bulk_remove_error(&err)
            )),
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
    delete,
    path = "/downloads/queue/{client_id}/{external_id}",
    tag = "Downloads",
    params(
        ("client_id" = DownloadClientId, Path, description = "Download client ID"),
        ("external_id" = String, Path, description = "External download ID / hash"),
        RemoveQueueQuery
    ),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Queue item removed"),
        (status = 400, description = "Invalid external_id", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn remove_queue_item(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireQueueManage(principal): RequireQueueManage,
    Path((client_id, external_id)): Path<(i64, String)>,
    Query(q): Query<RemoveQueueQuery>,
) -> Result<StatusCode, ApiError> {
    state
        .check_interactive_rate_limit("downloads.queue.remove", principal.user_id)
        .await?;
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
    path = "/downloads/tracked/{id}/manual-import",
    tag = "Downloads",
    params(("id" = TrackedDownloadId, Path, description = "Tracked download ID")),
    request_body = ManualImportBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Manually imported download file", body = ImportFileResultResponse),
        (status = 400, description = "Invalid import request", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn manual_import_download(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireManualImportPerms(principal): RequireManualImportPerms,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<ManualImportBody>,
) -> Result<Json<ImportFileResultResponse>, ApiError> {
    state
        .check_ops_rate_limit("downloads.manual_import", principal.user_id)
        .await?;
    validate_vec_bound("episode_ids", body.episode_ids.len(), MAX_EPISODE_IDS)?;
    let trimmed_path = body.file_path.trim();
    if trimmed_path.is_empty()
        || trimmed_path.chars().count() > MAX_FILE_PATH_LEN
        || body.file_path.chars().any(char::is_control)
    {
        return Err(ApiError::validation(
            "file_path",
            format!(
                "file_path must be non-empty, at most {MAX_FILE_PATH_LEN} characters, and contain no control characters"
            ),
        ));
    }
    let res = state
        .runtime
        .acquisition
        .manual_import_tracked_download_with_options(
            TrackedDownloadId::new(id),
            PathBuf::from(trimmed_path),
            body.version_target_id,
            body.episode_ids,
            body.keep_open,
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
    path = "/downloads/tracked/{id}/mark-failed",
    tag = "Downloads",
    params(("id" = TrackedDownloadId, Path, description = "Tracked download ID")),
    request_body = MarkFailedBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Tracked download marked failed, optionally blocklisted and re-searched", body = MarkFailedResponse),
        (status = 400, description = "Invalid request", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 409, description = "Conflict", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn mark_tracked_download_failed(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireQueueManage(principal): RequireQueueManage,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<MarkFailedBody>,
) -> Result<Json<MarkFailedResponse>, ApiError> {
    state
        .check_interactive_rate_limit("downloads.tracked.mark_failed", principal.user_id)
        .await?;
    let res = state
        .runtime
        .acquisition
        .mark_tracked_download_failed(TrackedDownloadId::new(id), body.blocklist)
        .await?;
    let mut search_job_id = None;
    if body.trigger_search
        && let Some(tid) = res.version_target_id
    {
        let mut payload = json!({ "version_target_id": tid.as_i64() });
        if let Some(obj) = payload.as_object_mut() {
            if let Some(s) = res.season_number {
                obj.insert("season".to_string(), json!(s));
            }
            if let Some(e) = res.episode_number {
                obj.insert("episode".to_string(), json!(e));
            }
        }
        match state
            .runtime
            .jobs
            .enqueue(EnqueueJobRequest {
                kind: JOB_TARGET_SEARCH.to_string(),
                queue_class: QueueClass::ExternalApi,
                dedup_key: Some(target_search_scoped_dedup_key(
                    tid.as_i64(),
                    res.season_number,
                    res.episode_number,
                )),
                priority: 10,
                payload,
                max_attempts: 1,
                created_by_user_id: Some(principal.user_id),
            })
            .await
        {
            Ok(enqueued) => search_job_id = Some(enqueued.job_id),
            Err(err) => {
                tracing::warn!(
                    tracked_download_id = id,
                    version_target_id = tid.as_i64(),
                    error = %err,
                    "failed to enqueue follow-up search job after marking tracked download failed"
                );
            }
        }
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

#[utoipa::path(
    post,
    path = "/downloads/cdh/run",
    tag = "Downloads",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 202, description = "Completed download handling job queued", body = AsyncJobAcceptedResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn trigger_cdh(
    State(state): State<Arc<ServerState>>,
    RequireQueueManage(principal): RequireQueueManage,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    state
        .check_ops_rate_limit("downloads.cdh.run", principal.user_id)
        .await?;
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

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(list_queue))
        .routes(routes!(queue_status))
        .routes(routes!(bulk_remove_queue_items))
        .routes(routes!(remove_queue_item))
        .routes(routes!(manual_import_download))
        .routes(routes!(mark_tracked_download_failed))
        .routes(routes!(trigger_cdh))
}
