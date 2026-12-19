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
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::jobs::{DEDUP_RECYCLE_BIN_CLEANUP, organize_apply_dedup_key};
use marquee_core::{
    AddImportExclusionInput, BulkOrganizeApplyRequest, BulkOrganizePreviewQuery,
    BulkOrganizePreviewResponse, BulkOrganizeTargetPreview, EnqueueJobRequest,
    ImportExclusionView, ImportFileRequest, ImportFileResult, ImportMode, JOB_ORGANIZE_APPLY,
    JOB_ORGANIZE_APPLY_BULK, JOB_RECYCLE_BIN_CLEANUP, OrganizePreviewItem, TransferOutcome,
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
use crate::proxy::RequestContext;
use crate::routes::jobs::AsyncJobAcceptedResponse;
use crate::routes::media::MediaFileResponse;

const MAX_EXTENSIONS: usize = 100;
const MAX_EXTENSION_LEN: usize = 32;
const MAX_TEMPLATE_LEN: usize = 512;
const MAX_RECYCLE_BIN_CLEANUP_DAYS: u32 = 3650;

async fn ensure_path_within_configured_roots(
    state: &ServerState,
    principal: &marquee_core::AuthPrincipal,
    target_path: &std::path::Path,
    forbidden_message: &str,
) -> Result<(), ApiError> {
    if principal.has_permission("system.settings") {
        return Ok(());
    }
    let mut allowed_roots: Vec<PathBuf> = state
        .runtime
        .libraries
        .list()
        .await?
        .into_iter()
        .flat_map(|lib| lib.root_folders.into_iter().map(|rf| PathBuf::from(rf.path)))
        .collect();
    if let Ok(mappings) = state.runtime.acquisition.list_remote_path_mappings().await {
        allowed_roots.extend(mappings.into_iter().map(|m| PathBuf::from(m.local_path)));
    }
    let check_path = target_path.to_path_buf();
    let within_allowed = tokio::task::spawn_blocking(move || {
        if marquee_core::media_fs::reject_ancestor_symlinks(&check_path).is_err() {
            return false;
        }
        allowed_roots.iter().any(|root| {
            !root.as_os_str().is_empty()
                && marquee_core::media_fs::ensure_within_root(root, &check_path).is_ok()
        })
    })
    .await
    .map_err(|e| ApiError::Internal(anyhow::anyhow!("path confinement check failed: {e}")))?;
    if !within_allowed {
        return Err(ApiError::Forbidden(forbidden_message.to_string()));
    }
    Ok(())
}

fn validate_template(field: &str, value: &str) -> Result<(), ApiError> {
    if value.chars().any(char::is_control) || value.chars().count() > MAX_TEMPLATE_LEN {
        return Err(ApiError::validation(
            field,
            format!(
                "{field} must be at most {MAX_TEMPLATE_LEN} characters and contain no control characters"
            ),
        ));
    }
    Ok(())
}

fn validate_extension_list(field: &str, exts: &[String]) -> Result<(), ApiError> {
    if exts.len() > MAX_EXTENSIONS {
        return Err(ApiError::validation(
            field,
            format!("{field} must contain at most {MAX_EXTENSIONS} entries"),
        ));
    }
    for ext in exts {
        if ext.chars().any(char::is_control) || ext.chars().count() > MAX_EXTENSION_LEN {
            return Err(ApiError::validation(
                field,
                format!(
                    "each entry in {field} must be at most {MAX_EXTENSION_LEN} characters with no control characters"
                ),
            ));
        }
    }
    Ok(())
}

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
            TransferOutcome::Reflinked => "reflinked",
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
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Json(cfg): Json<MediaManagementConfig>,
) -> Result<Json<MediaManagementConfig>, ApiError> {
    principal.require_permission("system.settings")?;
    validate_extension_list("extra_file_extensions", &cfg.extra_file_extensions)?;
    if cfg.recycle_bin_cleanup_days > MAX_RECYCLE_BIN_CLEANUP_DAYS {
        return Err(ApiError::validation(
            "recycle_bin_cleanup_days",
            format!("recycle_bin_cleanup_days cannot exceed {MAX_RECYCLE_BIN_CLEANUP_DAYS}"),
        ));
    }
    validate_template("movie_folder_format", &cfg.movie_folder_format)?;
    validate_template("movie_file_format", &cfg.movie_file_format)?;
    validate_template("series_folder_format", &cfg.series_folder_format)?;
    validate_template("season_folder_format", &cfg.season_folder_format)?;
    validate_template("specials_folder_format", &cfg.specials_folder_format)?;
    validate_template("standard_episode_format", &cfg.standard_episode_format)?;
    validate_template("daily_episode_format", &cfg.daily_episode_format)?;
    validate_template("anime_episode_format", &cfg.anime_episode_format)?;
    let saved = state
        .runtime
        .importer
        .update_media_management_config(cfg)
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "media_management.config_updated",
            None,
            &ctx,
            json!({
                "read_only_mode": saved.read_only_mode,
                "rename_movies": saved.rename_movies,
                "rename_episodes": saved.rename_episodes,
                "recycle_bin_path": saved.recycle_bin_path,
            }),
        )
        .await;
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
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Json(pol): Json<HygienePolicy>,
) -> Result<Json<HygienePolicy>, ApiError> {
    principal.require_permission("system.settings")?;
    validate_extension_list("blocked_extensions", &pol.blocked_extensions)?;
    state
        .runtime
        .importer
        .update_hygiene_policy(pol.clone())
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "media_management.hygiene_updated",
            None,
            &ctx,
            json!({
                "blocked_extensions_count": pol.blocked_extensions.len(),
                "block_no_video_torrents": pol.block_no_video_torrents,
            }),
        )
        .await;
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
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<NamingReferenceResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let ffprobe_available = state.runtime.system.is_ffprobe_available().await;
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
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Path(target_id): Path<i64>,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    principal.require_permission("library.manage")?;
    if target_id <= 0 {
        return Err(ApiError::validation(
            "target_id",
            "target_id must be a positive integer",
        ));
    }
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
    Extension(ctx): Extension<RequestContext>,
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

    let target_count = body.target_ids.as_ref().map(Vec::len);
    let library_id_for_audit = body.library_id.map(|l| l.as_i64());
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
    state
        .record_audit(
            Some(principal.user_id),
            "media_management.organize_bulk_queued",
            None,
            &ctx,
            json!({
                "library_id": library_id_for_audit,
                "target_count": target_count,
                "job_id": enqueued.job_id.as_i64(),
            }),
        )
        .await;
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
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Json(body): Json<ImportFileBody>,
) -> Result<Json<ImportFileResultResponse>, ApiError> {
    principal.require_permission("library.manage")?;
    if body.replace_existing
        || matches!(body.mode, ImportModeDto::Move | ImportModeDto::Auto)
    {
        principal.require_permission("library.delete")?;
    }
    if body.episode_ids.len() > 500 {
        return Err(ApiError::BadRequest(
            "episode_ids cannot exceed 500 entries".to_string(),
        ));
    }
    if body.source_path.trim().is_empty()
        || body.source_path.len() > 4096
        || body.source_path.chars().any(char::is_control)
    {
        return Err(ApiError::BadRequest("Invalid source_path".to_string()));
    }
    let source_path = PathBuf::from(body.source_path.trim());
    if !source_path.is_absolute() {
        return Err(ApiError::BadRequest(
            "source_path must be an absolute path".to_string(),
        ));
    }
    if body.source_path.split(['/', '\\']).any(|seg| seg == "..")
        || source_path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(ApiError::BadRequest(
            "source_path must not contain '..' segments".to_string(),
        ));
    }
    ensure_path_within_configured_roots(
        &state,
        &principal,
        &source_path,
        "Importing files outside configured library root folders or download path mappings requires system.settings permission",
    )
    .await?;
    let target_id = body.version_target_id;
    let res = state
        .runtime
        .importer
        .import_file(ImportFileRequest {
            source_path,
            version_target_id: target_id,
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
    state
        .record_audit(
            Some(principal.user_id),
            "media_management.file_imported",
            None,
            &ctx,
            json!({
                "version_target_id": target_id.as_i64(),
                "relative_path": res.relative_path,
                "replace_existing": body.replace_existing,
            }),
        )
        .await;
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
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    principal.require_permission("system.settings")?;
    let mm_cfg = state
        .runtime
        .importer
        .get_media_management_config()
        .await?;
    if mm_cfg.read_only_mode {
        return Err(ApiError::Forbidden(
            "Read-Only Safe Mode is enabled; recycle bin cleanup is blocked".to_string(),
        ));
    }
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_RECYCLE_BIN_CLEANUP.to_string(),
            queue_class: QueueClass::DiskIo,
            dedup_key: Some(DEDUP_RECYCLE_BIN_CLEANUP.to_string()),
            priority: 5,
            payload: json!({}),
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "media_management.recycle_bin_cleanup_queued",
            None,
            &ctx,
            json!({ "job_id": enqueued.job_id.as_i64() }),
        )
        .await;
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

#[derive(Debug, Deserialize, ToSchema)]
pub struct ManualImportScanBody {
    pub folder: String,
    pub version_target_id: Option<VersionTargetId>,
    #[serde(default = "default_true_scan")]
    pub filter_existing_files: bool,
}

fn default_true_scan() -> bool {
    true
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ManualImportCandidateResponse {
    pub path: String,
    pub relative_path: String,
    pub name: String,
    pub size_bytes: u64,
    pub quality: String,
    pub parsed_title: String,
    pub parsed_year: Option<i32>,
    pub parsed_season: Option<i32>,
    pub parsed_episodes: Vec<i32>,
    pub parsed_absolute_episode: Option<i32>,
    pub resolution: Option<String>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub release_group: Option<String>,
    pub media_item_id: Option<marquee_domain::MediaItemId>,
    pub media_title: Option<String>,
    pub version_target_id: Option<VersionTargetId>,
    pub episode_ids: Vec<EpisodeId>,
    pub rejections: Vec<String>,
}

impl From<marquee_core::ManualImportCandidateView> for ManualImportCandidateResponse {
    fn from(v: marquee_core::ManualImportCandidateView) -> Self {
        let parsed_episodes = if !v.parsed.episodes.is_empty() {
            v.parsed.episodes
        } else {
            v.parsed.episode.into_iter().collect()
        };
        Self {
            path: v.path,
            relative_path: v.relative_path,
            name: v.name,
            size_bytes: v.size_bytes,
            quality: v.quality,
            parsed_title: v.parsed.title,
            parsed_year: v.parsed.year,
            parsed_season: v.parsed.season,
            parsed_episodes,
            parsed_absolute_episode: v.parsed.absolute_episode,
            resolution: v.parsed.resolution,
            video_codec: v.parsed.video_codec,
            audio_codec: v.parsed.audio_codec,
            release_group: v.parsed.release_group,
            media_item_id: v.media_item_id,
            media_title: v.media_title,
            version_target_id: v.version_target_id,
            episode_ids: v.episode_ids,
            rejections: v.rejections,
        }
    }
}

#[utoipa::path(
    post,
    path = "/media-management/import/scan",
    tag = "MediaManagement",
    request_body = ManualImportScanBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Read-only scan of folder for manual import candidates", body = [ManualImportCandidateResponse]))
)]
async fn scan_manual_import(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Json(body): Json<ManualImportScanBody>,
) -> Result<Json<Vec<ManualImportCandidateResponse>>, ApiError> {
    principal.require_permission("library.manage")?;
    let trimmed = body.folder.trim();
    if trimmed.is_empty() || trimmed.len() > 4096 || trimmed.chars().any(char::is_control) {
        return Err(ApiError::validation("folder", "Invalid folder path"));
    }
    let folder_path = PathBuf::from(trimmed);
    if !folder_path.is_absolute() {
        return Err(ApiError::validation(
            "folder",
            "folder must be an absolute path",
        ));
    }
    if trimmed.split(['/', '\\']).any(|seg| seg == "..")
        || folder_path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(ApiError::validation(
            "folder",
            "folder must not contain '..' segments",
        ));
    }
    ensure_path_within_configured_roots(
        &state,
        &principal,
        &folder_path,
        "Scanning folders outside configured library root folders or download path mappings requires system.settings permission",
    )
    .await?;
    let items = state
        .runtime
        .importer
        .scan_manual_import(
            &folder_path,
            body.version_target_id,
            body.filter_existing_files,
        )
        .await?;
    Ok(Json(items.into_iter().map(Into::into).collect()))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ParseReleaseBody {
    pub title: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ParseReleaseResponse {
    pub raw_title: String,
    pub title: String,
    pub year: Option<i32>,
    pub season: Option<i32>,
    pub episode: Option<i32>,
    pub episodes: Vec<i32>,
    pub absolute_episode: Option<i32>,
    pub air_date: Option<String>,
    pub quality: String,
    pub resolution: Option<String>,
    pub quality_source: Option<String>,
    pub video_codec: Option<String>,
    pub hdr_format: Option<String>,
    pub audio_codec: Option<String>,
    pub audio_channels: Option<String>,
    pub edition: Option<String>,
    pub release_group: Option<String>,
    pub languages: Vec<String>,
    pub is_batch: bool,
    pub dual_audio: bool,
    pub bit_depth: Option<u8>,
}

#[utoipa::path(
    post,
    path = "/releases/parse",
    tag = "MediaManagement",
    request_body = ParseReleaseBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Parsed release metadata and resolved quality tier", body = ParseReleaseResponse))
)]
async fn parse_release_title(
    AuthUser(principal): AuthUser,
    Json(body): Json<ParseReleaseBody>,
) -> Result<Json<ParseReleaseResponse>, ApiError> {
    principal.require_permission("library.view")?;
    let raw = body.title.trim();
    if raw.is_empty() || raw.chars().count() > 1024 {
        return Err(ApiError::validation(
            "title",
            "title must be between 1 and 1024 characters",
        ));
    }
    let parsed = marquee_domain::parser::parse_release_name(raw);
    let quality = marquee_domain::quality::resolve_quality_name(&parsed);
    Ok(Json(ParseReleaseResponse {
        raw_title: raw.to_string(),
        title: parsed.title,
        year: parsed.year,
        season: parsed.season,
        episode: parsed.episode,
        episodes: parsed.episodes,
        absolute_episode: parsed.absolute_episode,
        air_date: parsed.air_date,
        quality,
        resolution: parsed.resolution,
        quality_source: parsed.quality_source,
        video_codec: parsed.video_codec,
        hdr_format: parsed.hdr_format,
        audio_codec: parsed.audio_codec,
        audio_channels: parsed.audio_channels,
        edition: parsed.edition,
        release_group: parsed.release_group,
        languages: parsed.languages,
        is_batch: parsed.is_batch,
        dual_audio: parsed.dual_audio,
        bit_depth: parsed.bit_depth,
    }))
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
        .routes(routes!(scan_manual_import))
        .routes(routes!(parse_release_title))
        .routes(routes!(trigger_recycle_bin_cleanup))
        .routes(routes!(list_exclusions, add_exclusion))
        .routes(routes!(delete_exclusion))
}
