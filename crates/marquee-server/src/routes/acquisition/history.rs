//! Acquisition activity history and blocklist HTTP routes (`/downloads/history/*`, `/downloads/blocklist/*`).
//!
//! Delegates paginated history/blocklist queries, blocklist mutations, and mark-failed actions to
//! `marquee-core::acquisition` (and enqueues fallback searches via `marquee-core::jobs`).
//! Invariants: read endpoints enforce `RequireQueueView` pre-Query; mutations enforce
//! `RequireQueueManage` pre-Path/pre-body; pagination and `download_id` bounds are validated.

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::jobs::target_search_scoped_dedup_key;
use marquee_core::{
    ActivityHistoryFilter, ActivityHistoryView, AddBlocklistInput, BlocklistEntryView,
    EnqueueJobRequest, JOB_TARGET_SEARCH,
};
use marquee_db::{PageRequest, Paginated};
use marquee_domain::{
    ActivityEventType, ActivityHistoryId, BlocklistId, DownloadProtocol, EpisodeId, MediaItemId,
    QueueClass, TrackedDownloadId, VersionTargetId,
};

use super::queue::MarkFailedResponse;
use super::{MAX_DOWNLOAD_ID_LEN, MAX_EPISODE_IDS, validate_page_bounds, validate_vec_bound};
use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{RequireQueueManage, RequireQueueView, ServerState};
use crate::proxy::RequestContext;

#[derive(Debug, Serialize, ToSchema)]
pub struct BlocklistEntryResponse {
    pub id: BlocklistId,
    pub media_item_id: Option<MediaItemId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub episode_ids: Vec<EpisodeId>,
    pub indexer_name: Option<String>,
    pub protocol: DownloadProtocol,
    pub release_title: String,
    pub download_id: Option<String>,
    pub reason: String,
    pub created_at: DateTime<Utc>,
}

impl From<BlocklistEntryView> for BlocklistEntryResponse {
    fn from(v: BlocklistEntryView) -> Self {
        Self {
            id: v.id,
            media_item_id: v.media_item_id,
            episode_ids: v.episode_ids,
            indexer_name: v.indexer_name,
            protocol: v.protocol,
            release_title: v.release_title,
            download_id: v.download_id,
            reason: v.reason,
            created_at: v.created_at,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct AddBlocklistBody {
    pub media_item_id: Option<MediaItemId>,
    #[serde(default)]
    pub episode_ids: Vec<EpisodeId>,
    pub indexer_name: Option<String>,
    pub protocol: DownloadProtocol,
    pub release_title: String,
    pub download_id: Option<String>,
    pub reason: String,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct BlocklistQueryParams {
    pub media_item_id: Option<i64>,
    pub page: Option<u64>,
    pub page_size: Option<u64>,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct HistoryQueryParams {
    pub media_item_id: Option<i64>,
    pub version_target_id: Option<i64>,
    pub episode_id: Option<i64>,
    pub event_type: Option<ActivityEventType>,
    pub download_id: Option<String>,
    pub since: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
    pub page: Option<u64>,
    pub page_size: Option<u64>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ActivityHistoryResponse {
    pub id: ActivityHistoryId,
    pub event_type: ActivityEventType,
    pub media_item_id: Option<MediaItemId>,
    pub version_target_id: Option<VersionTargetId>,
    pub episode_id: Option<EpisodeId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub episode_ids: Vec<EpisodeId>,
    pub tracked_download_id: Option<TrackedDownloadId>,
    pub source_title: String,
    pub quality: Option<String>,
    pub custom_format_score: Option<i32>,
    pub protocol: Option<DownloadProtocol>,
    pub indexer_name: Option<String>,
    pub download_client_name: Option<String>,
    pub details: Value,
    pub created_at: DateTime<Utc>,
}

impl From<ActivityHistoryView> for ActivityHistoryResponse {
    fn from(v: ActivityHistoryView) -> Self {
        Self {
            id: v.id,
            event_type: v.event_type,
            media_item_id: v.media_item_id,
            version_target_id: v.version_target_id,
            episode_id: v.episode_id,
            episode_ids: v.episode_ids,
            tracked_download_id: v.tracked_download_id,
            source_title: v.source_title,
            quality: v.quality,
            custom_format_score: v.custom_format_score,
            protocol: v.protocol,
            indexer_name: v.indexer_name,
            download_client_name: v.download_client_name,
            details: v.details,
            created_at: v.created_at,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DeletedCountResponse {
    pub deleted: u64,
}

#[utoipa::path(
    get,
    path = "/downloads/history",
    tag = "Downloads",
    params(HistoryQueryParams),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Paginated download & import activity history", body = Paginated<ActivityHistoryResponse>),
        (status = 400, description = "Invalid query parameter", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn list_history(
    State(state): State<Arc<ServerState>>,
    RequireQueueView(principal): RequireQueueView,
    Query(q): Query<HistoryQueryParams>,
) -> Result<Json<Paginated<ActivityHistoryResponse>>, ApiError> {
    state
        .check_interactive_rate_limit("downloads.history.list", principal.user_id)
        .await?;
    validate_page_bounds(q.page, q.page_size)?;
    if let Some(ref dl_id) = q.download_id
        && (dl_id.chars().count() > MAX_DOWNLOAD_ID_LEN || dl_id.chars().any(char::is_control))
    {
        return Err(ApiError::validation(
            "download_id",
            format!(
                "download_id must be at most {MAX_DOWNLOAD_ID_LEN} characters and contain no control characters"
            ),
        ));
    }
    let page = PageRequest {
        page: q.page,
        page_size: q.page_size,
    };
    let res = state
        .runtime
        .acquisition
        .list_activity_history(
            ActivityHistoryFilter {
                media_item_id: q.media_item_id.map(MediaItemId::new),
                version_target_id: q.version_target_id.map(VersionTargetId::new),
                episode_id: q.episode_id.map(EpisodeId::new),
                event_type: q.event_type,
                download_id: q.download_id,
                since: q.since,
                until: q.until,
                ..Default::default()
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
    path = "/downloads/blocklist",
    tag = "Downloads",
    params(BlocklistQueryParams),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Paginated blocklist entries", body = Paginated<BlocklistEntryResponse>),
        (status = 400, description = "Invalid pagination parameter", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn list_blocklist(
    State(state): State<Arc<ServerState>>,
    RequireQueueView(principal): RequireQueueView,
    Query(q): Query<BlocklistQueryParams>,
) -> Result<Json<Paginated<BlocklistEntryResponse>>, ApiError> {
    state
        .check_interactive_rate_limit("downloads.blocklist.list", principal.user_id)
        .await?;
    validate_page_bounds(q.page, q.page_size)?;
    let page = PageRequest {
        page: q.page,
        page_size: q.page_size,
    };
    let res = state
        .runtime
        .acquisition
        .list_blocklist(q.media_item_id.map(MediaItemId::new), page)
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
    post,
    path = "/downloads/blocklist",
    tag = "Downloads",
    request_body = AddBlocklistBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Blocklist entry added", body = BlocklistEntryResponse),
        (status = 400, description = "Invalid blocklist entry", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Referenced media item not found", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn add_blocklist(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireQueueManage(principal): RequireQueueManage,
    JsonObject(body): JsonObject<AddBlocklistBody>,
) -> Result<(StatusCode, Json<BlocklistEntryResponse>), ApiError> {
    state
        .check_interactive_rate_limit("downloads.blocklist.add", principal.user_id)
        .await?;
    validate_vec_bound("episode_ids", body.episode_ids.len(), MAX_EPISODE_IDS)?;
    let saved = state
        .runtime
        .acquisition
        .add_blocklist_entry(AddBlocklistInput {
            media_item_id: body.media_item_id,
            episode_ids: body.episode_ids,
            indexer_name: body.indexer_name,
            protocol: body.protocol,
            release_title: body.release_title,
            download_id: body.download_id,
            reason: body.reason,
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "downloads.blocklist_added",
            None,
            &ctx,
            json!({
                "id": saved.id.as_i64(),
                "media_item_id": saved.media_item_id.map(|m| m.as_i64()),
                "protocol": saved.protocol,
            }),
        )
        .await;
    Ok((StatusCode::CREATED, Json(saved.into())))
}

#[utoipa::path(
    delete,
    path = "/downloads/blocklist/{id}",
    tag = "Downloads",
    params(("id" = BlocklistId, Path, description = "Blocklist entry ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Blocklist entry deleted"),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn delete_blocklist_entry(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireQueueManage(principal): RequireQueueManage,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    state
        .check_interactive_rate_limit("downloads.blocklist.delete", principal.user_id)
        .await?;
    state
        .runtime
        .acquisition
        .delete_blocklist_entry(BlocklistId::new(id))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "downloads.blocklist_deleted",
            None,
            &ctx,
            json!({ "id": id }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    delete,
    path = "/downloads/blocklist",
    tag = "Downloads",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Blocklist cleared", body = DeletedCountResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn clear_blocklist(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireQueueManage(principal): RequireQueueManage,
) -> Result<Json<DeletedCountResponse>, ApiError> {
    state
        .check_interactive_rate_limit("downloads.blocklist.clear", principal.user_id)
        .await?;
    let deleted = state.runtime.acquisition.clear_blocklist().await?;
    state
        .record_audit(
            Some(principal.user_id),
            "downloads.blocklist_cleared",
            None,
            &ctx,
            json!({ "deleted": deleted }),
        )
        .await;
    Ok(Json(DeletedCountResponse { deleted }))
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct MarkHistoryFailedQuery {
    #[serde(default)]
    pub trigger_search: bool,
}

#[utoipa::path(
    post,
    path = "/downloads/history/{id}/mark-failed",
    tag = "Downloads",
    params(
        ("id" = ActivityHistoryId, Path, description = "Activity history entry ID"),
        MarkHistoryFailedQuery
    ),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "History grab marked failed and blocklisted", body = MarkFailedResponse),
        (status = 400, description = "Invalid request", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 409, description = "Conflict", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn mark_history_failed(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireQueueManage(principal): RequireQueueManage,
    Path(id): Path<i64>,
    Query(q): Query<MarkHistoryFailedQuery>,
) -> Result<Json<MarkFailedResponse>, ApiError> {
    state
        .check_interactive_rate_limit("downloads.history.mark_failed", principal.user_id)
        .await?;
    let res = state
        .runtime
        .acquisition
        .mark_history_failed(ActivityHistoryId::new(id))
        .await?;
    let mut search_job_id = None;
    if q.trigger_search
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
                    history_id = id,
                    version_target_id = tid.as_i64(),
                    error = %err,
                    "failed to enqueue follow-up search job after marking history failed"
                );
            }
        }
    }
    state
        .record_audit(
            Some(principal.user_id),
            "downloads.history_marked_failed",
            None,
            &ctx,
            json!({
                "history_id": id,
                "trigger_search": q.trigger_search,
                "search_job_id": search_job_id.map(|j| j.as_i64()),
            }),
        )
        .await;
    Ok(Json(MarkFailedResponse::from_result(res, search_job_id)))
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(list_history))
        .routes(routes!(mark_history_failed))
        .routes(routes!(list_blocklist, add_blocklist, clear_blocklist))
        .routes(routes!(delete_blocklist_entry))
}
