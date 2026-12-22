//! Admin HTTP handlers for request settings, role defaults, user policy overrides, and Plex bulk import.
//!
//! Owns `/api/v1/requests/settings`, `/api/v1/requests/roles/*`, `/api/v1/requests/users/*`,
//! and Plex discovery/grant endpoints. Does *not* own requester-facing request CRUD (`handlers`).
//! Invariant: requires `requests.manage` (and `users.manage` where creating/modifying users).

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, State},
};
use serde_json::json;

use marquee_core::{
    UpdateRequestSettingsInput, UpdateRoleRequestPolicyInput, UpdateUserRequestPolicyInput,
    UpdateUserRequestPreferencesInput, UpdateWatchlistSettingsInput,
};
use marquee_domain::{RoleId, UserId};

use super::dto::{
    RequestSettingsResponse, RoleRequestPolicyResponse, UpdateRequestSettingsBody,
    UpdateRoleRequestPolicyBody, UpdateUserRequestPolicyBody, UpdateUserRequestPreferencesBody,
    UserRequestPolicyResponse, UserRequestPreferencesResponse,
};
use super::{RequireRequestAccess, SessionRequestPolicyAccess};
use crate::extractors::JsonObject;
use super::{
    MAX_POLICY_GRANTS_INPUT, require_request_access, require_request_policy_access,
    require_request_settings_access,
};
use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{AuthUser, RequireSystemSettings, ServerState};
use crate::proxy::RequestContext;

#[utoipa::path(
    get,
    path = "/settings/requests",
    tag = "Settings",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Global requests & watchlist settings", body = RequestSettingsResponse),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
pub(super) async fn get_request_settings(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<RequestSettingsResponse>, ApiError> {
    require_request_settings_access(&principal)?;
    let req_cfg = state.runtime.requests.get_settings().await?;
    let wl_cfg = state.runtime.watchlist.get_settings().await?;
    Ok(Json(RequestSettingsResponse::from_parts(req_cfg, wl_cfg)))
}

#[utoipa::path(
    put,
    path = "/settings/requests",
    tag = "Settings",
    request_body = UpdateRequestSettingsBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Updated global requests & watchlist settings", body = RequestSettingsResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
pub(super) async fn update_request_settings(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    JsonObject(body): JsonObject<UpdateRequestSettingsBody>,
) -> Result<Json<RequestSettingsResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let interval_i32 = match body.plex_watchlist_sync_interval_secs {
        Some(v) => {
            if !(300..=86_400).contains(&v) {
                return Err(ApiError::validation(
                    "plex_watchlist_sync_interval_secs",
                    "plex_watchlist_sync_interval_secs must be between 300 and 86400",
                ));
            }
            Some(v as i32)
        }
        None => None,
    };
    let updated = state
        .runtime
        .requests
        .update_settings(UpdateRequestSettingsInput {
            enabled: body.enabled,
            movie_limit: body.movie_limit,
            movie_window_days: body.movie_window_days,
            tv_limit: body.tv_limit,
            tv_window_days: body.tv_window_days,
            tv_quota_mode: body.tv_quota_mode,
            allow_requester_note: body.allow_requester_note,
            auto_search_on_approve: body.auto_search_on_approve,
        })
        .await?;
    let updated_wl = if body.plex_watchlist_sync_enabled.is_some() || interval_i32.is_some() {
        state
            .runtime
            .watchlist
            .update_settings(UpdateWatchlistSettingsInput {
                plex_watchlist_sync_enabled: body.plex_watchlist_sync_enabled,
                plex_watchlist_sync_interval_secs: interval_i32,
            })
            .await?
    } else {
        state.runtime.watchlist.get_settings().await?
    };
    state
        .record_audit(
            Some(principal.user_id),
            "settings.requests_updated",
            None,
            &ctx,
            json!({
                "enabled": updated.enabled,
                "movie_limit": updated.movie_limit,
                "tv_limit": updated.tv_limit,
                "tv_quota_mode": updated.tv_quota_mode.as_str(),
            }),
        )
        .await;
    Ok(Json(RequestSettingsResponse::from_parts(
        updated,
        updated_wl,
    )))
}

#[utoipa::path(
    get,
    path = "/iam/roles/request-policies",
    tag = "IAM",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "All roles with their request profile grants and quota defaults", body = [RoleRequestPolicyResponse]),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
pub(super) async fn list_role_request_policies(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<Vec<RoleRequestPolicyResponse>>, ApiError> {
    require_request_policy_access(&principal)?;
    let policies = state.runtime.requests.list_role_policies().await?;
    Ok(Json(policies.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    get,
    path = "/iam/roles/{id}/request-policy",
    tag = "IAM",
    params(("id" = RoleId, Path, description = "Role ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Role request policy", body = RoleRequestPolicyResponse),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Role not found", body = ErrorEnvelope)
    )
)]
pub(super) async fn get_role_request_policy(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<RoleRequestPolicyResponse>, ApiError> {
    require_request_policy_access(&principal)?;
    let policy = state
        .runtime
        .requests
        .get_role_policy(RoleId::new(id))
        .await?;
    Ok(Json(policy.into()))
}

#[utoipa::path(
    put,
    path = "/iam/roles/{id}/request-policy",
    tag = "IAM",
    params(("id" = RoleId, Path, description = "Role ID")),
    request_body = UpdateRoleRequestPolicyBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Updated role request policy", body = RoleRequestPolicyResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Role not found", body = ErrorEnvelope)
    )
)]
pub(super) async fn put_role_request_policy(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionRequestPolicyAccess(principal): SessionRequestPolicyAccess,
    Path(id): Path<i64>,
    Json(body): Json<UpdateRoleRequestPolicyBody>,
) -> Result<Json<RoleRequestPolicyResponse>, ApiError> {
    require_request_policy_access(&principal)?;
    if body.profile_grants.len() > MAX_POLICY_GRANTS_INPUT {
        return Err(ApiError::validation(
            "profile_grants",
            format!("profile_grants cannot exceed {MAX_POLICY_GRANTS_INPUT} items"),
        ));
    }
    let updated = state
        .runtime
        .requests
        .put_role_policy_for_actor(
            &principal,
            RoleId::new(id),
            UpdateRoleRequestPolicyInput {
                profile_grants: body.profile_grants,
                quota: body.quota,
            },
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "requests.role_policy_updated",
            Some("requests"),
            &ctx,
            json!({
                "role_id": id,
                "role_name": updated.role_name,
                "grants_count": updated.profile_grants.len(),
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    get,
    path = "/iam/users/request-policies",
    tag = "IAM",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "All users with their per-user request overrides and quota settings", body = [UserRequestPolicyResponse]),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
pub(super) async fn list_user_request_policies(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<Vec<UserRequestPolicyResponse>>, ApiError> {
    require_request_policy_access(&principal)?;
    let include_email = principal.has_permission("system.users");
    let policies = state.runtime.requests.list_user_policies().await?;
    let wl_prefs = state.runtime.watchlist.batch_user_preferences().await?;
    Ok(Json(
        policies
            .into_iter()
            .map(|mut p| {
                if !include_email {
                    p.email = None;
                }
                if let Some(&(movies, tv)) = wl_prefs.get(&p.user_id.to_string()) {
                    p.plex_auto_request_movies = movies;
                    p.plex_auto_request_tv = tv;
                }
                p.into()
            })
            .collect(),
    ))
}

#[utoipa::path(
    get,
    path = "/iam/users/{id}/request-policy",
    tag = "IAM",
    params(("id" = UserId, Path, description = "User UUID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "User request policy", body = UserRequestPolicyResponse),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "User not found", body = ErrorEnvelope)
    )
)]
pub(super) async fn get_user_request_policy(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<UserId>,
) -> Result<Json<UserRequestPolicyResponse>, ApiError> {
    require_request_policy_access(&principal)?;
    let mut policy = state.runtime.requests.get_user_policy(id).await?;
    let wl_prefs = state.runtime.watchlist.get_user_preferences(id).await?;
    policy.plex_auto_request_movies = wl_prefs.plex_auto_request_movies;
    policy.plex_auto_request_tv = wl_prefs.plex_auto_request_tv;
    if !principal.has_permission("system.users") {
        policy.email = None;
    }
    Ok(Json(policy.into()))
}

#[utoipa::path(
    put,
    path = "/iam/users/{id}/request-policy",
    tag = "IAM",
    params(("id" = UserId, Path, description = "User UUID")),
    request_body = UpdateUserRequestPolicyBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Updated user request policy", body = UserRequestPolicyResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "User not found", body = ErrorEnvelope)
    )
)]
pub(super) async fn put_user_request_policy(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionRequestPolicyAccess(principal): SessionRequestPolicyAccess,
    Path(id): Path<UserId>,
    Json(body): Json<UpdateUserRequestPolicyBody>,
) -> Result<Json<UserRequestPolicyResponse>, ApiError> {
    require_request_policy_access(&principal)?;
    if body.profile_overrides.len() > MAX_POLICY_GRANTS_INPUT {
        return Err(ApiError::validation(
            "profile_overrides",
            format!("profile_overrides cannot exceed {MAX_POLICY_GRANTS_INPUT} items"),
        ));
    }
    let mut updated = state
        .runtime
        .requests
        .put_user_policy_for_actor(
            &principal,
            id,
            UpdateUserRequestPolicyInput {
                profile_overrides: body.profile_overrides,
                quota_override: body.quota_override,
                plex_auto_request_movies: body.plex_auto_request_movies,
                plex_auto_request_tv: body.plex_auto_request_tv,
            },
        )
        .await?;
    // Apply watchlist auto-request preferences ONLY after `put_user_policy_for_actor` has
    // verified live-DB actor authorization and anti-escalation against `id`.
    let wl_prefs =
        if body.plex_auto_request_movies.is_some() || body.plex_auto_request_tv.is_some() {
            state
                .runtime
                .watchlist
                .put_user_preferences(
                    id,
                    UpdateUserRequestPreferencesInput {
                        plex_auto_request_movies: body.plex_auto_request_movies,
                        plex_auto_request_tv: body.plex_auto_request_tv,
                    },
                )
                .await?
        } else {
            state.runtime.watchlist.get_user_preferences(id).await?
        };
    updated.plex_auto_request_movies = wl_prefs.plex_auto_request_movies;
    updated.plex_auto_request_tv = wl_prefs.plex_auto_request_tv;
    if !principal.has_permission("system.users") {
        updated.email = None;
    }
    state
        .record_audit(
            Some(principal.user_id),
            "requests.user_policy_updated",
            Some("requests"),
            &ctx,
            json!({
                "target_user_id": id.to_string(),
                "username": updated.username,
                "overrides_count": updated.profile_overrides.len(),
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    get,
    path = "/account/request-preferences",
    tag = "Requests",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Current user's request & Plex Watchlist auto-request preferences", body = UserRequestPreferencesResponse),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
pub(super) async fn get_account_request_preferences(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<UserRequestPreferencesResponse>, ApiError> {
    require_request_access(&principal)?;
    let prefs = state
        .runtime
        .watchlist
        .get_user_preferences(principal.user_id)
        .await?;
    Ok(Json(prefs.into()))
}

#[utoipa::path(
    put,
    path = "/account/request-preferences",
    tag = "Requests",
    request_body = UpdateUserRequestPreferencesBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Updated request preferences", body = UserRequestPreferencesResponse),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
pub(super) async fn put_account_request_preferences(
    State(state): State<Arc<ServerState>>,
    RequireRequestAccess(principal): RequireRequestAccess,
    JsonObject(body): JsonObject<UpdateUserRequestPreferencesBody>,
) -> Result<Json<UserRequestPreferencesResponse>, ApiError> {
    require_request_access(&principal)?;
    let prefs = state
        .runtime
        .watchlist
        .put_user_preferences(
            principal.user_id,
            UpdateUserRequestPreferencesInput {
                plex_auto_request_movies: body.plex_auto_request_movies,
                plex_auto_request_tv: body.plex_auto_request_tv,
            },
        )
        .await?;
    Ok(Json(prefs.into()))
}
