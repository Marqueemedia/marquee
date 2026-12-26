//! Media management config, hygiene policy, naming presets/preview, and router composition.
//!
//! Submodules own bulk/single organize endpoints (`organize`) and manual/automated import,
//! recycle-bin cleanup, import exclusions, and release parsing (`import_exclusions`).

mod import_exclusions;
mod organize;

pub use import_exclusions::{
    AddImportExclusionBody, ImportExclusionResponse, ImportFileBody, ImportFileResultResponse,
    ImportModeDto, ManualImportCandidateResponse, ManualImportScanBody, ParseReleaseBody,
    ParseReleaseResponse,
};
pub use organize::{
    BulkOrganizeApplyBody, BulkOrganizePreviewBody, BulkOrganizePreviewPageResponse,
    BulkOrganizeTargetPreviewResponse, OrganizePreviewItemResponse,
};

pub(super) use std::path::PathBuf;
pub(super) use std::sync::Arc;

pub(super) use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
pub(super) use chrono::{DateTime, Utc};
pub(super) use serde::{Deserialize, Serialize};
pub(super) use serde_json::json;
pub(super) use utoipa::ToSchema;
pub(super) use utoipa_axum::{router::OpenApiRouter, routes};

pub(super) use marquee_core::jobs::{DEDUP_RECYCLE_BIN_CLEANUP, organize_apply_dedup_key};
pub(super) use marquee_core::{
    AddImportExclusionInput, BulkOrganizeApplyRequest, BulkOrganizePreviewQuery,
    BulkOrganizePreviewResponse, BulkOrganizeTargetPreview, EnqueueJobRequest,
    ImportExclusionView, ImportFileRequest, ImportFileResult, ImportMode, JOB_ORGANIZE_APPLY,
    JOB_ORGANIZE_APPLY_BULK, JOB_RECYCLE_BIN_CLEANUP, OrganizePreviewItem, TransferOutcome,
};
pub(super) use marquee_db::{PageRequest, Paginated};
pub(super) use marquee_domain::hygiene::HygienePolicy;
pub(super) use marquee_domain::naming::{
    MediaManagementConfig, NamingPreviewSet, TokenDoc, generate_previews, token_reference,
};
pub(super) use marquee_domain::{
    ActivityHistoryId, DownloadProtocol, EpisodeId, ImportExclusionId, LibraryId, MediaFileId,
    MediaItemId, MediaType, QueueClass, TrackedDownloadId, VersionTargetId,
};

pub(super) use crate::error::ApiError;
use crate::extractors::JsonObject;
pub(super) use crate::middleware::{AuthUser, ServerState};
use crate::middleware::{RequireSystemSettings};
pub(super) use crate::proxy::RequestContext;
pub(super) use crate::routes::jobs::AsyncJobAcceptedResponse;
pub(super) use crate::routes::media::MediaFileResponse;

const MAX_EXTENSIONS: usize = 100;
const MAX_EXTENSION_LEN: usize = 32;
const MAX_TEMPLATE_LEN: usize = 512;
const MAX_RECYCLE_BIN_CLEANUP_DAYS: u32 = 3650;

pub(super) fn default_true() -> bool {
    true
}

pub(super) async fn ensure_path_within_configured_roots(
    state: &ServerState,
    principal: &marquee_core::AuthPrincipal,
    target_path: &std::path::Path,
    forbidden_message: &str,
) -> Result<(), ApiError> {
    state
        .runtime
        .ensure_path_within_configured_roots(principal, target_path, forbidden_message)
        .await?;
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
    RequireSystemSettings(principal): RequireSystemSettings,
    Json(cfg): Json<MediaManagementConfig>,
) -> Result<Json<MediaManagementConfig>, ApiError> {
    principal.require_permission("system.settings")?;
    if cfg.minimum_free_space_mb > i64::MAX as u64 {
        return Err(ApiError::validation(
            "minimum_free_space_mb",
            "minimum_free_space_mb exceeds maximum allowed int64 value",
        ));
    }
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
                "metadata_artwork_enabled": saved.metadata_artwork_enabled,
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
    responses(
        (status = 200, description = "Download hygiene policy updated", body = HygienePolicy),
        (status = 400, description = "Invalid hygiene policy payload", body = crate::error::ErrorEnvelope)
    )
)]
async fn update_hygiene(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    JsonObject(pol): JsonObject<HygienePolicy>,
) -> Result<Json<HygienePolicy>, ApiError> {
    principal.require_permission("system.settings")?;
    validate_extension_list("blocked_extensions", &pol.blocked_extensions)?;
    let saved = state
        .runtime
        .importer
        .update_hygiene_policy(pol)
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "media_management.hygiene_updated",
            None,
            &ctx,
            json!({
                "blocked_extensions_count": saved.blocked_extensions.len(),
                "block_no_video_torrents": saved.block_no_video_torrents,
            }),
        )
        .await;
    Ok(Json(saved))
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
    responses(
        (status = 200, description = "Sample rendered movie, series, and anime file paths", body = NamingPreviewSet),
        (status = 400, description = "Invalid media management config", body = crate::error::ErrorEnvelope)
    )
)]
async fn naming_preview(
    RequireSystemSettings(principal): RequireSystemSettings,
    Json(cfg): Json<MediaManagementConfig>,
) -> Result<Json<NamingPreviewSet>, ApiError> {
    principal.require_permission("system.settings")?;
    if cfg.minimum_free_space_mb > i64::MAX as u64 {
        return Err(ApiError::validation(
            "minimum_free_space_mb",
            "minimum_free_space_mb exceeds maximum allowed int64 value",
        ));
    }
    Ok(Json(generate_previews(&cfg)))
}


pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(get_runtime_flags))
        .routes(routes!(get_config, update_config))
        .routes(routes!(get_hygiene, update_hygiene))
        .routes(routes!(naming_reference))
        .routes(routes!(naming_preview))
        .routes(routes!(organize::organize_preview))
        .routes(routes!(organize::organize_apply))
        .routes(routes!(organize::organize_preview_bulk))
        .routes(routes!(organize::organize_apply_bulk))
        .routes(routes!(import_exclusions::import_file))
        .routes(routes!(import_exclusions::scan_manual_import))
        .routes(routes!(import_exclusions::parse_release_title))
        .routes(routes!(import_exclusions::trigger_recycle_bin_cleanup))
        .routes(routes!(
            import_exclusions::list_exclusions,
            import_exclusions::add_exclusion
        ))
        .routes(routes!(import_exclusions::delete_exclusion))
}
