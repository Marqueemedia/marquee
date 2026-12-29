//! HTTP handlers for self-service Plex, MDBList, and Trakt account linking (`/api/v1/account/*`).
//!
//! Owns Plex OAuth link PIN start/poll/unlink, MDBList API-key link/toggle/sync/unlink, and Trakt
//! OAuth Device Flow link/toggle/sync/unlink routes delegating to `ExternalAuthService` and
//! `WatchlistService`. Does *not* own login auth flows.
//! Invariant: strictly scoped to the authenticated interactive `SessionUser`; never echoes
//! decrypted tokens or API keys; records audit entries on Trakt link/preference/unlink mutations.

use std::sync::Arc;

use axum::{Extension, Json, extract::State, http::StatusCode};
use secrecy::ExposeSecret;
use serde_json::json;

use marquee_core::{EnqueueJobRequest, JOB_MDBLIST_WATCHLIST_SYNC, JOB_TRAKT_WATCHLIST_SYNC};
use marquee_domain::QueueClass;

use super::dto::{
    MdbListAccountLinkStatusResponse, PlexAccountLinkPollResponseDto,
    PlexAccountLinkStatusResponse, PlexLinkPinResponse, PlexLinkPollBody,
    TraktAccountLinkStatusResponse, TraktDeviceLinkPollBody, TraktDeviceLinkPollResponse,
    TraktDeviceLinkStartResponse, UpdateAccountMdbListBody, UpdateAccountTraktBody,
};
use super::SessionWatchlistWriteAccess;
use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{ServerState, SessionUser};
use crate::proxy::RequestContext;
use crate::routes::jobs::AsyncJobAcceptedResponse;

#[utoipa::path(
    get,
    path = "/account/plex",
    tag = "Account",
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Current user's Plex account and watchlist link status", body = PlexAccountLinkStatusResponse),
        (status = 403, description = "Interactive session required", body = ErrorEnvelope)
    )
)]
pub(super) async fn get_account_plex_status(
    State(state): State<Arc<ServerState>>,
    SessionUser(principal): SessionUser,
) -> Result<Json<PlexAccountLinkStatusResponse>, ApiError> {
    let status = state
        .runtime
        .external_auth
        .get_user_plex_link_status(principal.user_id)
        .await?;
    Ok(Json(status.into()))
}

#[utoipa::path(
    post,
    path = "/account/plex/start",
    tag = "Account",
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Plex PIN created for account linking", body = PlexLinkPinResponse),
        (status = 403, description = "Interactive session required", body = ErrorEnvelope),
        (status = 502, description = "Plex API error", body = ErrorEnvelope)
    )
)]
pub(super) async fn start_account_plex_link(
    State(state): State<Arc<ServerState>>,
    SessionUser(principal): SessionUser,
) -> Result<Json<PlexLinkPinResponse>, ApiError> {
    state
        .check_ops_rate_limit("account.plex_start", principal.user_id)
        .await?;
    let pin = state
        .runtime
        .external_auth
        .plex_link_start(principal.user_id)
        .await?;
    Ok(Json(pin.into()))
}

#[utoipa::path(
    post,
    path = "/account/plex/poll",
    tag = "Account",
    request_body = PlexLinkPollBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Plex account link poll result", body = PlexAccountLinkPollResponseDto),
        (status = 400, description = "Invalid PIN", body = ErrorEnvelope),
        (status = 401, description = "PIN unknown or expired", body = ErrorEnvelope),
        (status = 403, description = "Interactive session required or PIN belongs to another user", body = ErrorEnvelope),
        (status = 409, description = "Plex account already linked to another user", body = ErrorEnvelope)
    )
)]
pub(super) async fn poll_account_plex_link(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionUser(principal): SessionUser,
    JsonObject(body): JsonObject<PlexLinkPollBody>,
) -> Result<Json<PlexAccountLinkPollResponseDto>, ApiError> {
    state
        .check_interactive_rate_limit("account.plex_poll", principal.user_id)
        .await?;
    if body.pin_id <= 0 {
        return Err(ApiError::BadRequest("Invalid Plex pin_id".to_string()));
    }
    let res = state
        .runtime
        .external_auth
        .plex_link_poll(principal.user_id, body.pin_id, ctx.audit_context())
        .await?;
    Ok(Json(res.into()))
}

#[utoipa::path(
    delete,
    path = "/account/plex",
    tag = "Account",
    security(("CookieAuth" = [])),
    responses(
        (status = 204, description = "Plex account unlinked / watchlist token cleared"),
        (status = 403, description = "Interactive session required", body = ErrorEnvelope)
    )
)]
pub(super) async fn unlink_account_plex(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionUser(principal): SessionUser,
) -> Result<StatusCode, ApiError> {
    // WatchlistIdentityLifecycleHook already publishes DomainEvent::WatchlistUpdated on commit.
    let _ = state
        .runtime
        .external_auth
        .unlink_plex_account(principal.user_id, ctx.audit_context())
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    get,
    path = "/account/mdblist",
    tag = "Account",
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Current user MDBList watchlist link status", body = MdbListAccountLinkStatusResponse),
        (status = 403, description = "Requires interactive session and watchlist/request permission", body = ErrorEnvelope)
    )
)]
pub(super) async fn get_account_mdblist_status(
    State(state): State<Arc<ServerState>>,
    SessionWatchlistWriteAccess(principal): SessionWatchlistWriteAccess,
) -> Result<Json<MdbListAccountLinkStatusResponse>, ApiError> {
    let status = state
        .runtime
        .watchlist
        .get_mdblist_link_status(principal.user_id)
        .await?;
    Ok(Json(status.into()))
}

#[utoipa::path(
    put,
    path = "/account/mdblist",
    tag = "Account",
    request_body = UpdateAccountMdbListBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "MDBList account linked or updated", body = MdbListAccountLinkStatusResponse),
        (status = 400, description = "Invalid API key or request", body = ErrorEnvelope),
        (status = 403, description = "Requires interactive session and watchlist/request permission", body = ErrorEnvelope),
        (status = 409, description = "MDBList account is already linked to another user", body = ErrorEnvelope),
        (status = 429, description = "Rate limited", body = ErrorEnvelope)
    )
)]
pub(super) async fn put_account_mdblist(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionWatchlistWriteAccess(principal): SessionWatchlistWriteAccess,
    JsonObject(body): JsonObject<UpdateAccountMdbListBody>,
) -> Result<Json<MdbListAccountLinkStatusResponse>, ApiError> {
    let has_key = body
        .api_key
        .as_ref()
        .is_some_and(|s| !s.expose_secret().trim().is_empty());
    let (status, event_type) = if let Some(key) = body.api_key.as_ref().filter(|_| has_key) {
        state
            .check_ops_rate_limit("account.mdblist_link", principal.user_id)
            .await?;
        let st = state
            .runtime
            .watchlist
            .link_mdblist_account(principal.user_id, key, body.auto_request_enabled)
            .await?;
        (st, "account.mdblist_linked")
    } else if let Some(auto_req) = body.auto_request_enabled {
        let st = state
            .runtime
            .watchlist
            .update_mdblist_auto_request(principal.user_id, auto_req)
            .await?;
        (st, "account.mdblist_updated")
    } else {
        return Err(ApiError::BadRequest(
            "Provide api_key or auto_request_enabled".to_string(),
        ));
    };
    state
        .record_audit(
            Some(principal.user_id),
            event_type,
            Some("mdblist"),
            &ctx,
            json!({
                "username": status.username,
                "auto_request_enabled": status.auto_request_enabled,
            }),
        )
        .await;
    Ok(Json(status.into()))
}

#[utoipa::path(
    delete,
    path = "/account/mdblist",
    tag = "Account",
    security(("CookieAuth" = [])),
    responses(
        (status = 204, description = "MDBList account unlinked and synced watchlist cleared"),
        (status = 403, description = "Requires interactive session and watchlist/request permission", body = ErrorEnvelope)
    )
)]
pub(super) async fn unlink_account_mdblist(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionWatchlistWriteAccess(principal): SessionWatchlistWriteAccess,
) -> Result<StatusCode, ApiError> {
    state
        .runtime
        .watchlist
        .unlink_mdblist_account(principal.user_id)
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "account.mdblist_unlinked",
            Some("mdblist"),
            &ctx,
            json!({}),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/account/mdblist/sync",
    tag = "Account",
    security(("CookieAuth" = [])),
    responses(
        (status = 202, description = "Personal MDBList watchlist sync job queued", body = AsyncJobAcceptedResponse),
        (status = 400, description = "MDBList account not linked", body = ErrorEnvelope),
        (status = 403, description = "Requires interactive session and watchlist/request permission", body = ErrorEnvelope),
        (status = 429, description = "Rate limited", body = ErrorEnvelope)
    )
)]
pub(super) async fn trigger_account_mdblist_sync(
    State(state): State<Arc<ServerState>>,
    SessionWatchlistWriteAccess(principal): SessionWatchlistWriteAccess,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    state
        .check_ops_rate_limit("account.mdblist_sync", principal.user_id)
        .await?;
    let link = state
        .runtime
        .watchlist
        .get_mdblist_link_status(principal.user_id)
        .await?;
    if !link.linked {
        return Err(ApiError::BadRequest(
            "Link your MDBList API key in Profile before syncing your MDBList Watchlist."
                .to_string(),
        ));
    }
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_MDBLIST_WATCHLIST_SYNC.to_string(),
            queue_class: QueueClass::ExternalApi,
            dedup_key: Some(format!("mdblist_watchlist_sync:{}", principal.user_id)),
            priority: 5,
            payload: json!({ "user_id": principal.user_id.to_string() }),
            max_attempts: 2,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

#[utoipa::path(
    get,
    path = "/account/trakt",
    tag = "Account",
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Current user Trakt watchlist link status", body = TraktAccountLinkStatusResponse),
        (status = 403, description = "Requires interactive session and watchlist/request permission", body = ErrorEnvelope)
    )
)]
pub(super) async fn get_account_trakt_status(
    State(state): State<Arc<ServerState>>,
    SessionWatchlistWriteAccess(principal): SessionWatchlistWriteAccess,
) -> Result<Json<TraktAccountLinkStatusResponse>, ApiError> {
    let status = state
        .runtime
        .watchlist
        .get_trakt_link_status(principal.user_id)
        .await?;
    Ok(Json(status.into()))
}

#[utoipa::path(
    post,
    path = "/account/trakt/start",
    tag = "Account",
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Trakt OAuth Device Code created for account linking", body = TraktDeviceLinkStartResponse),
        (status = 400, description = "Trakt app credentials not configured", body = ErrorEnvelope),
        (status = 403, description = "Requires interactive session and watchlist/request permission", body = ErrorEnvelope),
        (status = 429, description = "Rate limited", body = ErrorEnvelope)
    )
)]
pub(super) async fn start_account_trakt_link(
    State(state): State<Arc<ServerState>>,
    SessionWatchlistWriteAccess(principal): SessionWatchlistWriteAccess,
) -> Result<Json<TraktDeviceLinkStartResponse>, ApiError> {
    state
        .check_ops_rate_limit("account.trakt_start", principal.user_id)
        .await?;
    let started = state
        .runtime
        .watchlist
        .start_trakt_device_link(principal.user_id)
        .await?;
    Ok(Json(started.into()))
}

#[utoipa::path(
    post,
    path = "/account/trakt/poll",
    tag = "Account",
    request_body = TraktDeviceLinkPollBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Trakt Device Code poll outcome", body = TraktDeviceLinkPollResponse),
        (status = 400, description = "Invalid poll_id", body = ErrorEnvelope),
        (status = 403, description = "Requires interactive session or poll_id belongs to another user", body = ErrorEnvelope),
        (status = 409, description = "Trakt account already linked to another user", body = ErrorEnvelope),
        (status = 429, description = "Rate limited", body = ErrorEnvelope)
    )
)]
pub(super) async fn poll_account_trakt_link(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionWatchlistWriteAccess(principal): SessionWatchlistWriteAccess,
    JsonObject(body): JsonObject<TraktDeviceLinkPollBody>,
) -> Result<Json<TraktDeviceLinkPollResponse>, ApiError> {
    state
        .check_interactive_rate_limit("account.trakt_poll", principal.user_id)
        .await?;
    let poll_id = body.poll_id.trim();
    if poll_id.is_empty() || poll_id.len() > 128 || poll_id.chars().any(char::is_control) {
        return Err(ApiError::validation(
            "poll_id",
            "poll_id must be 1-128 characters without control characters",
        ));
    }
    let res = state
        .runtime
        .watchlist
        .poll_trakt_device_link(principal.user_id, poll_id)
        .await?;
    if res.status == "linked" {
        state
            .record_audit(
                Some(principal.user_id),
                "account.trakt_linked",
                Some("trakt"),
                &ctx,
                json!({
                    "username": res.link.as_ref().and_then(|l| l.username.clone()),
                }),
            )
            .await;
    }
    Ok(Json(res.into()))
}

#[utoipa::path(
    put,
    path = "/account/trakt",
    tag = "Account",
    request_body = UpdateAccountTraktBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Trakt watchlist auto-request preference updated", body = TraktAccountLinkStatusResponse),
        (status = 403, description = "Requires interactive session and watchlist/request permission", body = ErrorEnvelope),
        (status = 404, description = "Trakt account not linked", body = ErrorEnvelope)
    )
)]
pub(super) async fn put_account_trakt(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionWatchlistWriteAccess(principal): SessionWatchlistWriteAccess,
    JsonObject(body): JsonObject<UpdateAccountTraktBody>,
) -> Result<Json<TraktAccountLinkStatusResponse>, ApiError> {
    let status = state
        .runtime
        .watchlist
        .update_trakt_auto_request(principal.user_id, body.auto_request_enabled)
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "account.trakt_updated",
            Some("trakt"),
            &ctx,
            json!({ "auto_request_enabled": body.auto_request_enabled }),
        )
        .await;
    Ok(Json(status.into()))
}

#[utoipa::path(
    delete,
    path = "/account/trakt",
    tag = "Account",
    security(("CookieAuth" = [])),
    responses(
        (status = 204, description = "Trakt account unlinked and synced watchlist cleared"),
        (status = 403, description = "Requires interactive session and watchlist/request permission", body = ErrorEnvelope)
    )
)]
pub(super) async fn unlink_account_trakt(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionWatchlistWriteAccess(principal): SessionWatchlistWriteAccess,
) -> Result<StatusCode, ApiError> {
    state
        .runtime
        .watchlist
        .unlink_trakt_account(principal.user_id)
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "account.trakt_unlinked",
            Some("trakt"),
            &ctx,
            json!({}),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/account/trakt/sync",
    tag = "Account",
    security(("CookieAuth" = [])),
    responses(
        (status = 202, description = "Personal Trakt watchlist sync job queued", body = AsyncJobAcceptedResponse),
        (status = 400, description = "Trakt account not linked", body = ErrorEnvelope),
        (status = 403, description = "Requires interactive session and watchlist/request permission", body = ErrorEnvelope),
        (status = 429, description = "Rate limited", body = ErrorEnvelope)
    )
)]
pub(super) async fn trigger_account_trakt_sync(
    State(state): State<Arc<ServerState>>,
    SessionWatchlistWriteAccess(principal): SessionWatchlistWriteAccess,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    state
        .check_ops_rate_limit("account.trakt_sync", principal.user_id)
        .await?;
    let link = state
        .runtime
        .watchlist
        .get_trakt_link_status(principal.user_id)
        .await?;
    if !link.linked {
        return Err(ApiError::BadRequest(
            "Link your Trakt account in Profile before syncing your Trakt Watchlist.".to_string(),
        ));
    }
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_TRAKT_WATCHLIST_SYNC.to_string(),
            queue_class: QueueClass::ExternalApi,
            dedup_key: Some(format!("trakt_watchlist_sync:{}", principal.user_id)),
            priority: 5,
            payload: json!({ "user_id": principal.user_id.to_string(), "force": true }),
            max_attempts: 2,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}
