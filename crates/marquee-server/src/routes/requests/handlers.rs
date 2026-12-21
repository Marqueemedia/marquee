//! HTTP handlers for `/api/v1/requests/*` (create, list, options, summary, approve, decline, cancel, retry).
//!
//! Owns Axum request extraction, RBAC permission gating, and DTO mapping onto `RequestService`.
//! Does *not* own policy/quota admin routes (`policies`), invites (`invites`), or watchlists (`watchlist`).
//! Invariant: `GET` routes hit `ReadDb`-only service methods; mutations are protected by CSRF middleware.

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde_json::json;

use marquee_core::{
    ApproveRequestInput, CreateRequestInput, DeclineRequestInput, PageRequest, Paginated,
    RequestFilter,
};
use marquee_domain::{MediaRequestId, RequestSource};

use super::dto::{
    ApproveRequestBody, CreateRequestBody, DeclineRequestBody, ListRequestsQuery,
    MediaRequestResponse, RequestOptionsQuery, RequestOptionsResponse, RequestSummaryResponse,
    UserQuotaStatusResponse,
};
use super::{RequireRequestAccess};
use super::{MAX_SEASONS_INPUT, require_request_access};
use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{AuthUser, ServerState};
use crate::middleware::{RequireRequestsManage};
use crate::proxy::RequestContext;

#[utoipa::path(
    get,
    path = "/requests",
    tag = "Requests",
    params(ListRequestsQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Paginated media requests", body = Paginated<MediaRequestResponse>),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
pub(super) async fn list_requests(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(q): Query<ListRequestsQuery>,
) -> Result<Json<Paginated<MediaRequestResponse>>, ApiError> {
    require_request_access(&principal)?;
    let res = state
        .runtime
        .requests
        .list_requests(
            &principal,
            RequestFilter {
                status: q.status,
                media_type: q.media_type,
                user_id: q.user_id,
                mine: q.mine,
                tmdb_id: q.tmdb_id,
            },
            PageRequest {
                page: q.page,
                page_size: q.page_size,
            },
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
    path = "/requests/summary",
    tag = "Requests",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Request status counts for badges and dashboard", body = RequestSummaryResponse),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
pub(super) async fn get_requests_summary(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<RequestSummaryResponse>, ApiError> {
    require_request_access(&principal)?;
    let (scope, mine) = state.runtime.requests.summary_with_mine(&principal).await?;
    Ok(Json(RequestSummaryResponse::from_summaries(scope, mine)))
}

#[utoipa::path(
    get,
    path = "/requests/quota",
    tag = "Requests",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Current user's live rolling-window request quota", body = UserQuotaStatusResponse),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
pub(super) async fn get_my_quota(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<UserQuotaStatusResponse>, ApiError> {
    require_request_access(&principal)?;
    let quota = state.runtime.requests.get_user_quota(&principal).await?;
    Ok(Json(quota.into()))
}

#[utoipa::path(
    get,
    path = "/requests/options",
    tag = "Requests",
    params(RequestOptionsQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Requestable quality profiles, availability, seasons, and quota for a TMDB item", body = RequestOptionsResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
pub(super) async fn get_request_options(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(q): Query<RequestOptionsQuery>,
) -> Result<Json<RequestOptionsResponse>, ApiError> {
    require_request_access(&principal)?;
    let opts = state
        .runtime
        .requests
        .get_request_options(&principal, q.media_type, q.tmdb_id)
        .await?;
    Ok(Json(opts.into()))
}

#[utoipa::path(
    get,
    path = "/requests/{id}",
    tag = "Requests",
    params(("id" = MediaRequestId, Path, description = "Request ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Request details", body = MediaRequestResponse),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
pub(super) async fn get_request(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<MediaRequestResponse>, ApiError> {
    require_request_access(&principal)?;
    let view = state
        .runtime
        .requests
        .get_request(&principal, MediaRequestId::new(id))
        .await?;
    Ok(Json(view.into()))
}

#[utoipa::path(
    post,
    path = "/requests",
    tag = "Requests",
    request_body = CreateRequestBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Request created", body = MediaRequestResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 403, description = "Forbidden or profile not granted", body = ErrorEnvelope),
        (status = 409, description = "Already available or duplicate active request", body = ErrorEnvelope),
        (status = 429, description = "Rolling request quota exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn create_request(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireRequestAccess(principal): RequireRequestAccess,
    Json(body): Json<CreateRequestBody>,
) -> Result<(StatusCode, Json<MediaRequestResponse>), ApiError> {
    require_request_access(&principal)?;
    if body.seasons.len() > MAX_SEASONS_INPUT {
        return Err(ApiError::validation(
            "seasons",
            format!("seasons cannot exceed {MAX_SEASONS_INPUT} items"),
        ));
    }
    let created = state
        .runtime
        .requests
        .create_request(
            &principal,
            CreateRequestInput {
                media_type: body.media_type,
                tmdb_id: body.tmdb_id,
                tvdb_id: body.tvdb_id,
                imdb_id: body.imdb_id,
                title: body.title,
                year: body.year,
                poster_url: body.poster_url,
                quality_profile_id: body.quality_profile_id,
                target_library_id: body.target_library_id,
                seasons: body.seasons,
                all_seasons: body.all_seasons,
                monitor_future_seasons: body.monitor_future_seasons,
                note: body.note,
                source: RequestSource::Manual,
            },
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "requests.created",
            Some(&created.id.as_i64().to_string()),
            &ctx,
            json!({
                "media_type": created.media_type.as_str(),
                "tmdb_id": created.tmdb_id,
                "quality_profile_id": created.quality_profile_id.as_i64(),
                "status": created.status.as_str(),
            }),
        )
        .await;
    Ok((StatusCode::CREATED, Json(created.into())))
}

#[utoipa::path(
    post,
    path = "/requests/{id}/approve",
    tag = "Requests",
    params(("id" = MediaRequestId, Path, description = "Request ID")),
    request_body = ApproveRequestBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Request approved and queued for fulfillment", body = MediaRequestResponse),
        (status = 403, description = "Missing requests.manage permission", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 409, description = "Invalid request state", body = ErrorEnvelope)
    )
)]
pub(super) async fn approve_request(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireRequestsManage(principal): RequireRequestsManage,
    Path(id): Path<i64>,
    body: Option<Json<ApproveRequestBody>>,
) -> Result<Json<MediaRequestResponse>, ApiError> {
    principal.require_permission("requests.manage")?;
    let body = body.map(|Json(b)| b).unwrap_or_default();
    if body
        .seasons
        .as_ref()
        .is_some_and(|s| s.len() > MAX_SEASONS_INPUT)
    {
        return Err(ApiError::validation(
            "seasons",
            format!("seasons cannot exceed {MAX_SEASONS_INPUT} items"),
        ));
    }
    let updated = state
        .runtime
        .requests
        .approve_request(
            &principal,
            MediaRequestId::new(id),
            ApproveRequestInput {
                quality_profile_id: body.quality_profile_id,
                target_library_id: body.target_library_id,
                seasons: body.seasons,
                monitor_future_seasons: body.monitor_future_seasons,
            },
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "requests.approved",
            Some(&id.to_string()),
            &ctx,
            json!({ "status": updated.status.as_str() }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    post,
    path = "/requests/{id}/decline",
    tag = "Requests",
    params(("id" = MediaRequestId, Path, description = "Request ID")),
    request_body = DeclineRequestBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Request declined", body = MediaRequestResponse),
        (status = 403, description = "Missing requests.manage permission", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 409, description = "Invalid request state", body = ErrorEnvelope)
    )
)]
pub(super) async fn decline_request(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireRequestsManage(principal): RequireRequestsManage,
    Path(id): Path<i64>,
    body: Option<Json<DeclineRequestBody>>,
) -> Result<Json<MediaRequestResponse>, ApiError> {
    principal.require_permission("requests.manage")?;
    let body = body.map(|Json(b)| b).unwrap_or_default();
    let updated = state
        .runtime
        .requests
        .decline_request(
            &principal,
            MediaRequestId::new(id),
            DeclineRequestInput {
                reason: body.reason,
            },
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "requests.declined",
            Some(&id.to_string()),
            &ctx,
            json!({ "reason": updated.decline_reason }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    post,
    path = "/requests/{id}/retry",
    tag = "Requests",
    params(("id" = MediaRequestId, Path, description = "Request ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Request fulfillment retried", body = MediaRequestResponse),
        (status = 403, description = "Missing requests.manage permission", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 409, description = "Invalid request state", body = ErrorEnvelope)
    )
)]
pub(super) async fn retry_request(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<MediaRequestResponse>, ApiError> {
    principal.require_permission("requests.manage")?;
    let updated = state
        .runtime
        .requests
        .retry_request(&principal, MediaRequestId::new(id))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "requests.retried",
            Some(&id.to_string()),
            &ctx,
            json!({ "status": updated.status.as_str() }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    delete,
    path = "/requests/{id}",
    tag = "Requests",
    params(("id" = MediaRequestId, Path, description = "Request ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Request cancelled or deleted"),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 409, description = "Only pending requests can be cancelled by requester", body = ErrorEnvelope)
    )
)]
pub(super) async fn delete_or_cancel_request(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    require_request_access(&principal)?;
    state
        .runtime
        .requests
        .cancel_or_delete_request(&principal, MediaRequestId::new(id))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            if principal.has_permission("requests.manage") {
                "requests.deleted"
            } else {
                "requests.cancelled"
            },
            Some(&id.to_string()),
            &ctx,
            json!({}),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}
