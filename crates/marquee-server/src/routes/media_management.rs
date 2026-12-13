use std::path::PathBuf;
use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::{
    AddImportExclusionInput, BulkOrganizeApplyRequest, BulkOrganizePreviewQuery,
    BulkOrganizePreviewResponse, BulkOrganizeTargetPreview, EnqueueJobRequest,
    ImportExclusionView, ImportFileRequest, ImportFileResult, ImportMode, JOB_ORGANIZE_APPLY,
    JOB_ORGANIZE_APPLY_BULK, JOB_RECYCLE_BIN_CLEANUP, OrganizeApplyReport, OrganizePreviewItem,
    TransferOutcome,
};
use marquee_db::{PageRequest, Paginated};
use marquee_domain::hygiene::HygienePolicy;
use marquee_domain::naming::{
    MediaManagementConfig, NamingPreviewSet, TokenDoc, generate_previews, token_reference,
};
use marquee_domain::{
    ActivityHistoryId, DownloadProtocol, EpisodeId, ImportExclusionId, LibraryId, MediaFileId,
    MediaItemId, MediaType, QueueClass, TrackedDownloadId, VersionTargetId,
};

use crate::error::ApiError;
use crate::middleware::{AuthUser, ServerState};
use crate::routes::jobs::AsyncJobAcceptedResponse;
use crate::routes::media::MediaFileResponse;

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

#[derive(Debug, Serialize, ToSchema)]
pub struct OrganizeApplyReportResponse {
    pub target_id: VersionTargetId,
    pub renamed_count: usize,
    pub skipped_count: usize,
    pub items: Vec<OrganizePreviewItemResponse>,
}

impl From<OrganizeApplyReport> for OrganizeApplyReportResponse {
    fn from(v: OrganizeApplyReport) -> Self {
        Self {
            target_id: v.target_id,
            renamed_count: v.renamed_count,
            skipped_count: v.skipped_count,
            items: v.items.into_iter().map(Into::into).collect(),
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

#[derive(Debug, Clone, Copy, Default, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ImportModeDto {
    #[default]
    Auto,
    HardlinkOrCopy,
    Copy,
    Move,
}

impl From<ImportModeDto> for ImportMode {
    fn from(m: ImportModeDto) -> Self {
        match m {
            ImportModeDto::Auto => Self::Auto,
            ImportModeDto::HardlinkOrCopy => Self::HardlinkOrCopy,
            ImportModeDto::Copy => Self::Copy,
            ImportModeDto::Move => Self::Move,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ImportFileBody {
    pub source_path: String,
    pub version_target_id: VersionTargetId,
    #[serde(default)]
    pub episode_ids: Vec<EpisodeId>,
    #[serde(default)]
    pub mode: ImportModeDto,
    #[serde(default = "default_true")]
    pub replace_existing: bool,
    pub tracked_download_id: Option<TrackedDownloadId>,
    pub source_title: Option<String>,
    pub protocol: Option<DownloadProtocol>,
    pub indexer_name: Option<String>,
    pub download_client_name: Option<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ImportFileResultResponse {
    pub media_file: MediaFileResponse,
    pub destination_path: String,
    pub relative_path: String,
    pub transfer_outcome: String,
    pub is_upgrade: bool,
    pub replaced_files: Vec<String>,
    pub recycled_paths: Vec<String>,
    pub extra_files_imported: Vec<String>,
    pub activity_history_id: ActivityHistoryId,
}

impl From<ImportFileResult> for ImportFileResultResponse {
    fn from(v: ImportFileResult) -> Self {
        let outcome = match v.transfer_outcome {
            TransferOutcome::Hardlinked => "hardlinked",
            TransferOutcome::Copied => "copied",
            TransferOutcome::Moved => "moved",
            TransferOutcome::AlreadyInPlace => "already_in_place",
        };
        Self {
            media_file: v.media_file.into(),
            destination_path: v.destination_path.to_string_lossy().to_string(),
            relative_path: v.relative_path,
            transfer_outcome: outcome.to_string(),
            is_upgrade: v.is_upgrade,
            replaced_files: v.replaced_files,
            recycled_paths: v
                .recycled_paths
                .into_iter()
                .map(|p| p.to_string_lossy().to_string())
                .collect(),
            extra_files_imported: v.extra_files_imported,
            activity_history_id: v.activity_history_id,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ImportExclusionResponse {
    pub id: ImportExclusionId,
    pub media_type: MediaType,
    pub tmdb_id: i32,
    pub title: String,
    pub year: Option<i32>,
    pub created_at: DateTime<Utc>,
}

impl From<ImportExclusionView> for ImportExclusionResponse {
    fn from(v: ImportExclusionView) -> Self {
        Self {
            id: v.id,
            media_type: v.media_type,
            tmdb_id: v.tmdb_id,
            title: v.title,
            year: v.year,
            created_at: v.created_at,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct AddImportExclusionBody {
    pub media_type: MediaType,
    pub tmdb_id: i32,
    pub title: String,
    pub year: Option<i32>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MediaManagementRuntimeResponse {
    pub read_only_mode: bool,
    pub read_only_env_locked: bool,
    pub recycle_bin_enabled: bool,
    pub recycle_bin_path: Option<String>,
}

#[utoipa::path(
    get,
    path = "/media-management/runtime",
    tag = "MediaManagement",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Read-only safe mode and recycle bin runtime flags", body = MediaManagementRuntimeResponse))
)]
async fn get_runtime_flags(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<MediaManagementRuntimeResponse>, ApiError> {
    principal.require_permission("library.view")?;
    let cfg = state.runtime.importer.get_media_management_config().await?;
    let read_only_env_locked = marquee_core::is_read_only_env_locked();
    let rb = cfg
        .recycle_bin_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let can_see_path = principal.has_permission("library.delete")
        || principal.has_permission("system.settings");
    Ok(Json(MediaManagementRuntimeResponse {
        read_only_mode: read_only_env_locked || cfg.read_only_mode,
        read_only_env_locked,
        recycle_bin_enabled: rb.is_some(),
        recycle_bin_path: if can_see_path { rb } else { None },
    }))
}

#[utoipa::path(
    get,
    path = "/media-management/config",
    tag = "MediaManagement",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Media management and naming config", body = MediaManagementConfig))
)]
async fn get_config(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<MediaManagementConfig>, ApiError> {
    principal.require_permission("system.settings")?;
    let cfg = state.runtime.importer.get_media_management_config().await?;
    Ok(Json(cfg))
}

#[utoipa::path(
    put,
    path = "/media-management/config",
    tag = "MediaManagement",
    request_body = MediaManagementConfig,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Media management config updated", body = MediaManagementConfig))
)]
async fn update_config(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Json(cfg): Json<MediaManagementConfig>,
) -> Result<Json<MediaManagementConfig>, ApiError> {
    principal.require_permission("system.settings")?;
    let saved = state
        .runtime
        .importer
        .update_media_management_config(cfg)
        .await?;
    Ok(Json(saved))
}

#[utoipa::path(
    get,
    path = "/media-management/hygiene",
    tag = "MediaManagement",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Download hygiene policy", body = HygienePolicy))
)]
async fn get_hygiene(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<HygienePolicy>, ApiError> {
    principal.require_permission("system.settings")?;
    let pol = state.runtime.importer.get_hygiene_policy().await?;
    Ok(Json(pol))
}

#[utoipa::path(
    put,
    path = "/media-management/hygiene",
    tag = "MediaManagement",
    request_body = HygienePolicy,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Download hygiene policy updated", body = HygienePolicy))
)]
async fn update_hygiene(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Json(pol): Json<HygienePolicy>,
) -> Result<Json<HygienePolicy>, ApiError> {
    principal.require_permission("system.settings")?;
    state
        .runtime
        .importer
        .update_hygiene_policy(pol.clone())
        .await?;
    Ok(Json(pol))
}

#[derive(Debug, Serialize, ToSchema)]
pub struct NamingPresetsResponse {
    pub trash: MediaManagementConfig,
    pub plex: MediaManagementConfig,
    pub jellyfin: MediaManagementConfig,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct NamingReferenceResponse {
    pub tokens: Vec<TokenDoc>,
    pub presets: NamingPresetsResponse,
    pub ffprobe_available: bool,
    pub read_only_env_locked: bool,
}

#[utoipa::path(
    get,
    path = "/media-management/naming/reference",
    tag = "MediaManagement",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Available naming template tokens, recommended presets, and media handling runtime flags", body = NamingReferenceResponse))
)]
async fn naming_reference(
    AuthUser(principal): AuthUser,
) -> Result<Json<NamingReferenceResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let ffprobe_available = marquee_integrations::mediainfo::ffprobe_available().await;
    Ok(Json(NamingReferenceResponse {
        tokens: token_reference(),
        presets: NamingPresetsResponse {
            trash: MediaManagementConfig::preset_trash(),
            plex: MediaManagementConfig::preset_plex(),
            jellyfin: MediaManagementConfig::preset_jellyfin(),
        },
        ffprobe_available,
        read_only_env_locked: marquee_core::is_read_only_env_locked(),
    }))
}

#[utoipa::path(
    post,
    path = "/media-management/naming/preview",
    tag = "MediaManagement",
    request_body = MediaManagementConfig,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Sample rendered movie, series, and anime file paths", body = NamingPreviewSet))
)]
async fn naming_preview(
    AuthUser(principal): AuthUser,
    Json(cfg): Json<MediaManagementConfig>,
) -> Result<Json<NamingPreviewSet>, ApiError> {
    principal.require_permission("system.settings")?;
    Ok(Json(generate_previews(&cfg)))
}

#[utoipa::path(
    get,
    path = "/media-management/organize/preview/{target_id}",
    tag = "MediaManagement",
    params(("target_id" = VersionTargetId, Path, description = "Version target ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Proposed file renames for target", body = [OrganizePreviewItemResponse]))
)]
async fn organize_preview(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(target_id): Path<i64>,
) -> Result<Json<Vec<OrganizePreviewItemResponse>>, ApiError> {
    principal.require_permission("library.manage")?;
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
    responses((status = 202, description = "Organize apply job queued", body = AsyncJobAcceptedResponse))
)]
async fn organize_apply(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(target_id): Path<i64>,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    principal.require_permission("library.manage")?;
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
            dedup_key: Some(format!("organize_apply:{target_id}")),
            priority: 5,
            payload: json!({ "target_id": target_id }),
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

#[utoipa::path(
    post,
    path = "/media-management/organize/preview-bulk",
    tag = "MediaManagement",
    request_body = BulkOrganizePreviewBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Paginated server-side bulk organize preview across a library or target list", body = BulkOrganizePreviewPageResponse))
)]
async fn organize_preview_bulk(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Json(body): Json<BulkOrganizePreviewBody>,
) -> Result<Json<BulkOrganizePreviewPageResponse>, ApiError> {
    principal.require_permission("library.manage")?;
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
    responses((status = 202, description = "Single cancellable bulk organize job queued", body = AsyncJobAcceptedResponse))
)]
async fn organize_apply_bulk(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Json(body): Json<BulkOrganizeApplyBody>,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    principal.require_permission("library.manage")?;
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

    let dedup_key = if body.target_ids.is_some() {
        None
    } else if let Some(lid) = body.library_id {
        Some(format!("organize_apply_bulk:lib:{}", lid.as_i64()))
    } else {
        Some("organize_apply_bulk:all".to_string())
    };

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
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

#[utoipa::path(
    post,
    path = "/media-management/import",
    tag = "MediaManagement",
    request_body = ImportFileBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "File imported into target", body = ImportFileResultResponse))
)]
async fn import_file(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Json(body): Json<ImportFileBody>,
) -> Result<Json<ImportFileResultResponse>, ApiError> {
    principal.require_permission("library.manage")?;
    if body.episode_ids.len() > 500 {
        return Err(ApiError::BadRequest(
            "episode_ids cannot exceed 500 entries".to_string(),
        ));
    }
    let res = state
        .runtime
        .importer
        .import_file(ImportFileRequest {
            source_path: PathBuf::from(body.source_path),
            version_target_id: body.version_target_id,
            episode_ids: body.episode_ids,
            mode: body.mode.into(),
            replace_existing: body.replace_existing,
            tracked_download_id: body.tracked_download_id,
            source_title: body.source_title,
            protocol: body.protocol,
            indexer_name: body.indexer_name,
            download_client_name: body.download_client_name,
        })
        .await?;
    Ok(Json(res.into()))
}

#[utoipa::path(
    post,
    path = "/media-management/recycle-bin/cleanup",
    tag = "MediaManagement",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 202, description = "Recycle bin cleanup job queued", body = AsyncJobAcceptedResponse))
)]
async fn trigger_recycle_bin_cleanup(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    principal.require_permission("system.settings")?;
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_RECYCLE_BIN_CLEANUP.to_string(),
            queue_class: QueueClass::DiskIo,
            dedup_key: Some("recycle_bin_cleanup".to_string()),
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
    path = "/media-management/exclusions",
    tag = "MediaManagement",
    params(PageRequest),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Paginated import exclusions", body = Paginated<ImportExclusionResponse>))
)]
async fn list_exclusions(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(page): Query<PageRequest>,
) -> Result<Json<Paginated<ImportExclusionResponse>>, ApiError> {
    principal.require_permission("library.view")?;
    let rows = state.runtime.targets.list_import_exclusions(page).await?;
    Ok(Json(Paginated {
        items: rows.items.into_iter().map(Into::into).collect(),
        page: rows.page,
        page_size: rows.page_size,
        total: rows.total,
        has_more: rows.has_more,
        next_cursor: rows.next_cursor,
    }))
}

#[utoipa::path(
    post,
    path = "/media-management/exclusions",
    tag = "MediaManagement",
    request_body = AddImportExclusionBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 201, description = "Import exclusion added", body = ImportExclusionResponse))
)]
async fn add_exclusion(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Json(body): Json<AddImportExclusionBody>,
) -> Result<(StatusCode, Json<ImportExclusionResponse>), ApiError> {
    principal.require_permission("library.manage")?;
    let saved = state
        .runtime
        .targets
        .add_import_exclusion(AddImportExclusionInput {
            media_type: body.media_type,
            tmdb_id: body.tmdb_id,
            title: body.title,
            year: body.year,
        })
        .await?;
    Ok((StatusCode::CREATED, Json(saved.into())))
}

#[utoipa::path(
    delete,
    path = "/media-management/exclusions/{id}",
    tag = "MediaManagement",
    params(("id" = ImportExclusionId, Path, description = "Import exclusion ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 204, description = "Import exclusion removed"))
)]
async fn delete_exclusion(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("library.manage")?;
    state
        .runtime
        .targets
        .remove_import_exclusion(ImportExclusionId::new(id))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(get_runtime_flags))
        .routes(routes!(get_config, update_config))
        .routes(routes!(get_hygiene, update_hygiene))
        .routes(routes!(naming_reference))
        .routes(routes!(naming_preview))
        .routes(routes!(organize_preview))
        .routes(routes!(organize_apply))
        .routes(routes!(organize_preview_bulk))
        .routes(routes!(organize_apply_bulk))
        .routes(routes!(import_file))
        .routes(routes!(trigger_recycle_bin_cleanup))
        .routes(routes!(list_exclusions, add_exclusion))
        .routes(routes!(delete_exclusion))
}
