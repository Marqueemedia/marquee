//! Single-target and bulk organize preview/apply HTTP handlers and DTOs.
//!
//! Owns DTO mapping, `JsonObject` validation, safe-mode guards, rate limiting, audit logging,
//! and async job enqueueing for `JOB_ORGANIZE_APPLY` / `JOB_ORGANIZE_APPLY_BULK`.
//! Does *not* execute file renames inline (delegates to `ImporterService` and `JobEngine`).
//! Invariants: bulk apply with explicit `target_ids` uses a deterministic sorted-ID SHA-256
//! `dedup_key` so duplicate requests coalesce cleanly.

use super::*;
use crate::extractors::JsonObject;
use crate::middleware::RequireLibraryManage;

#[derive(Debug, Serialize, ToSchema)]
pub struct OrganizePreviewItemResponse {
    pub media_file_id: MediaFileId,
    pub current_relative_path: String,
    pub proposed_relative_path: String,
    pub changed: bool,
}

impl From<OrganizePreviewItem> for OrganizePreviewItemResponse {
    fn from(v: OrganizePreviewItem) -> Self {
        Self {
            media_file_id: v.media_file_id,
            current_relative_path: v.current_relative_path,
            proposed_relative_path: v.proposed_relative_path,
            changed: v.changed,
        }
    }
}

fn default_bulk_page() -> u64 {
    1
}

fn default_bulk_page_size() -> u64 {
    50
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct BulkOrganizePreviewBody {
    pub library_id: Option<LibraryId>,
    pub target_ids: Option<Vec<VersionTargetId>>,
    pub search: Option<String>,
    #[serde(default = "default_true")]
    pub only_changed: bool,
    #[serde(default = "default_bulk_page")]
    pub page: u64,
    #[serde(default = "default_bulk_page_size")]
    pub page_size: u64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct BulkOrganizeTargetPreviewResponse {
    pub version_target_id: VersionTargetId,
    pub media_item_id: MediaItemId,
    pub library_id: LibraryId,
    pub media_type: String,
    pub title: String,
    pub year: Option<i32>,
    pub label: String,
    pub total_files: usize,
    pub changed_files: usize,
    pub items: Vec<OrganizePreviewItemResponse>,
}

impl From<BulkOrganizeTargetPreview> for BulkOrganizeTargetPreviewResponse {
    fn from(v: BulkOrganizeTargetPreview) -> Self {
        Self {
            version_target_id: v.version_target_id,
            media_item_id: v.media_item_id,
            library_id: v.library_id,
            media_type: v.media_type,
            title: v.title,
            year: v.year,
            label: v.label,
            total_files: v.total_files,
            changed_files: v.changed_files,
            items: v.items.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct BulkOrganizePreviewPageResponse {
    pub total_targets_scanned: usize,
    pub targets_needing_rename: usize,
    pub files_to_rename: usize,
    pub clean_targets: usize,
    pub total: usize,
    pub page: u64,
    pub page_size: u64,
    pub has_more: bool,
    pub items: Vec<BulkOrganizeTargetPreviewResponse>,
}

impl From<BulkOrganizePreviewResponse> for BulkOrganizePreviewPageResponse {
    fn from(v: BulkOrganizePreviewResponse) -> Self {
        Self {
            total_targets_scanned: v.total_targets_scanned,
            targets_needing_rename: v.targets_needing_rename,
            files_to_rename: v.files_to_rename,
            clean_targets: v.clean_targets,
            total: v.total,
            page: v.page,
            page_size: v.page_size,
            has_more: v.has_more,
            items: v.items.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct BulkOrganizeApplyBody {
    pub library_id: Option<LibraryId>,
    pub target_ids: Option<Vec<VersionTargetId>>,
    #[serde(default)]
    pub exclude_target_ids: Vec<VersionTargetId>,
    pub search: Option<String>,
}


#[utoipa::path(
    get,
    path = "/media-management/organize/preview/{target_id}",
    tag = "MediaManagement",
    params(("target_id" = VersionTargetId, Path, description = "Version target ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Proposed file renames for target", body = [OrganizePreviewItemResponse]),
        (status = 400, description = "Invalid ID", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn organize_preview(
    State(state): State<Arc<ServerState>>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Path(target_id): Path<i64>,
) -> Result<Json<Vec<OrganizePreviewItemResponse>>, ApiError> {
    state
        .check_interactive_rate_limit("media_management.organize_preview", principal.user_id)
        .await?;
    let items = state
        .runtime
        .importer
        .preview_organize(VersionTargetId::new(target_id))
        .await?;
    Ok(Json(items.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/media-management/organize/apply/{target_id}",
    tag = "MediaManagement",
    params(("target_id" = VersionTargetId, Path, description = "Version target ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 202, description = "Organize apply job queued", body = AsyncJobAcceptedResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Target not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn organize_apply(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Path(target_id): Path<i64>,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    state
        .check_ops_rate_limit("media_management.organize_apply", principal.user_id)
        .await?;
    if target_id <= 0 {
        return Err(ApiError::validation(
            "target_id",
            "target_id must be a positive integer",
        ));
    }
    let _ = state
        .runtime
        .targets
        .get_target(VersionTargetId::new(target_id))
        .await?;
    let cfg = state
        .runtime
        .importer
        .get_media_management_config()
        .await?;
    if cfg.read_only_mode {
        return Err(marquee_core::CoreError::Forbidden(
            "Read-Only Safe Mode is enabled; organize renames are blocked".to_string(),
        )
        .into());
    }
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_ORGANIZE_APPLY.to_string(),
            queue_class: QueueClass::DiskIo,
            dedup_key: Some(organize_apply_dedup_key(target_id)),
            priority: 5,
            payload: json!({ "target_id": target_id }),
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "media_management.organize_queued",
            None,
            &ctx,
            json!({ "target_id": target_id, "job_id": enqueued.job_id.as_i64() }),
        )
        .await;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

#[utoipa::path(
    post,
    path = "/media-management/organize/preview-bulk",
    tag = "MediaManagement",
    request_body = BulkOrganizePreviewBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Paginated server-side bulk organize preview across a library or target list", body = BulkOrganizePreviewPageResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Library or target not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn organize_preview_bulk(
    State(state): State<Arc<ServerState>>,
    RequireLibraryManage(principal): RequireLibraryManage,
    JsonObject(body): JsonObject<BulkOrganizePreviewBody>,
) -> Result<Json<BulkOrganizePreviewPageResponse>, ApiError> {
    state
        .check_ops_rate_limit("media_management.organize_preview_bulk", principal.user_id)
        .await?;
    if let Some(ref ids) = body.target_ids
        && ids.len() > 10_000
    {
        return Err(ApiError::BadRequest(
            "target_ids cannot exceed 10,000 entries".to_string(),
        ));
    }
    let res = state
        .runtime
        .importer
        .preview_organize_bulk(BulkOrganizePreviewQuery {
            library_id: body.library_id,
            target_ids: body.target_ids,
            search: body.search,
            only_changed: body.only_changed,
            page: body.page,
            page_size: body.page_size,
        })
        .await?;
    Ok(Json(res.into()))
}

#[utoipa::path(
    post,
    path = "/media-management/organize/apply-bulk",
    tag = "MediaManagement",
    request_body = BulkOrganizeApplyBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 202, description = "Single cancellable bulk organize job queued", body = AsyncJobAcceptedResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Library or target not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn organize_apply_bulk(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    JsonObject(body): JsonObject<BulkOrganizeApplyBody>,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    state
        .check_ops_rate_limit("media_management.organize_apply_bulk", principal.user_id)
        .await?;
    let cfg = state
        .runtime
        .importer
        .get_media_management_config()
        .await?;
    if cfg.read_only_mode {
        return Err(marquee_core::CoreError::Forbidden(
            "Read-Only Safe Mode is enabled; organize renames are blocked".to_string(),
        )
        .into());
    }
    if let Some(ref ids) = body.target_ids {
        if ids.is_empty() {
            return Err(ApiError::BadRequest(
                "target_ids cannot be empty when specified".to_string(),
            ));
        }
        if ids.len() > 10_000 {
            return Err(ApiError::BadRequest(
                "target_ids cannot exceed 10,000 entries".to_string(),
            ));
        }
    }
    if body.exclude_target_ids.len() > 10_000 {
        return Err(ApiError::BadRequest(
            "exclude_target_ids cannot exceed 10,000 entries".to_string(),
        ));
    }
    state
        .runtime
        .importer
        .validate_bulk_organize_scope(
            body.library_id,
            body.target_ids.as_deref(),
            &body.exclude_target_ids,
            body.search.as_deref(),
        )
        .await?;

    let target_count = body.target_ids.as_ref().map(Vec::len);
    let exclude_count = body.exclude_target_ids.len();
    let search_present = body
        .search
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let library_id_for_audit = body.library_id.map(|l| l.as_i64());
    let dedup_key = Some(marquee_core::jobs::organize_apply_bulk_scope_dedup_key(
        body.library_id,
        body.target_ids.as_deref(),
        &body.exclude_target_ids,
        body.search.as_deref(),
    ));

    let req = BulkOrganizeApplyRequest {
        library_id: body.library_id,
        target_ids: body.target_ids,
        exclude_target_ids: body.exclude_target_ids,
        search: body.search,
    };
    let payload = serde_json::to_value(&req).map_err(|e| {
        ApiError::Internal(anyhow::anyhow!(
            "failed serializing bulk organize payload: {e}"
        ))
    })?;

    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_ORGANIZE_APPLY_BULK.to_string(),
            queue_class: QueueClass::DiskIo,
            dedup_key,
            priority: 4,
            payload,
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "media_management.organize_bulk_queued",
            None,
            &ctx,
            json!({
                "library_id": library_id_for_audit,
                "target_count": target_count,
                "exclude_count": exclude_count,
                "search_present": search_present,
                "job_id": enqueued.job_id.as_i64(),
            }),
        )
        .await;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

