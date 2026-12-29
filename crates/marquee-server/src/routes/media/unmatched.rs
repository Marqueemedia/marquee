//! Unmatched media resolution, metadata refresh, and file-episode assignment HTTP routes (`/library/unmatched*`, `/media/{id}/rematch`, `/files/{id}/assign-episodes`).
//!
//! Delegates unmatched item/file queries, TMDB metadata refreshes, rematch/merge flows, and manual
//! episode assignments to `marquee-core::catalog`.
//! Invariants: read endpoints require `library.view`; refresh, rematch, and assign endpoints require
//! `library.manage`; `rematch` with `merge_if_exists: true` additionally requires `library.delete`.

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::{
    UnmatchedCountView, UnmatchedFileView, UnmatchedItemView, UnmatchedSummaryView,
};
use marquee_domain::{EpisodeId, LibraryId, MediaFileId, MediaItemId, MediaType, VersionTargetId};

use super::catalog::MediaItemDetailResponse;
use super::{MAX_EPISODE_IDS, validate_vec_bound};
use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{RequireLibraryManage, RequireLibraryView, ServerState};
use crate::proxy::RequestContext;

#[derive(Debug, Deserialize, IntoParams)]
pub struct UnmatchedQuery {
    pub library_id: Option<i64>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct UnmatchedItemResponse {
    pub id: MediaItemId,
    pub title: String,
    pub year: Option<i32>,
    pub media_type: MediaType,
    pub library_id: Option<LibraryId>,
    pub library_name: Option<String>,
    pub folder_path: Option<String>,
    pub sample_file: Option<String>,
    pub file_count: i64,
    pub total_size_bytes: i64,
}

impl From<UnmatchedItemView> for UnmatchedItemResponse {
    fn from(v: UnmatchedItemView) -> Self {
        Self {
            id: v.id,
            title: v.title,
            year: v.year,
            media_type: v.media_type,
            library_id: v.library_id,
            library_name: v.library_name,
            folder_path: v.folder_path,
            sample_file: v.sample_file,
            file_count: v.file_count,
            total_size_bytes: v.total_size_bytes,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct UnmatchedFileResponse {
    pub file_id: MediaFileId,
    pub media_item_id: MediaItemId,
    pub media_title: String,
    pub media_year: Option<i32>,
    pub media_type: MediaType,
    pub tmdb_id: Option<i32>,
    pub library_id: LibraryId,
    pub library_name: String,
    pub version_target_id: VersionTargetId,
    pub version_label: String,
    pub relative_path: String,
    pub size_bytes: i64,
    pub resolution: Option<String>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
}

impl From<UnmatchedFileView> for UnmatchedFileResponse {
    fn from(v: UnmatchedFileView) -> Self {
        Self {
            file_id: v.file_id,
            media_item_id: v.media_item_id,
            media_title: v.media_title,
            media_year: v.media_year,
            media_type: v.media_type,
            tmdb_id: v.tmdb_id,
            library_id: v.library_id,
            library_name: v.library_name,
            version_target_id: v.version_target_id,
            version_label: v.version_label,
            relative_path: v.relative_path,
            size_bytes: v.size_bytes,
            resolution: v.resolution,
            video_codec: v.video_codec,
            audio_codec: v.audio_codec,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct UnmatchedSummaryResponse {
    pub unmatched_items: Vec<UnmatchedItemResponse>,
    pub unmatched_files: Vec<UnmatchedFileResponse>,
    pub total_count: usize,
}

impl From<UnmatchedSummaryView> for UnmatchedSummaryResponse {
    fn from(v: UnmatchedSummaryView) -> Self {
        Self {
            unmatched_items: v.unmatched_items.into_iter().map(Into::into).collect(),
            unmatched_files: v.unmatched_files.into_iter().map(Into::into).collect(),
            total_count: v.total_count,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct RematchMediaBody {
    pub tmdb_id: Option<i32>,
    pub tvdb_id: Option<i32>,
    /// When true and another library item already owns this external ID, move this item's
    /// version targets and files onto that existing item and remove the duplicate entry.
    #[serde(default)]
    pub merge_if_exists: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct AssignFileEpisodesBody {
    pub episode_ids: Vec<EpisodeId>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct UnmatchedCountResponse {
    pub unmatched_items_count: usize,
    pub unmatched_files_count: usize,
    pub total_count: usize,
}

impl From<UnmatchedCountView> for UnmatchedCountResponse {
    fn from(v: UnmatchedCountView) -> Self {
        Self {
            unmatched_items_count: v.unmatched_items_count,
            unmatched_files_count: v.unmatched_files_count,
            total_count: v.total_count,
        }
    }
}

#[utoipa::path(
    get,
    path = "/library/unmatched",
    tag = "Media",
    params(UnmatchedQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Unmatched titles and unlinked episode files", body = UnmatchedSummaryResponse),
        (status = 400, description = "Invalid query", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn list_unmatched(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(_principal): RequireLibraryView,
    Query(q): Query<UnmatchedQuery>,
) -> Result<Json<UnmatchedSummaryResponse>, ApiError> {
    if let Some(lid) = q.library_id
        && lid <= 0
    {
        return Err(ApiError::validation(
            "library_id",
            "library_id must be a positive integer",
        ));
    }
    let res = state
        .runtime
        .catalog
        .list_unmatched(q.library_id.map(LibraryId::new))
        .await?;
    Ok(Json(res.into()))
}

#[utoipa::path(
    get,
    path = "/library/unmatched/count",
    tag = "Media",
    params(UnmatchedQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Lightweight count of unmatched titles and unlinked episode files", body = UnmatchedCountResponse),
        (status = 400, description = "Invalid query", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn count_unmatched(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(_principal): RequireLibraryView,
    Query(q): Query<UnmatchedQuery>,
) -> Result<Json<UnmatchedCountResponse>, ApiError> {
    if let Some(lid) = q.library_id
        && lid <= 0
    {
        return Err(ApiError::validation(
            "library_id",
            "library_id must be a positive integer",
        ));
    }
    let res = state
        .runtime
        .catalog
        .count_unmatched(q.library_id.map(LibraryId::new))
        .await?;
    Ok(Json(res.into()))
}

#[utoipa::path(
    post,
    path = "/media/{id}/refresh-metadata",
    tag = "Media",
    params(("id" = MediaItemId, Path, description = "Media item ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Metadata refreshed from upstream provider (TMDB for movies, TheTVDB/TMDB for series)", body = MediaItemDetailResponse),
        (status = 400, description = "Invalid ID", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Media item not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope),
        (status = 503, description = "Upstream metadata provider unavailable", body = ErrorEnvelope)
    )
)]
async fn refresh_media_metadata(
    State(state): State<Arc<ServerState>>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Path(id): Path<i64>,
) -> Result<Json<MediaItemDetailResponse>, ApiError> {
    if id <= 0 {
        return Err(ApiError::validation(
            "id",
            "Media item ID must be a positive integer",
        ));
    }
    state
        .check_ops_rate_limit("media.refresh_metadata", principal.user_id)
        .await?;
    let updated = state
        .runtime
        .catalog
        .refresh_media_metadata(
            MediaItemId::new(id),
            Some(&state.runtime.quality),
            &state.runtime.settings,
        )
        .await?;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    post,
    path = "/media/{id}/rematch",
    tag = "Media",
    params(("id" = MediaItemId, Path, description = "Media item ID")),
    request_body = RematchMediaBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Media item re-matched to TMDB ID and refreshed", body = MediaItemDetailResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Media item not found", body = ErrorEnvelope),
        (status = 409, description = "Conflict", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope),
        (status = 503, description = "Upstream metadata provider unavailable", body = ErrorEnvelope)
    )
)]
async fn rematch_media_item(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<RematchMediaBody>,
) -> Result<Json<MediaItemDetailResponse>, ApiError> {
    if body.merge_if_exists {
        principal.require_permission("library.delete")?;
    }
    if id <= 0 {
        return Err(ApiError::validation(
            "id",
            "Media item ID must be a positive integer",
        ));
    }
    state
        .check_ops_rate_limit("media.rematch", principal.user_id)
        .await?;
    if let Some(tid) = body.tmdb_id
        && tid <= 0
    {
        return Err(ApiError::validation(
            "tmdb_id",
            "tmdb_id must be a positive integer",
        ));
    }
    if let Some(tvdb) = body.tvdb_id
        && tvdb <= 0
    {
        return Err(ApiError::validation(
            "tvdb_id",
            "tvdb_id must be a positive integer",
        ));
    }
    if body.tmdb_id.is_none() && body.tvdb_id.is_none() {
        return Err(ApiError::validation(
            "tmdb_id",
            "Either tmdb_id or tvdb_id must be provided",
        ));
    }
    let mid = MediaItemId::new(id);
    let updated = state
        .runtime
        .catalog
        .rematch_media_item_by_external_id(
            mid,
            body.tmdb_id,
            body.tvdb_id,
            body.merge_if_exists,
            Some(&state.runtime.quality),
            &state.runtime.settings,
            Some(principal.user_id),
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "media.item_rematched",
            None,
            &ctx,
            json!({
                "source_media_item_id": id,
                "result_media_item_id": updated.id.as_i64(),
                "tmdb_id": body.tmdb_id,
                "tvdb_id": body.tvdb_id,
                "merge_if_exists": body.merge_if_exists,
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    post,
    path = "/files/{id}/assign-episodes",
    tag = "Media",
    params(("id" = MediaFileId, Path, description = "Media file ID")),
    request_body = AssignFileEpisodesBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Media file assigned to episodes"),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Media file not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
async fn assign_file_episodes(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<AssignFileEpisodesBody>,
) -> Result<StatusCode, ApiError> {
    if id <= 0 {
        return Err(ApiError::validation(
            "id",
            "Media file ID must be a positive integer",
        ));
    }
    state
        .check_interactive_rate_limit("media.assign_episodes", principal.user_id)
        .await?;
    validate_vec_bound("episode_ids", body.episode_ids.len(), MAX_EPISODE_IDS)?;
    let episode_count = body.episode_ids.len();
    state
        .runtime
        .catalog
        .assign_file_episodes(MediaFileId::new(id), body.episode_ids)
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "media.file_episodes_assigned",
            None,
            &ctx,
            json!({
                "media_file_id": id,
                "episode_count": episode_count,
            }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(list_unmatched))
        .routes(routes!(count_unmatched))
        .routes(routes!(refresh_media_metadata))
        .routes(routes!(rematch_media_item))
        .routes(routes!(assign_file_episodes))
}
