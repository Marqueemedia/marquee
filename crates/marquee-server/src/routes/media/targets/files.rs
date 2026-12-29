//! Tracked media file list, detail, metadata patch, and delete HTTP handlers (`/files/*`).
//!
//! Delegates persistence, file removal/recycling, and rollup updates to `marquee-core::targets`.
//! Does *not* own manual episode assignment (`routes::media::unmatched`) or target CRUD.
//! Invariants: reads require `library.view`; patches require `library.manage`; deletes require
//! `library.delete` before `Path`/`JsonObject` extraction and record audit logs.

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, Query, State},
};
use serde_json::json;

use marquee_core::{MediaFileListFilter, UpdateMediaFileInput};
use marquee_db::{PageRequest, Paginated};
use marquee_domain::{EpisodeId, LibraryId, MediaFileId, MediaItemId, VersionTargetId};

use super::dto::{ListFilesQuery, MediaFileResponse, UpdateMediaFileBody};
use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{
    RequireLibraryDelete, RequireLibraryManage, RequireLibraryView, ServerState,
};
use crate::proxy::RequestContext;

#[utoipa::path(
    get,
    path = "/files",
    tag = "Files",
    params(ListFilesQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Paginated tracked media files", body = Paginated<MediaFileResponse>),
        (status = 400, description = "Invalid query", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
pub(super) async fn list_media_files(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(_principal): RequireLibraryView,
    Query(q): Query<ListFilesQuery>,
) -> Result<Json<Paginated<MediaFileResponse>>, ApiError> {
    let page = PageRequest {
        page: q.page,
        page_size: q.page_size,
    };
    let res = state
        .runtime
        .targets
        .list_files(
            MediaFileListFilter {
                media_item_id: q.media_item_id.map(MediaItemId::new),
                version_target_id: q.version_target_id.map(VersionTargetId::new),
                episode_id: q.episode_id.map(EpisodeId::new),
                library_id: q.library_id.map(LibraryId::new),
            },
            page,
        )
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
    get,
    path = "/files/{id}",
    tag = "Files",
    params(("id" = MediaFileId, Path, description = "Media file ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Tracked media file detail", body = MediaFileResponse),
        (status = 400, description = "Invalid ID", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
pub(super) async fn get_media_file(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(_principal): RequireLibraryView,
    Path(id): Path<i64>,
) -> Result<Json<MediaFileResponse>, ApiError> {
    let file = state
        .runtime
        .targets
        .get_file(MediaFileId::new(id))
        .await?;
    Ok(Json(file.into()))
}

#[utoipa::path(
    patch,
    path = "/files/{id}",
    tag = "Files",
    params(("id" = MediaFileId, Path, description = "Media file ID")),
    request_body = UpdateMediaFileBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Tracked media file metadata updated and rollups recomputed", body = MediaFileResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn update_media_file(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<UpdateMediaFileBody>,
) -> Result<Json<MediaFileResponse>, ApiError> {
    state
        .check_interactive_rate_limit("media.file_update", principal.user_id)
        .await?;
    let updated = state
        .runtime
        .targets
        .update_file(
            MediaFileId::new(id),
            UpdateMediaFileInput {
                quality_tier: body.quality_tier,
                quality_source: body.quality_source,
                resolution: body.resolution,
                edition: body.edition,
                release_group: body.release_group,
                audio_languages: body.audio_languages,
                subtitle_languages: body.subtitle_languages,
            },
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "media.file_updated",
            None,
            &ctx,
            json!({ "media_file_id": id }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    delete,
    path = "/files/{id}",
    tag = "Files",
    params(("id" = MediaFileId, Path, description = "Media file ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Media file deleted from disk or moved to recycle bin and rollups updated", body = MediaFileResponse),
        (status = 400, description = "Invalid ID", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn delete_media_file(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryDelete(principal): RequireLibraryDelete,
    Path(id): Path<i64>,
) -> Result<Json<MediaFileResponse>, ApiError> {
    state
        .check_interactive_rate_limit("media.file_delete", principal.user_id)
        .await?;
    let removed = state
        .runtime
        .targets
        .remove_media_file(MediaFileId::new(id))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "media.file_deleted",
            None,
            &ctx,
            json!({
                "media_file_id": id,
                "relative_path": removed.relative_path,
            }),
        )
        .await;
    Ok(Json(removed.into()))
}
