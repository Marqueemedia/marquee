//! Native Subtitles HTTP routes (`/api/v1/subtitles/*`).
//!
//! Owns thin Axum + `utoipa` handlers delegating exclusively to `marquee-core::subtitles`.
//! Does *not* own DB queries, provider HTTP adapters, or timing alignment logic.
//! Invariants: provider mutations/tests require an interactive `SessionSystemSettings` session;
//! read-only `GET` handlers strictly use `ReadDb`; manual uploads cap decoded payloads at 2 MiB;
//! batch target/file arrays enforce 4-case validation (empty, duplicate, missing, valid).

mod dto;

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::StatusCode,
};
use base64::Engine as _;
use serde_json::json;
use tokio_util::sync::CancellationToken;
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::{
    DEDUP_SUBTITLE_INVENTORY_BACKFILL, EnqueueJobRequest, JOB_SUBTITLE_BACKLOG_SWEEP,
    JOB_SUBTITLE_INVENTORY_BACKFILL, JOB_SUBTITLE_POST_IMPORT, JOB_SUBTITLE_SYNC_TIMING,
    MAX_MANUAL_SUBTITLE_UPLOAD_BYTES, ManualUploadSubtitleInput, SubtitleWantedQuery,
};
use marquee_domain::{LibraryId, MediaFileId, MediaItemId, QueueClass, VersionTargetId};

use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{
    RequireLibraryManage, RequireLibraryManageOrRequestsManage, RequireLibraryView,
    RequireSystemSettings, ServerState, SessionSystemSettings,
};
use crate::proxy::RequestContext;

use self::dto::{
    BlocklistReplaceSubtitleBody, BulkSetSubtitleAssignmentBody,
    BulkSetSubtitleAssignmentResponse, DownloadSubtitleBody, FixSubtitleIssueBody,
    FixSubtitleIssueResponse, MediaFileSubtitlesResponse, MediaSubtitleResponse,
    SaveSubtitleProfileBody, SaveSubtitleProviderBody, SearchWantedSubtitlesBody,
    SetSubtitleAssignmentBody, SubtitleAssignmentResponse, SubtitleBackfillBody,
    SubtitleAssignmentsQuery, SubtitleBlocklistParams, SubtitleBlocklistResponse,
    SubtitleHistoryParams, SubtitleHistoryResponse, SubtitleJobQueuedResponse,
    SubtitleJobsBatchQueuedResponse, SubtitleProfileResponse, SubtitleProviderResponse,
    SubtitleProviderTestResponse, SubtitleSearchBody, SubtitleSearchCandidateResponse,
    SubtitleWantedPageResponse, SubtitleWantedParams, TestSubtitleProviderBody,
    UploadSubtitleBody,
};

const MAX_UPLOAD_BODY_BYTES: usize = 3 * 1024 * 1024;
const MAX_SEARCH_WANTED_FILES: usize = 100;

#[utoipa::path(get, path = "/subtitles/providers", tag = "Subtitles",
    responses((status = 200, body = [SubtitleProviderResponse]), (status = 401, body = ErrorEnvelope), (status = 403, body = ErrorEnvelope)))]
async fn list_subtitle_providers(
    RequireSystemSettings(_principal): RequireSystemSettings,
    State(state): State<Arc<ServerState>>,
) -> Result<Json<Vec<SubtitleProviderResponse>>, ApiError> {
    let items = state.runtime.subtitles.list_providers().await?;
    Ok(Json(items.into_iter().map(Into::into).collect()))
}

#[utoipa::path(post, path = "/subtitles/providers", tag = "Subtitles",
    request_body = SaveSubtitleProviderBody,
    responses((status = 201, body = SubtitleProviderResponse), (status = 400, body = ErrorEnvelope), (status = 403, body = ErrorEnvelope), (status = 409, body = ErrorEnvelope)))]
async fn create_subtitle_provider(
    SessionSystemSettings(principal): SessionSystemSettings,
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    JsonObject(body): JsonObject<SaveSubtitleProviderBody>,
) -> Result<(StatusCode, Json<SubtitleProviderResponse>), ApiError> {
    state
        .check_interactive_rate_limit("subtitles.provider.create", principal.user_id)
        .await?;
    let created = state.runtime.subtitles.create_provider(body.into()).await?;
    state
        .record_audit(
            Some(principal.user_id),
            "subtitle_provider.created",
            None,
            &ctx,
            json!({ "provider_id": created.id, "name": created.name, "provider_type": created.provider_type }),
        )
        .await;
    Ok((StatusCode::CREATED, Json(created.into())))
}

#[utoipa::path(put, path = "/subtitles/providers/{id}", tag = "Subtitles",
    params(("id" = i64, Path, description = "Subtitle provider ID")),
    request_body = SaveSubtitleProviderBody,
    responses((status = 200, body = SubtitleProviderResponse), (status = 400, body = ErrorEnvelope), (status = 403, body = ErrorEnvelope), (status = 404, body = ErrorEnvelope)))]
async fn update_subtitle_provider(
    SessionSystemSettings(principal): SessionSystemSettings,
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<SaveSubtitleProviderBody>,
) -> Result<Json<SubtitleProviderResponse>, ApiError> {
    state
        .check_interactive_rate_limit("subtitles.provider.update", principal.user_id)
        .await?;
    let updated = state
        .runtime
        .subtitles
        .update_provider(id, body.into())
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "subtitle_provider.updated",
            None,
            &ctx,
            json!({ "provider_id": updated.id, "name": updated.name }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(delete, path = "/subtitles/providers/{id}", tag = "Subtitles",
    params(("id" = i64, Path, description = "Subtitle provider ID")),
    responses((status = 204), (status = 403, body = ErrorEnvelope), (status = 404, body = ErrorEnvelope)))]
async fn delete_subtitle_provider(
    SessionSystemSettings(principal): SessionSystemSettings,
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    state
        .check_interactive_rate_limit("subtitles.provider.delete", principal.user_id)
        .await?;
    state.runtime.subtitles.delete_provider(id).await?;
    state
        .record_audit(
            Some(principal.user_id),
            "subtitle_provider.deleted",
            None,
            &ctx,
            json!({ "provider_id": id }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(post, path = "/subtitles/providers/test", tag = "Subtitles",
    request_body = TestSubtitleProviderBody,
    responses((status = 200, body = SubtitleProviderTestResponse), (status = 400, body = ErrorEnvelope), (status = 403, body = ErrorEnvelope)))]
async fn test_subtitle_provider(
    SessionSystemSettings(principal): SessionSystemSettings,
    State(state): State<Arc<ServerState>>,
    JsonObject(body): JsonObject<TestSubtitleProviderBody>,
) -> Result<Json<SubtitleProviderTestResponse>, ApiError> {
    state
        .check_ops_rate_limit("subtitles.provider.test", principal.user_id)
        .await?;
    let res = state.runtime.subtitles.test_provider(body.into()).await?;
    Ok(Json(res.into()))
}

#[utoipa::path(get, path = "/subtitles/profiles", tag = "Subtitles",
    responses((status = 200, body = [SubtitleProfileResponse]), (status = 401, body = ErrorEnvelope), (status = 403, body = ErrorEnvelope)))]
async fn list_subtitle_profiles(
    RequireLibraryView(_principal): RequireLibraryView,
    State(state): State<Arc<ServerState>>,
) -> Result<Json<Vec<SubtitleProfileResponse>>, ApiError> {
    let items = state.runtime.subtitles.list_profiles().await?;
    Ok(Json(items.into_iter().map(Into::into).collect()))
}

#[utoipa::path(post, path = "/subtitles/profiles", tag = "Subtitles",
    request_body = SaveSubtitleProfileBody,
    responses((status = 201, body = SubtitleProfileResponse), (status = 400, body = ErrorEnvelope), (status = 409, body = ErrorEnvelope)))]
async fn create_subtitle_profile(
    RequireSystemSettings(principal): RequireSystemSettings,
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    JsonObject(body): JsonObject<SaveSubtitleProfileBody>,
) -> Result<(StatusCode, Json<SubtitleProfileResponse>), ApiError> {
    let created = state.runtime.subtitles.create_profile(body.into()).await?;
    state
        .record_audit(
            Some(principal.user_id),
            "subtitle_profile.created",
            None,
            &ctx,
            json!({ "profile_id": created.id, "name": created.name }),
        )
        .await;
    Ok((StatusCode::CREATED, Json(created.into())))
}

#[utoipa::path(put, path = "/subtitles/profiles/{id}", tag = "Subtitles",
    params(("id" = i64, Path, description = "Subtitle profile ID")),
    request_body = SaveSubtitleProfileBody,
    responses((status = 200, body = SubtitleProfileResponse), (status = 400, body = ErrorEnvelope), (status = 404, body = ErrorEnvelope)))]
async fn update_subtitle_profile(
    RequireSystemSettings(principal): RequireSystemSettings,
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<SaveSubtitleProfileBody>,
) -> Result<Json<SubtitleProfileResponse>, ApiError> {
    let updated = state
        .runtime
        .subtitles
        .update_profile(id, body.into())
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "subtitle_profile.updated",
            None,
            &ctx,
            json!({ "profile_id": updated.id, "name": updated.name }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(delete, path = "/subtitles/profiles/{id}", tag = "Subtitles",
    params(("id" = i64, Path, description = "Subtitle profile ID")),
    responses((status = 204), (status = 404, body = ErrorEnvelope)))]
async fn delete_subtitle_profile(
    RequireSystemSettings(principal): RequireSystemSettings,
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    state.runtime.subtitles.delete_profile(id).await?;
    state
        .record_audit(
            Some(principal.user_id),
            "subtitle_profile.deleted",
            None,
            &ctx,
            json!({ "profile_id": id }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get, path = "/subtitles/assignments", tag = "Subtitles",
    params(SubtitleAssignmentsQuery),
    responses((status = 200, body = [SubtitleAssignmentResponse]), (status = 403, body = ErrorEnvelope)))]
async fn list_subtitle_assignments(
    RequireLibraryView(_principal): RequireLibraryView,
    State(state): State<Arc<ServerState>>,
    Query(q): Query<SubtitleAssignmentsQuery>,
) -> Result<Json<Vec<SubtitleAssignmentResponse>>, ApiError> {
    let items = state
        .runtime
        .subtitles
        .list_assignments(q.library_id, q.media_item_id, q.version_target_id)
        .await?;
    Ok(Json(items.into_iter().map(Into::into).collect()))
}

#[utoipa::path(put, path = "/subtitles/libraries/{library_id}/assignment", tag = "Subtitles",
    params(("library_id" = LibraryId, Path, description = "Library ID")),
    request_body = SetSubtitleAssignmentBody,
    responses((status = 200, body = Option<SubtitleAssignmentResponse>), (status = 400, body = ErrorEnvelope), (status = 404, body = ErrorEnvelope)))]
async fn set_library_assignment(
    RequireSystemSettings(_principal): RequireSystemSettings,
    State(state): State<Arc<ServerState>>,
    Path(library_id): Path<LibraryId>,
    JsonObject(body): JsonObject<SetSubtitleAssignmentBody>,
) -> Result<Json<Option<SubtitleAssignmentResponse>>, ApiError> {
    let res = state
        .runtime
        .subtitles
        .set_library_assignment(library_id, body.into())
        .await?;
    Ok(Json(res.map(Into::into)))
}

#[utoipa::path(put, path = "/subtitles/media/{media_item_id}/assignment", tag = "Subtitles",
    params(("media_item_id" = MediaItemId, Path, description = "Media item ID")),
    request_body = SetSubtitleAssignmentBody,
    responses((status = 200, body = Option<SubtitleAssignmentResponse>), (status = 400, body = ErrorEnvelope), (status = 404, body = ErrorEnvelope)))]
async fn set_media_assignment(
    RequireLibraryManage(_principal): RequireLibraryManage,
    State(state): State<Arc<ServerState>>,
    Path(media_item_id): Path<MediaItemId>,
    JsonObject(body): JsonObject<SetSubtitleAssignmentBody>,
) -> Result<Json<Option<SubtitleAssignmentResponse>>, ApiError> {
    let res = state
        .runtime
        .subtitles
        .set_media_item_assignment(media_item_id, body.into())
        .await?;
    Ok(Json(res.map(Into::into)))
}

#[utoipa::path(put, path = "/subtitles/targets/{version_target_id}/assignment", tag = "Subtitles",
    params(("version_target_id" = VersionTargetId, Path, description = "Version target ID")),
    request_body = SetSubtitleAssignmentBody,
    responses((status = 200, body = Option<SubtitleAssignmentResponse>), (status = 400, body = ErrorEnvelope), (status = 404, body = ErrorEnvelope)))]
async fn set_target_assignment(
    RequireLibraryManage(_principal): RequireLibraryManage,
    State(state): State<Arc<ServerState>>,
    Path(version_target_id): Path<VersionTargetId>,
    JsonObject(body): JsonObject<SetSubtitleAssignmentBody>,
) -> Result<Json<Option<SubtitleAssignmentResponse>>, ApiError> {
    let res = state
        .runtime
        .subtitles
        .set_target_assignment(version_target_id, body.into())
        .await?;
    Ok(Json(res.map(Into::into)))
}

#[utoipa::path(put, path = "/subtitles/targets/bulk-assignment", tag = "Subtitles",
    request_body = BulkSetSubtitleAssignmentBody,
    responses((status = 200, body = BulkSetSubtitleAssignmentResponse), (status = 400, body = ErrorEnvelope), (status = 404, body = ErrorEnvelope)))]
async fn bulk_set_target_assignments(
    RequireLibraryManage(_principal): RequireLibraryManage,
    State(state): State<Arc<ServerState>>,
    JsonObject(body): JsonObject<BulkSetSubtitleAssignmentBody>,
) -> Result<Json<BulkSetSubtitleAssignmentResponse>, ApiError> {
    let res = state
        .runtime
        .subtitles
        .bulk_set_target_assignments(body.into())
        .await?;
    Ok(Json(res.into()))
}

#[utoipa::path(get, path = "/subtitles/media/{media_item_id}", tag = "Subtitles",
    params(("media_item_id" = MediaItemId, Path, description = "Media item ID")),
    responses((status = 200, body = [MediaFileSubtitlesResponse]), (status = 403, body = ErrorEnvelope)))]
async fn get_media_subtitles(
    RequireLibraryView(_principal): RequireLibraryView,
    State(state): State<Arc<ServerState>>,
    Path(media_item_id): Path<MediaItemId>,
) -> Result<Json<Vec<MediaFileSubtitlesResponse>>, ApiError> {
    let items = state
        .runtime
        .subtitles
        .get_media_subtitles(media_item_id)
        .await?;
    Ok(Json(items.into_iter().map(Into::into).collect()))
}

#[utoipa::path(get, path = "/subtitles/files/{media_file_id}", tag = "Subtitles",
    params(("media_file_id" = MediaFileId, Path, description = "Media file ID")),
    responses((status = 200, body = MediaFileSubtitlesResponse), (status = 404, body = ErrorEnvelope)))]
async fn get_file_subtitles(
    RequireLibraryView(_principal): RequireLibraryView,
    State(state): State<Arc<ServerState>>,
    Path(media_file_id): Path<MediaFileId>,
) -> Result<Json<MediaFileSubtitlesResponse>, ApiError> {
    let res = state
        .runtime
        .subtitles
        .get_file_subtitles(media_file_id)
        .await?;
    Ok(Json(res.into()))
}

#[utoipa::path(get, path = "/subtitles/wanted", tag = "Subtitles",
    params(SubtitleWantedParams),
    responses((status = 200, body = SubtitleWantedPageResponse), (status = 400, body = ErrorEnvelope)))]
async fn list_wanted_subtitles(
    RequireLibraryView(_principal): RequireLibraryView,
    State(state): State<Arc<ServerState>>,
    Query(p): Query<SubtitleWantedParams>,
) -> Result<Json<SubtitleWantedPageResponse>, ApiError> {
    let res = state
        .runtime
        .subtitles
        .list_wanted_missing(SubtitleWantedQuery {
            library_id: p.library_id,
            media_type: p.media_type,
            language: p.language,
            page: p.page,
            page_size: p.page_size,
        })
        .await?;
    Ok(Json(res.into()))
}

#[utoipa::path(get, path = "/subtitles/history", tag = "Subtitles",
    params(SubtitleHistoryParams),
    responses((status = 200, body = [SubtitleHistoryResponse]), (status = 403, body = ErrorEnvelope)))]
async fn list_subtitle_history(
    RequireLibraryView(_principal): RequireLibraryView,
    State(state): State<Arc<ServerState>>,
    Query(p): Query<SubtitleHistoryParams>,
) -> Result<Json<Vec<SubtitleHistoryResponse>>, ApiError> {
    let items = state
        .runtime
        .subtitles
        .list_history(p.media_item_id, p.media_file_id, p.limit)
        .await?;
    Ok(Json(items.into_iter().map(Into::into).collect()))
}

#[utoipa::path(get, path = "/subtitles/blocklist", tag = "Subtitles",
    params(SubtitleBlocklistParams),
    responses((status = 200, body = [SubtitleBlocklistResponse]), (status = 403, body = ErrorEnvelope)))]
async fn list_subtitle_blocklist(
    RequireLibraryView(_principal): RequireLibraryView,
    State(state): State<Arc<ServerState>>,
    Query(p): Query<SubtitleBlocklistParams>,
) -> Result<Json<Vec<SubtitleBlocklistResponse>>, ApiError> {
    let items = state
        .runtime
        .subtitles
        .list_blocklist(p.media_file_id, p.limit)
        .await?;
    Ok(Json(items.into_iter().map(Into::into).collect()))
}

#[utoipa::path(delete, path = "/subtitles/blocklist/{id}", tag = "Subtitles",
    params(("id" = i64, Path, description = "Blocklist entry ID")),
    responses((status = 204), (status = 404, body = ErrorEnvelope)))]
async fn remove_subtitle_blocklist(
    RequireLibraryManage(_principal): RequireLibraryManage,
    State(state): State<Arc<ServerState>>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    state.runtime.subtitles.remove_blocklist_entry(id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(post, path = "/subtitles/files/{media_file_id}/search", tag = "Subtitles",
    params(("media_file_id" = MediaFileId, Path, description = "Media file ID")),
    request_body = SubtitleSearchBody,
    responses((status = 200, body = [SubtitleSearchCandidateResponse]), (status = 400, body = ErrorEnvelope), (status = 404, body = ErrorEnvelope)))]
async fn search_file_subtitles(
    RequireLibraryManage(principal): RequireLibraryManage,
    State(state): State<Arc<ServerState>>,
    Path(media_file_id): Path<MediaFileId>,
    JsonObject(body): JsonObject<SubtitleSearchBody>,
) -> Result<Json<Vec<SubtitleSearchCandidateResponse>>, ApiError> {
    state
        .check_interactive_rate_limit("subtitles.search", principal.user_id)
        .await?;
    let hits = state
        .runtime
        .subtitles
        .interactive_search(media_file_id, body.language, body.forced)
        .await?;
    Ok(Json(hits.into_iter().map(Into::into).collect()))
}

#[utoipa::path(post, path = "/subtitles/files/{media_file_id}/download", tag = "Subtitles",
    params(("media_file_id" = MediaFileId, Path, description = "Media file ID")),
    request_body = DownloadSubtitleBody,
    responses((status = 201, body = MediaSubtitleResponse), (status = 400, body = ErrorEnvelope), (status = 403, body = ErrorEnvelope), (status = 404, body = ErrorEnvelope)))]
async fn download_subtitle(
    RequireLibraryManage(_principal): RequireLibraryManage,
    State(state): State<Arc<ServerState>>,
    Path(media_file_id): Path<MediaFileId>,
    JsonObject(body): JsonObject<DownloadSubtitleBody>,
) -> Result<(StatusCode, Json<MediaSubtitleResponse>), ApiError> {
    let cancel = CancellationToken::new();
    let saved = state
        .runtime
        .subtitles
        .download_and_install_subtitle(media_file_id, body.into(), &cancel)
        .await?;
    Ok((StatusCode::CREATED, Json(saved.into())))
}

#[utoipa::path(post, path = "/subtitles/files/{media_file_id}/upload", tag = "Subtitles",
    params(("media_file_id" = MediaFileId, Path, description = "Media file ID")),
    request_body = UploadSubtitleBody,
    responses((status = 201, body = MediaSubtitleResponse), (status = 400, body = ErrorEnvelope), (status = 403, body = ErrorEnvelope), (status = 404, body = ErrorEnvelope)))]
async fn upload_subtitle(
    RequireLibraryManage(_principal): RequireLibraryManage,
    State(state): State<Arc<ServerState>>,
    Path(media_file_id): Path<MediaFileId>,
    JsonObject(body): JsonObject<UploadSubtitleBody>,
) -> Result<(StatusCode, Json<MediaSubtitleResponse>), ApiError> {
    let raw_bytes = base64::engine::general_purpose::STANDARD
        .decode(body.content_base64.trim())
        .map_err(|_| ApiError::BadRequest("Invalid base64 subtitle payload".to_string()))?;
    if raw_bytes.is_empty() || raw_bytes.len() > MAX_MANUAL_SUBTITLE_UPLOAD_BYTES {
        return Err(ApiError::BadRequest(
            "Uploaded subtitle must be between 1 byte and 2 MiB".to_string(),
        ));
    }
    let saved = state
        .runtime
        .subtitles
        .upload_manual_subtitle(
            media_file_id,
            ManualUploadSubtitleInput {
                language: body.language,
                format: body.format,
                forced: body.forced,
                hearing_impaired: body.hearing_impaired,
                filename: body.filename,
                raw_bytes,
            },
        )
        .await?;
    Ok((StatusCode::CREATED, Json(saved.into())))
}

#[utoipa::path(post, path = "/subtitles/{id}/sync", tag = "Subtitles",
    params(("id" = i64, Path, description = "Media subtitle ID")),
    responses((status = 202, body = SubtitleJobQueuedResponse), (status = 403, body = ErrorEnvelope)))]
async fn sync_subtitle(
    RequireLibraryManage(principal): RequireLibraryManage,
    State(state): State<Arc<ServerState>>,
    Path(id): Path<i64>,
) -> Result<(StatusCode, Json<SubtitleJobQueuedResponse>), ApiError> {
    state
        .check_ops_rate_limit("subtitles.sync", principal.user_id)
        .await?;
    let res = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_SUBTITLE_SYNC_TIMING.to_string(),
            queue_class: QueueClass::DiskIo,
            dedup_key: Some(format!("subtitle_sync_timing:{id}")),
            priority: 6,
            payload: json!({ "media_subtitle_id": id }),
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(SubtitleJobQueuedResponse {
            job_id: Some(res.job_id),
        }),
    ))
}

#[utoipa::path(delete, path = "/subtitles/{id}", tag = "Subtitles",
    params(("id" = i64, Path, description = "Media subtitle ID")),
    responses((status = 204), (status = 400, body = ErrorEnvelope), (status = 403, body = ErrorEnvelope), (status = 404, body = ErrorEnvelope)))]
async fn delete_subtitle(
    RequireLibraryManage(_principal): RequireLibraryManage,
    State(state): State<Arc<ServerState>>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    state.runtime.subtitles.delete_subtitle(id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(post, path = "/subtitles/{id}/blocklist-replace", tag = "Subtitles",
    params(("id" = i64, Path, description = "Media subtitle ID")),
    request_body = BlocklistReplaceSubtitleBody,
    responses((status = 200, body = SubtitleJobQueuedResponse), (status = 400, body = ErrorEnvelope), (status = 403, body = ErrorEnvelope), (status = 404, body = ErrorEnvelope)))]
async fn blocklist_replace_subtitle(
    RequireLibraryManage(_principal): RequireLibraryManage,
    State(state): State<Arc<ServerState>>,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<BlocklistReplaceSubtitleBody>,
) -> Result<Json<SubtitleJobQueuedResponse>, ApiError> {
    let job_id = state
        .runtime
        .subtitles
        .blocklist_and_replace_subtitle(id, body.reason, body.enqueue_search)
        .await?;
    Ok(Json(SubtitleJobQueuedResponse { job_id }))
}

#[utoipa::path(post, path = "/subtitles/issues/{issue_id}/fix", tag = "Subtitles",
    params(("issue_id" = i64, Path, description = "Media issue ID")),
    request_body = FixSubtitleIssueBody,
    responses((status = 202, body = FixSubtitleIssueResponse), (status = 400, body = ErrorEnvelope), (status = 403, body = ErrorEnvelope), (status = 404, body = ErrorEnvelope)))]
async fn fix_subtitle_issue(
    RequireLibraryManageOrRequestsManage(principal): RequireLibraryManageOrRequestsManage,
    State(state): State<Arc<ServerState>>,
    Path(issue_id): Path<i64>,
    JsonObject(body): JsonObject<FixSubtitleIssueBody>,
) -> Result<(StatusCode, Json<FixSubtitleIssueResponse>), ApiError> {
    state
        .check_ops_rate_limit("subtitles.issues.fix", principal.user_id)
        .await?;
    let res = state
        .runtime
        .subtitles
        .fix_subtitle_issue(&principal, issue_id, body.into())
        .await?;
    Ok((StatusCode::ACCEPTED, Json(res.into())))
}

#[utoipa::path(post, path = "/subtitles/jobs/sweep", tag = "Subtitles",
    responses((status = 202, body = SubtitleJobQueuedResponse), (status = 403, body = ErrorEnvelope)))]
async fn run_subtitle_sweep_job(
    RequireSystemSettings(principal): RequireSystemSettings,
    State(state): State<Arc<ServerState>>,
) -> Result<(StatusCode, Json<SubtitleJobQueuedResponse>), ApiError> {
    state
        .check_ops_rate_limit("subtitles.jobs.sweep", principal.user_id)
        .await?;
    let res = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_SUBTITLE_BACKLOG_SWEEP.to_string(),
            queue_class: QueueClass::ExternalApi,
            dedup_key: Some(marquee_core::DEDUP_SUBTITLE_BACKLOG_SWEEP.to_string()),
            priority: 2,
            payload: json!({}),
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(SubtitleJobQueuedResponse {
            job_id: Some(res.job_id),
        }),
    ))
}

#[utoipa::path(post, path = "/subtitles/jobs/backfill", tag = "Subtitles",
    request_body = SubtitleBackfillBody,
    responses((status = 202, body = SubtitleJobQueuedResponse), (status = 403, body = ErrorEnvelope)))]
async fn run_subtitle_backfill_job(
    RequireSystemSettings(principal): RequireSystemSettings,
    State(state): State<Arc<ServerState>>,
    JsonObject(body): JsonObject<SubtitleBackfillBody>,
) -> Result<(StatusCode, Json<SubtitleJobQueuedResponse>), ApiError> {
    state
        .check_ops_rate_limit("subtitles.jobs.backfill", principal.user_id)
        .await?;
    let dedup = match body.library_id {
        Some(lid) => format!("{DEDUP_SUBTITLE_INVENTORY_BACKFILL}:lib:{}", lid.as_i64()),
        None => DEDUP_SUBTITLE_INVENTORY_BACKFILL.to_string(),
    };
    let res = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_SUBTITLE_INVENTORY_BACKFILL.to_string(),
            queue_class: QueueClass::DiskIo,
            dedup_key: Some(dedup),
            priority: -2,
            payload: json!({ "library_id": body.library_id.map(|l| l.as_i64()) }),
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(SubtitleJobQueuedResponse {
            job_id: Some(res.job_id),
        }),
    ))
}

#[utoipa::path(post, path = "/subtitles/jobs/search-wanted", tag = "Subtitles",
    request_body = SearchWantedSubtitlesBody,
    responses((status = 202, body = SubtitleJobsBatchQueuedResponse), (status = 400, body = ErrorEnvelope), (status = 404, body = ErrorEnvelope)))]
async fn search_wanted_batch(
    RequireLibraryManage(principal): RequireLibraryManage,
    State(state): State<Arc<ServerState>>,
    JsonObject(body): JsonObject<SearchWantedSubtitlesBody>,
) -> Result<(StatusCode, Json<SubtitleJobsBatchQueuedResponse>), ApiError> {
    state
        .check_ops_rate_limit("subtitles.jobs.search_wanted", principal.user_id)
        .await?;
    if body.media_file_ids.is_empty() || body.media_file_ids.len() > MAX_SEARCH_WANTED_FILES {
        return Err(ApiError::BadRequest(format!(
            "media_file_ids must contain between 1 and {MAX_SEARCH_WANTED_FILES} file IDs"
        )));
    }
    let mut seen = BTreeSet::new();
    for fid in &body.media_file_ids {
        if !seen.insert(fid.as_i64()) {
            return Err(ApiError::BadRequest(format!(
                "Duplicate media_file_id {} in request",
                fid.as_i64()
            )));
        }
    }
    // Validate every file exists before queueing any background work (404 on unknown ID).
    for fid in &body.media_file_ids {
        let _ = state.runtime.subtitles.get_file_subtitles(*fid).await?;
    }
    let mut job_ids = Vec::with_capacity(body.media_file_ids.len());
    for fid in body.media_file_ids {
        let id_num = fid.as_i64();
        let res = state
            .runtime
            .jobs
            .enqueue(EnqueueJobRequest {
                kind: JOB_SUBTITLE_POST_IMPORT.to_string(),
                queue_class: QueueClass::ExternalApi,
                dedup_key: Some(format!("subtitle_post_import:{id_num}")),
                priority: 5,
                payload: json!({ "media_file_id": id_num }),
                max_attempts: 1,
                created_by_user_id: Some(principal.user_id),
            })
            .await?;
        job_ids.push(res.job_id);
    }
    Ok((
        StatusCode::ACCEPTED,
        Json(SubtitleJobsBatchQueuedResponse { job_ids }),
    ))
}

pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    let upload_router = OpenApiRouter::new()
        .routes(routes!(upload_subtitle))
        .layer(DefaultBodyLimit::max(MAX_UPLOAD_BODY_BYTES));

    OpenApiRouter::new()
        .routes(routes!(list_subtitle_providers, create_subtitle_provider))
        .routes(routes!(update_subtitle_provider, delete_subtitle_provider))
        .routes(routes!(test_subtitle_provider))
        .routes(routes!(list_subtitle_profiles, create_subtitle_profile))
        .routes(routes!(update_subtitle_profile, delete_subtitle_profile))
        .routes(routes!(list_subtitle_assignments))
        .routes(routes!(set_library_assignment))
        .routes(routes!(set_media_assignment))
        .routes(routes!(set_target_assignment))
        .routes(routes!(bulk_set_target_assignments))
        .routes(routes!(get_media_subtitles))
        .routes(routes!(get_file_subtitles))
        .routes(routes!(list_wanted_subtitles))
        .routes(routes!(list_subtitle_history))
        .routes(routes!(list_subtitle_blocklist))
        .routes(routes!(remove_subtitle_blocklist))
        .routes(routes!(search_file_subtitles))
        .routes(routes!(download_subtitle))
        .merge(upload_router)
        .routes(routes!(sync_subtitle))
        .routes(routes!(delete_subtitle))
        .routes(routes!(blocklist_replace_subtitle))
        .routes(routes!(fix_subtitle_issue))
        .routes(routes!(run_subtitle_sweep_job))
        .routes(routes!(run_subtitle_backfill_job))
        .routes(routes!(search_wanted_batch))
}
