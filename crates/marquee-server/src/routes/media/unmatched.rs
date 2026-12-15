use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::{
    EnqueueJobRequest, JOB_LIBRARY_RESCAN, UnmatchedCountView, UnmatchedFileView,
    UnmatchedItemView, UnmatchedSummaryView,
};
use marquee_domain::{
    EpisodeId, LibraryId, MediaFileId, MediaItemId, MediaType, QueueClass, VersionTargetId,
};

use super::catalog::MediaItemDetailResponse;
use super::{MAX_EPISODE_IDS, validate_vec_bound};
use crate::error::ApiError;
use crate::middleware::{AuthUser, ServerState};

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
    pub tmdb_id: i32,
    /// When true and another library item already owns this TMDB ID, move this item's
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
    responses((status = 200, description = "Unmatched titles and unlinked episode files", body = UnmatchedSummaryResponse))
)]
async fn list_unmatched(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(q): Query<UnmatchedQuery>,
) -> Result<Json<UnmatchedSummaryResponse>, ApiError> {
    principal.require_permission("library.view")?;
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
    responses((status = 200, description = "Lightweight count of unmatched titles and unlinked episode files", body = UnmatchedCountResponse))
)]
async fn count_unmatched(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(q): Query<UnmatchedQuery>,
) -> Result<Json<UnmatchedCountResponse>, ApiError> {
    principal.require_permission("library.view")?;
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
    responses((status = 200, description = "Metadata refreshed from TMDB", body = MediaItemDetailResponse))
)]
async fn refresh_media_metadata(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<MediaItemDetailResponse>, ApiError> {
    principal.require_permission("library.manage")?;
    let tmdb = state.runtime.settings.tmdb_client().await?;
    let updated = state
        .runtime
        .catalog
        .refresh_metadata_with_settings(
            MediaItemId::new(id),
            &tmdb,
            None,
            Some(&state.runtime.quality),
            Some(&state.runtime.settings),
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
    responses((status = 200, description = "Media item re-matched to TMDB ID and refreshed", body = MediaItemDetailResponse))
)]
async fn rematch_media_item(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
    Json(body): Json<RematchMediaBody>,
) -> Result<Json<MediaItemDetailResponse>, ApiError> {
    principal.require_permission("library.manage")?;
    if body.tmdb_id <= 0 {
        return Err(ApiError::validation(
            "tmdb_id",
            "tmdb_id must be a positive integer",
        ));
    }
    let tmdb = state.runtime.settings.tmdb_client().await?;
    let mid = MediaItemId::new(id);
    let updated = state
        .runtime
        .catalog
        .rematch_media_item_with_settings(
            mid,
            &tmdb,
            body.tmdb_id,
            body.merge_if_exists,
            Some(&state.runtime.quality),
            Some(&state.runtime.settings),
        )
        .await?;
    let surviving_id = updated.id;
    if updated.media_type != MediaType::Movie
        && let Err(err) = state
            .runtime
            .jobs
            .enqueue(EnqueueJobRequest {
                kind: JOB_LIBRARY_RESCAN.to_string(),
                queue_class: QueueClass::DiskIo,
                dedup_key: Some(format!("rescan:media:{surviving_id}")),
                priority: 5,
                payload: json!({ "media_item_id": surviving_id }),
                max_attempts: 1,
                created_by_user_id: Some(principal.user_id),
            })
            .await
    {
        tracing::warn!(
            media_item_id = %surviving_id,
            error = %err,
            "failed enqueuing post-rematch library rescan job"
        );
    }
    Ok(Json(updated.into()))
}

#[utoipa::path(
    post,
    path = "/files/{id}/assign-episodes",
    tag = "Media",
    params(("id" = MediaFileId, Path, description = "Media file ID")),
    request_body = AssignFileEpisodesBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 204, description = "Media file assigned to episodes"))
)]
async fn assign_file_episodes(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
    Json(body): Json<AssignFileEpisodesBody>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("library.manage")?;
    validate_vec_bound("episode_ids", body.episode_ids.len(), MAX_EPISODE_IDS)?;
    state
        .runtime
        .catalog
        .assign_file_episodes(MediaFileId::new(id), body.episode_ids)
        .await?;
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
