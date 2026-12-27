//! Release grab and pending delayed-grab HTTP handlers (`/downloads/grab`, `/downloads/delayed/*`).
//!
//! Delegates release holding/grabbing and delayed-grab controls to `marquee-core::acquisition`.
//! Does *not* own live queue polling or CDH routes (`queue::live`).
//! Invariants: enforces `RequireQueueView`/`RequireQueueManage` pre-Path/pre-Query/pre-body,
//! validates URL and pagination bounds, and records audit entries for grab mutations.

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde_json::json;
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::GrabReleaseRequest;
use marquee_db::{PageRequest, Paginated};
use marquee_domain::PendingDelayedGrabId;

use super::super::{
    MAX_DOWNLOAD_URL_LEN, MAX_EPISODE_IDS, validate_page_bounds, validate_vec_bound,
};
use super::{
    DelayedQueryParams, GrabOutcomeResponse, GrabReleaseBody, PendingDelayedGrabResponse,
    TrackedDownloadResponse,
};
use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{RequireQueueManage, RequireQueueView, ServerState};
use crate::proxy::RequestContext;

#[utoipa::path(
    post,
    path = "/downloads/grab",
    tag = "Downloads",
    request_body = GrabReleaseBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Release grabbed or held by delay profile", body = GrabOutcomeResponse),
        (status = 400, description = "Invalid grab request", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Target or client not found", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn grab_release(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireQueueManage(principal): RequireQueueManage,
    JsonObject(body): JsonObject<GrabReleaseBody>,
) -> Result<Json<GrabOutcomeResponse>, ApiError> {
    state
        .check_ops_rate_limit("downloads.grab", principal.user_id)
        .await?;
    validate_vec_bound("episode_ids", body.episode_ids.len(), MAX_EPISODE_IDS)?;
    if body.download_url.chars().count() > MAX_DOWNLOAD_URL_LEN {
        return Err(ApiError::validation(
            "download_url",
            format!("download_url must be at most {MAX_DOWNLOAD_URL_LEN} characters"),
        ));
    }
    if body.size_bytes.is_some_and(|n| n < 0) {
        return Err(ApiError::validation(
            "size_bytes",
            "size_bytes must be non-negative",
        ));
    }
    let version_target_id = body.version_target_id;
    let protocol = body.protocol;
    let indexer_id = body.indexer_id;
    let outcome = state
        .runtime
        .acquisition
        .hold_or_grab_release(GrabReleaseRequest {
            version_target_id: body.version_target_id,
            episode_ids: body.episode_ids,
            release_title: body.release_title,
            download_url: body.download_url,
            protocol: body.protocol,
            indexer_id: body.indexer_id,
            indexer_name: body.indexer_name,
            download_client_id: body.download_client_id,
            quality: body.quality,
            custom_format_score: body.custom_format_score,
            size_bytes: body.size_bytes,
            published_at: body.published_at,
            info_hash: body.info_hash,
            is_season_pack: body.is_season_pack,
            bypass_delay: body.bypass_delay,
            fallback_triggered: false,
        })
        .await?;
    let outcome_kind = match &outcome {
        marquee_core::GrabOutcome::Grabbed(_) => "grabbed",
        marquee_core::GrabOutcome::Delayed(_) => "delayed",
    };
    state
        .record_audit(
            Some(principal.user_id),
            "downloads.release_grabbed",
            None,
            &ctx,
            json!({
                "version_target_id": version_target_id.as_i64(),
                "protocol": protocol,
                "indexer_id": indexer_id.map(|i| i.as_i64()),
                "outcome": outcome_kind,
            }),
        )
        .await;
    Ok(Json(outcome.into()))
}

#[utoipa::path(
    get,
    path = "/downloads/delayed",
    tag = "Downloads",
    params(DelayedQueryParams),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Paginated pending delayed grabs", body = Paginated<PendingDelayedGrabResponse>),
        (status = 400, description = "Invalid query parameter", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn list_delayed_grabs(
    State(state): State<Arc<ServerState>>,
    RequireQueueView(principal): RequireQueueView,
    Query(q): Query<DelayedQueryParams>,
) -> Result<Json<Paginated<PendingDelayedGrabResponse>>, ApiError> {
    state
        .check_interactive_rate_limit("downloads.delayed.list", principal.user_id)
        .await?;
    validate_page_bounds(q.page, q.page_size)?;
    let page = PageRequest {
        page: q.page,
        page_size: q.page_size,
    };
    let res = state
        .runtime
        .acquisition
        .list_pending_delayed_grabs(q.state, q.media_item_id, page)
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
    path = "/downloads/delayed/{id}/grab-now",
    tag = "Downloads",
    params(("id" = PendingDelayedGrabId, Path, description = "Delayed grab ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Delayed release grabbed immediately", body = TrackedDownloadResponse),
        (status = 400, description = "Invalid request", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 409, description = "Conflict", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn grab_delayed_now(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireQueueManage(principal): RequireQueueManage,
    Path(id): Path<i64>,
) -> Result<Json<TrackedDownloadResponse>, ApiError> {
    state
        .check_ops_rate_limit("downloads.delayed.grab_now", principal.user_id)
        .await?;
    let td = state
        .runtime
        .acquisition
        .grab_delayed_now(PendingDelayedGrabId::new(id))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "downloads.delayed_grabbed_now",
            None,
            &ctx,
            json!({
                "delayed_grab_id": id,
                "tracked_download_id": td.id.as_i64(),
            }),
        )
        .await;
    Ok(Json(td.into()))
}

#[utoipa::path(
    delete,
    path = "/downloads/delayed/{id}",
    tag = "Downloads",
    params(("id" = PendingDelayedGrabId, Path, description = "Delayed grab ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Delayed grab cancelled"),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn cancel_delayed_grab(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireQueueManage(principal): RequireQueueManage,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    state
        .check_interactive_rate_limit("downloads.delayed.cancel", principal.user_id)
        .await?;
    state
        .runtime
        .acquisition
        .cancel_delayed_grab(PendingDelayedGrabId::new(id))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "downloads.delayed_cancelled",
            None,
            &ctx,
            json!({ "delayed_grab_id": id }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(grab_release))
        .routes(routes!(list_delayed_grabs))
        .routes(routes!(grab_delayed_now))
        .routes(routes!(cancel_delayed_grab))
}
