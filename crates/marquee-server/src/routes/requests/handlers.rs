//! HTTP handlers for `/api/v1/requests/*` (create, list, options, summary, approve, decline, cancel, retry).
//!
//! Owns Axum request extraction, RBAC permission gating, and DTO mapping onto `RequestService`.
//! Does *not* own policy/quota admin routes (`policies`), invites (`invites`), or watchlists (`watchlist`).
//! Invariant: `GET` routes hit `ReadDb`-only service methods; mutations are protected by CSRF middleware.

use std::sync::Arc;

use axum::{
    Extension, Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde_json::json;

use marquee_core::{
    ApproveRequestInput, BulkRequestActionInput, CreateRequestInput, DeclineRequestInput,
    PageRequest, Paginated, RequestFilter, UpdateRequestInput,
};
use marquee_domain::{MediaRequestId, RequestSource};

use super::dto::{
    ApproveRequestBody, BulkRequestActionBody, BulkRequestActionResponse, CreateRequestBody,
    DeclineRequestBody, ListRequestsQuery, MediaRequestResponse, RequestOptionsQuery,
    RequestOptionsResponse, RequestSummaryResponse, RequesterOptionResponse, UpdateRequestBody,
    UserQuotaStatusResponse,
};
use super::{MAX_SEASONS_INPUT, RequireRequestAccess, require_request_access};
use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::{JsonObject, parse_optional_json_object};
use crate::middleware::{AuthUser, RequireRequestsManage, ServerState};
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
                q: q.q,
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
    RequireRequestAccess(principal): RequireRequestAccess,
    Query(q): Query<RequestOptionsQuery>,
) -> Result<Json<RequestOptionsResponse>, ApiError> {
    state
        .check_interactive_rate_limit("requests.options", principal.user_id)
        .await?;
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
    JsonObject(body): JsonObject<CreateRequestBody>,
) -> Result<(StatusCode, Json<MediaRequestResponse>), ApiError> {
    state
        .check_interactive_rate_limit("requests.create", principal.user_id)
        .await?;
    if body.seasons.len() > MAX_SEASONS_INPUT {
        return Err(ApiError::validation(
            "seasons",
            format!("seasons cannot exceed {MAX_SEASONS_INPUT} items"),
        ));
    }
    if body.also_request_prequel_tmdb_ids.len() > 10 {
        return Err(ApiError::validation(
            "also_request_prequel_tmdb_ids",
            "also_request_prequel_tmdb_ids cannot exceed 10 items",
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
                also_request_prequel_tmdb_ids: body.also_request_prequel_tmdb_ids,
                on_behalf_of_user_id: body.on_behalf_of_user_id,
            },
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "requests.created",
            Some("requests"),
            &ctx,
            json!({
                "request_id": created.id.as_i64(),
                "media_type": created.media_type.as_str(),
                "tmdb_id": created.tmdb_id,
                "quality_profile_id": created.quality_profile_id.as_i64(),
                "status": created.status.as_str(),
                "on_behalf_of_user_id": body.on_behalf_of_user_id.map(|u| u.to_string()),
            }),
        )
        .await;
    Ok((StatusCode::CREATED, Json(created.into())))
}

#[utoipa::path(
    get,
    path = "/requests/requesters",
    tag = "Requests",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Users available for request filtering and delegation", body = [RequesterOptionResponse]),
        (status = 403, description = "Missing requests.manage permission", body = ErrorEnvelope)
    )
)]
pub(super) async fn list_requesters(
    State(state): State<Arc<ServerState>>,
    RequireRequestsManage(principal): RequireRequestsManage,
) -> Result<Json<Vec<RequesterOptionResponse>>, ApiError> {
    let users = state.runtime.requests.list_requesters(&principal).await?;
    Ok(Json(users.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    put,
    path = "/requests/{id}",
    tag = "Requests",
    params(("id" = MediaRequestId, Path, description = "Request ID")),
    request_body = UpdateRequestBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Pending request updated", body = MediaRequestResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 409, description = "Invalid state or conflict", body = ErrorEnvelope),
        (status = 429, description = "Rolling request quota exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn update_request(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireRequestAccess(principal): RequireRequestAccess,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<UpdateRequestBody>,
) -> Result<Json<MediaRequestResponse>, ApiError> {
    state
        .check_interactive_rate_limit("requests.update", principal.user_id)
        .await?;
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
        .update_request(
            &principal,
            MediaRequestId::new(id),
            UpdateRequestInput {
                quality_profile_id: body.quality_profile_id,
                target_library_id: body.target_library_id,
                clear_target_library: body.clear_target_library,
                seasons: body.seasons,
                monitor_future_seasons: body.monitor_future_seasons,
                note: body.note,
                clear_note: body.clear_note,
            },
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "requests.updated",
            Some("requests"),
            &ctx,
            json!({
                "request_id": id,
                "quality_profile_id": updated.quality_profile_id.as_i64(),
                "target_library_id": updated.target_library_id.map(|l| l.as_i64()),
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    post,
    path = "/requests/bulk",
    tag = "Requests",
    request_body = BulkRequestActionBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Bulk moderation results", body = BulkRequestActionResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 403, description = "Missing requests.manage permission", body = ErrorEnvelope),
        (status = 404, description = "None of the specified requests were found", body = ErrorEnvelope)
    )
)]
pub(super) async fn bulk_request_action(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireRequestsManage(principal): RequireRequestsManage,
    JsonObject(body): JsonObject<BulkRequestActionBody>,
) -> Result<Json<BulkRequestActionResponse>, ApiError> {
    state
        .check_interactive_rate_limit("requests.bulk", principal.user_id)
        .await?;
    let action_dto = body.action;
    let res = state
        .runtime
        .requests
        .bulk_request_action(
            &principal,
            BulkRequestActionInput {
                action: action_dto.into(),
                request_ids: body.request_ids,
                decline_reason: body.decline_reason,
            },
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "requests.bulk_action",
            Some("requests"),
            &ctx,
            json!({
                "action": action_dto,
                "succeeded": res.succeeded,
                "failed": res.failed,
            }),
        )
        .await;
    Ok(Json(res.into()))
}

#[utoipa::path(
    post,
    path = "/requests/{id}/approve",
    tag = "Requests",
    params(("id" = MediaRequestId, Path, description = "Request ID")),
    request_body(content = Option<ApproveRequestBody>, description = "Optional approval overrides"),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Request approved and queued for fulfillment", body = MediaRequestResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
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
    raw_body: Bytes,
) -> Result<Json<MediaRequestResponse>, ApiError> {
    state
        .check_interactive_rate_limit("requests.approve", principal.user_id)
        .await?;
    let body: ApproveRequestBody = parse_optional_json_object(&raw_body)?;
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
    let override_profile = body.quality_profile_id.map(|p| p.as_i64());
    let override_library = body.target_library_id.map(|l| l.as_i64());
    let override_seasons = body.seasons.clone();
    let override_monitor_future = body.monitor_future_seasons;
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
            Some("requests"),
            &ctx,
            json!({
                "request_id": id,
                "status": updated.status.as_str(),
                "quality_profile_id": override_profile,
                "target_library_id": override_library,
                "seasons": override_seasons,
                "monitor_future_seasons": override_monitor_future,
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    post,
    path = "/requests/{id}/decline",
    tag = "Requests",
    params(("id" = MediaRequestId, Path, description = "Request ID")),
    request_body(content = Option<DeclineRequestBody>, description = "Optional decline reason"),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Request declined", body = MediaRequestResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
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
    raw_body: Bytes,
) -> Result<Json<MediaRequestResponse>, ApiError> {
    let body: DeclineRequestBody = parse_optional_json_object(&raw_body)?;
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
            Some("requests"),
            &ctx,
            json!({
                "request_id": id,
                "reason": updated.decline_reason,
            }),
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
    RequireRequestsManage(principal): RequireRequestsManage,
    Path(id): Path<i64>,
) -> Result<Json<MediaRequestResponse>, ApiError> {
    state
        .check_interactive_rate_limit("requests.retry", principal.user_id)
        .await?;
    let updated = state
        .runtime
        .requests
        .retry_request(&principal, MediaRequestId::new(id))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "requests.retried",
            Some("requests"),
            &ctx,
            json!({
                "request_id": id,
                "status": updated.status.as_str(),
            }),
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
    RequireRequestAccess(principal): RequireRequestAccess,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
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
            Some("requests"),
            &ctx,
            json!({ "request_id": id }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}
