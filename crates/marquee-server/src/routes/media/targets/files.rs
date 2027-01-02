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
    http::StatusCode,
};
use serde_json::json;

use marquee_core::{
    EnqueueJobRequest, JOB_LIBRARY_RESCAN, MediaFileListFilter, UpdateMediaFileInput,
    media_fs::hash_dedup_key,
};
use marquee_db::{PageRequest, Paginated};
use marquee_domain::{EpisodeId, LibraryId, MediaFileId, MediaItemId, QueueClass, VersionTargetId};

use super::dto::{
    ListFilesQuery, MediaFileResponse, RescanFilePathBody, RescanFilePathResponse,
    UpdateMediaFileBody,
};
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

#[utoipa::path(
    post,
    path = "/files/rescan",
    tag = "Files",
    request_body = RescanFilePathBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 202, description = "Path rescan job queued (reconciles in-place transcoder stem swaps)", body = RescanFilePathResponse),
        (status = 400, description = "Invalid path or request body", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden or path outside configured library root folders", body = ErrorEnvelope),
        (status = 404, description = "No tracked version target found for path", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn rescan_file_path(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    JsonObject(body): JsonObject<RescanFilePathBody>,
) -> Result<(StatusCode, Json<RescanFilePathResponse>), ApiError> {
    state
        .check_interactive_rate_limit("files.rescan", principal.user_id)
        .await?;
    let resolved = state
        .runtime
        .scanner
        .resolve_path_for_rescan(&body.path)
        .await?;
    let all_ids = resolved.all_target_ids();
    let (dedup_key, payload) = if all_ids.len() == 1 {
        let tid = resolved.primary_target_id;
        (
            format!("rescan:target:{}", tid.as_i64()),
            json!({
                "version_target_id": tid,
                "force_reprobe": body.force_reprobe,
                "prune_missing": body.prune_missing,
                "refresh_media_servers": body.refresh_media_servers,
            }),
        )
    } else {
        let mut sorted: Vec<i64> = all_ids.iter().map(|id| id.as_i64()).collect();
        sorted.sort_unstable();
        sorted.dedup();
        let csv = sorted
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(",");
        (
            hash_dedup_key("rescan:targets", &csv),
            json!({
                "version_target_ids": sorted,
                "force_reprobe": body.force_reprobe,
                "prune_missing": body.prune_missing,
                "refresh_media_servers": body.refresh_media_servers,
            }),
        )
    };
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_LIBRARY_RESCAN.to_string(),
            queue_class: QueueClass::DiskIo,
            dedup_key: Some(dedup_key),
            priority: 5,
            payload,
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "media.file_rescan_queued",
            None,
            &ctx,
            json!({
                "version_target_id": resolved.primary_target_id.as_i64(),
                "additional_target_ids": resolved.additional_target_ids.iter().map(|id| id.as_i64()).collect::<Vec<_>>(),
                "media_item_id": resolved.media_item_id.as_i64(),
                "library_id": resolved.library_id.as_i64(),
                "job_id": enqueued.job_id.as_i64(),
                "deduplicated": enqueued.deduplicated,
            }),
        )
        .await;
    Ok((
        StatusCode::ACCEPTED,
        Json(RescanFilePathResponse {
            job_id: enqueued.job_id,
            deduplicated: enqueued.deduplicated,
            version_target_id: resolved.primary_target_id,
            media_item_id: resolved.media_item_id,
            library_id: resolved.library_id,
            root_folder_id: resolved.root_folder_id,
            additional_target_ids: resolved.additional_target_ids,
        }),
    ))
}
