//! HTTP handlers for user watchlist CRUD and manual Plex/MDBList watchlist sync triggers.
//!
//! Owns `/api/v1/watchlist/*` routes delegating to `WatchlistService` and enqueueing sync jobs
//! (`202 Accepted`). Does *not* own account linking (`account_links`) or sync logic (`marquee-core`).
//! Invariant: scoped strictly to the authenticated principal's `UserId`.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde_json::json;

use marquee_core::{
    AddWatchlistItemInput, EnqueueJobRequest, JOB_PLEX_WATCHLIST_SYNC, PageRequest, Paginated,
};
use marquee_domain::{MediaType, QueueClass};

use super::dto::{AddWatchlistItemBody, WatchlistItemResponse};
use super::{RequireWatchlistWriteAccess, require_watchlist_access};
use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{AuthUser, ServerState};
use crate::routes::jobs::AsyncJobAcceptedResponse;

#[utoipa::path(
    get,
    path = "/watchlist",
    tag = "Watchlist",
    params(PageRequest),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Paginated user watchlist hydrated with library and request status", body = Paginated<WatchlistItemResponse>),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
pub(super) async fn list_watchlist(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(page): Query<PageRequest>,
) -> Result<Json<Paginated<WatchlistItemResponse>>, ApiError> {
    require_watchlist_access(&principal)?;
    let res = state
        .runtime
        .watchlist
        .list_watchlist(principal.user_id, page)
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
    path = "/watchlist",
    tag = "Watchlist",
    request_body = AddWatchlistItemBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Item added to user watchlist", body = WatchlistItemResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
pub(super) async fn add_watchlist_item(
    State(state): State<Arc<ServerState>>,
    RequireWatchlistWriteAccess(principal): RequireWatchlistWriteAccess,
    JsonObject(body): JsonObject<AddWatchlistItemBody>,
) -> Result<(StatusCode, Json<WatchlistItemResponse>), ApiError> {
    state
        .check_interactive_rate_limit("watchlist.add", principal.user_id)
        .await?;
    let item = state
        .runtime
        .watchlist
        .add_local(
            principal.user_id,
            AddWatchlistItemInput {
                media_type: body.media_type,
                tmdb_id: body.tmdb_id,
                tvdb_id: body.tvdb_id,
                imdb_id: body.imdb_id,
                title: body.title,
                year: body.year,
                poster_url: body.poster_url,
            },
        )
        .await?;
    Ok((StatusCode::CREATED, Json(item.into())))
}

#[utoipa::path(
    delete,
    path = "/watchlist/{media_type}/{tmdb_id}",
    tag = "Watchlist",
    params(
        ("media_type" = MediaType, Path, description = "Media type (movie, series, anime)"),
        ("tmdb_id" = i32, Path, description = "TMDB identifier")
    ),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Local watchlist bookmark removed"),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
pub(super) async fn remove_watchlist_item(
    State(state): State<Arc<ServerState>>,
    RequireWatchlistWriteAccess(principal): RequireWatchlistWriteAccess,
    Path((media_type, tmdb_id)): Path<(MediaType, i32)>,
) -> Result<StatusCode, ApiError> {
    state
        .runtime
        .watchlist
        .remove_local(principal.user_id, media_type, tmdb_id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/watchlist/sync",
    tag = "Watchlist",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 202, description = "Plex Watchlist sync job queued", body = AsyncJobAcceptedResponse),
        (status = 400, description = "Plex account not linked", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
pub(super) async fn trigger_watchlist_sync(
    State(state): State<Arc<ServerState>>,
    RequireWatchlistWriteAccess(principal): RequireWatchlistWriteAccess,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    state
        .check_ops_rate_limit("watchlist.sync", principal.user_id)
        .await?;
    let link = state
        .runtime
        .external_auth
        .get_user_plex_link_status(principal.user_id)
        .await?;
    if !link.has_token {
        return Err(ApiError::BadRequest(
            "Link your Plex account in Profile before syncing your Plex Watchlist.".to_string(),
        ));
    }
    let queued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_PLEX_WATCHLIST_SYNC.to_string(),
            queue_class: QueueClass::ExternalApi,
            dedup_key: Some(format!("plex_watchlist_sync:user:{}", principal.user_id)),
            priority: 5,
            payload: json!({ "user_id": principal.user_id.to_string() }),
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    Ok((StatusCode::ACCEPTED, Json(queued.into())))
}
