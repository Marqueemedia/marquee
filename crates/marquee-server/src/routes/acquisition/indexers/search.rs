//! Indexer search, bulk search, RSS sync, and missing/upgrade sweep HTTP handlers.
//!
//! Delegates interactive/automatic target searches to `marquee-core::acquisition` and enqueues
//! background search/RSS/sweep jobs via `marquee-core::jobs`.
//! Does *not* own indexer CRUD or health endpoints (`indexers::crud`).
//! Invariants: enforces `RequireLibraryManage` (plus `queue.manage` for non-interactive grabs) or
//! `RequireQueueManage` pre-body and applies `check_ops_rate_limit`.

use std::collections::HashSet;
use std::sync::Arc;

use axum::{Json, extract::State, http::StatusCode};
use serde::Deserialize;
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::jobs::{DEDUP_MISSING_UPGRADE_SWEEP, DEDUP_RSS_SYNC};
use marquee_core::{
    EnqueueJobRequest, JOB_MISSING_UPGRADE_SWEEP, JOB_RSS_SYNC, JOB_TARGET_SEARCH,
};
use marquee_domain::{QueueClass, VersionTargetId};

use super::super::{MAX_QUERY_OVERRIDE_LEN, validate_vec_bound};
use super::{SearchTargetBody, TargetSearchResponse};
use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{RequireLibraryManage, RequireQueueManage, ServerState};
use crate::routes::jobs::AsyncJobAcceptedResponse;

#[derive(Debug, Deserialize, ToSchema)]
pub struct BulkSearchTargetsBody {
    pub target_ids: Vec<VersionTargetId>,
}

const MAX_BULK_SEARCH_TARGETS: usize = 2_000;

#[utoipa::path(
    post,
    path = "/indexers/search",
    tag = "Indexers",
    request_body = SearchTargetBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Evaluated search results across enabled indexers", body = TargetSearchResponse),
        (status = 400, description = "Invalid search parameters", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Target not found", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn search_indexers(
    State(state): State<Arc<ServerState>>,
    RequireLibraryManage(principal): RequireLibraryManage,
    JsonObject(body): JsonObject<SearchTargetBody>,
) -> Result<Json<TargetSearchResponse>, ApiError> {
    if !body.interactive {
        principal.require_permission("queue.manage")?;
    }
    state
        .check_ops_rate_limit("indexers.search", principal.user_id)
        .await?;
    if body.season.is_some_and(|s| s < 0) {
        return Err(ApiError::validation(
            "season",
            "season must be non-negative",
        ));
    }
    if body.episode.is_some_and(|e| e < 0) {
        return Err(ApiError::validation(
            "episode",
            "episode must be non-negative",
        ));
    }
    if body.episode.is_some() && body.season.is_none() {
        return Err(ApiError::validation(
            "season",
            "season is required when episode is specified",
        ));
    }
    if let Some(ref query) = body.query_override {
        if query.chars().any(char::is_control) || query.chars().count() > MAX_QUERY_OVERRIDE_LEN {
            return Err(ApiError::validation(
                "query_override",
                format!(
                    "query_override must be at most {MAX_QUERY_OVERRIDE_LEN} characters and contain no control characters"
                ),
            ));
        }
        if !body.interactive && !query.trim().is_empty() {
            return Err(ApiError::validation(
                "query_override",
                "query_override is only supported for interactive searches",
            ));
        }
    }
    let resp: TargetSearchResponse = if body.interactive {
        state
            .runtime
            .acquisition
            .search_target_with_query(
                body.version_target_id,
                body.season,
                body.episode,
                true,
                body.query_override.as_deref(),
            )
            .await?
            .into()
    } else {
        state
            .runtime
            .acquisition
            .auto_search_and_grab_detailed(body.version_target_id, body.season, body.episode)
            .await?
            .into()
    };
    Ok(Json(resp))
}

#[utoipa::path(
    post,
    path = "/indexers/search-bulk",
    tag = "Indexers",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    request_body = BulkSearchTargetsBody,
    responses(
        (status = 202, description = "Background automatic search job queued for selected targets", body = AsyncJobAcceptedResponse),
        (status = 400, description = "Invalid target_ids payload", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn trigger_bulk_search(
    State(state): State<Arc<ServerState>>,
    RequireQueueManage(principal): RequireQueueManage,
    JsonObject(body): JsonObject<BulkSearchTargetsBody>,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    state
        .check_ops_rate_limit("indexers.search_bulk", principal.user_id)
        .await?;
    validate_vec_bound("target_ids", body.target_ids.len(), MAX_BULK_SEARCH_TARGETS)?;
    let mut seen = HashSet::with_capacity(body.target_ids.len());
    let mut unique_ids = Vec::with_capacity(body.target_ids.len());
    for tid in body.target_ids {
        let raw = tid.as_i64();
        if raw > 0 && seen.insert(raw) {
            unique_ids.push(raw);
        }
    }
    if unique_ids.is_empty() {
        return Err(ApiError::validation(
            "target_ids",
            "at least one valid target_id is required",
        ));
    }
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_TARGET_SEARCH.to_string(),
            queue_class: QueueClass::ExternalApi,
            dedup_key: None,
            priority: 5,
            payload: json!({
                "version_target_ids": unique_ids,
            }),
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

#[utoipa::path(
    post,
    path = "/indexers/rss-sync",
    tag = "Indexers",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 202, description = "RSS sync job queued", body = AsyncJobAcceptedResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn trigger_rss_sync(
    State(state): State<Arc<ServerState>>,
    RequireQueueManage(principal): RequireQueueManage,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    state
        .check_ops_rate_limit("indexers.rss_sync", principal.user_id)
        .await?;
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_RSS_SYNC.to_string(),
            queue_class: QueueClass::ExternalApi,
            dedup_key: Some(DEDUP_RSS_SYNC.to_string()),
            priority: 5,
            payload: json!({}),
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

#[utoipa::path(
    post,
    path = "/indexers/sweep",
    tag = "Indexers",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 202, description = "Missing/upgrade sweep job queued", body = AsyncJobAcceptedResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn trigger_missing_sweep(
    State(state): State<Arc<ServerState>>,
    RequireQueueManage(principal): RequireQueueManage,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    state
        .check_ops_rate_limit("indexers.sweep", principal.user_id)
        .await?;
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_MISSING_UPGRADE_SWEEP.to_string(),
            queue_class: QueueClass::ExternalApi,
            dedup_key: Some(DEDUP_MISSING_UPGRADE_SWEEP.to_string()),
            priority: 5,
            payload: json!({}),
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(search_indexers))
        .routes(routes!(trigger_bulk_search))
        .routes(routes!(trigger_rss_sync))
        .routes(routes!(trigger_missing_sweep))
}
