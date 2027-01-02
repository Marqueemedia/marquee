//! Axum `/api/v1` router assembly for requests, request policies, invites, watchlists, and account links.
//!
//! Owns mounting the request-ecosystem route modules and re-exporting OpenAPI handlers/DTOs.
//! Does *not* contain business logic or DB queries (delegates to `marquee-core` services).
//! Invariant: all handlers carry `utoipa::path` annotations and RBAC permission checks.

mod account_links;
mod dto;
mod handlers;
mod invites;
mod issues;
mod policies;
mod watchlist;

use std::sync::Arc;

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use utoipa_axum::{router::OpenApiRouter, routes};

use crate::error::ApiError;
use crate::middleware::{AuthUser, ServerState, SessionUser};

pub use dto::*;

pub(super) const MAX_SEASONS_INPUT: usize = 200;
pub(super) const MAX_POLICY_GRANTS_INPUT: usize = 200;

pub(super) fn require_request_access(
    principal: &marquee_core::AuthPrincipal,
) -> Result<(), ApiError> {
    if principal.has_permission("requests.create") || principal.has_permission("requests.manage") {
        Ok(())
    } else {
        Err(ApiError::Forbidden(
            "Missing required permission 'requests.create'".to_string(),
        ))
    }
}

pub(super) fn require_watchlist_access(
    principal: &marquee_core::AuthPrincipal,
) -> Result<(), ApiError> {
    if principal.has_permission("library.view")
        || principal.has_permission("requests.create")
        || principal.has_permission("requests.manage")
    {
        Ok(())
    } else {
        Err(ApiError::Forbidden(
            "Missing required permission 'library.view' or 'requests.create'".to_string(),
        ))
    }
}

/// Requires a non-read-only watchlist/request capability (excludes read-only `Viewer` and
/// `library.view`-only scoped API keys, closing F-01 / F-12).
pub(super) fn require_watchlist_write_access(
    principal: &marquee_core::AuthPrincipal,
) -> Result<(), ApiError> {
    if principal.has_permission("requests.create")
        || principal.has_permission("requests.manage")
        || principal.has_permission("library.manage")
    {
        Ok(())
    } else {
        Err(ApiError::Forbidden(
            "Watchlist mutations and external watchlist links require 'requests.create', 'requests.manage', or 'library.manage'".to_string(),
        ))
    }
}

pub(super) fn require_request_settings_access(
    principal: &marquee_core::AuthPrincipal,
) -> Result<(), ApiError> {
    if principal.has_permission("system.settings") || principal.has_permission("requests.manage") {
        Ok(())
    } else {
        Err(ApiError::Forbidden(
            "Missing required permission 'system.settings' or 'requests.manage'".to_string(),
        ))
    }
}

pub(super) fn require_request_policy_access(
    principal: &marquee_core::AuthPrincipal,
) -> Result<(), ApiError> {
    if principal.has_permission("system.users") || principal.has_permission("requests.manage") {
        Ok(())
    } else {
        Err(ApiError::Forbidden(
            "Missing required permission 'system.users' or 'requests.manage'".to_string(),
        ))
    }
}

pub(super) struct RequireRequestAccess(pub marquee_core::AuthPrincipal);

impl FromRequestParts<Arc<ServerState>> for RequireRequestAccess {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<ServerState>,
    ) -> Result<Self, Self::Rejection> {
        let AuthUser(principal) = AuthUser::from_request_parts(parts, state).await?;
        require_request_access(&principal)?;
        Ok(Self(principal))
    }
}

pub(super) struct RequireWatchlistWriteAccess(pub marquee_core::AuthPrincipal);

impl FromRequestParts<Arc<ServerState>> for RequireWatchlistWriteAccess {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<ServerState>,
    ) -> Result<Self, Self::Rejection> {
        let AuthUser(principal) = AuthUser::from_request_parts(parts, state).await?;
        require_watchlist_write_access(&principal)?;
        Ok(Self(principal))
    }
}

pub(super) struct SessionRequestPolicyAccess(pub marquee_core::AuthPrincipal);

impl FromRequestParts<Arc<ServerState>> for SessionRequestPolicyAccess {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<ServerState>,
    ) -> Result<Self, Self::Rejection> {
        let SessionUser(principal) = SessionUser::from_request_parts(parts, state).await?;
        require_request_policy_access(&principal)?;
        Ok(Self(principal))
    }
}

pub(super) struct SessionWatchlistWriteAccess(pub marquee_core::AuthPrincipal);

impl FromRequestParts<Arc<ServerState>> for SessionWatchlistWriteAccess {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<ServerState>,
    ) -> Result<Self, Self::Rejection> {
        let SessionUser(principal) = SessionUser::from_request_parts(parts, state).await?;
        require_watchlist_write_access(&principal)?;
        Ok(Self(principal))
    }
}

pub(super) struct SessionRequestAccess(pub marquee_core::AuthPrincipal);

impl FromRequestParts<Arc<ServerState>> for SessionRequestAccess {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<ServerState>,
    ) -> Result<Self, Self::Rejection> {
        let SessionUser(principal) = SessionUser::from_request_parts(parts, state).await?;
        require_request_access(&principal)?;
        Ok(Self(principal))
    }
}

pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(handlers::list_requests, handlers::create_request))
        .routes(routes!(handlers::get_requests_summary))
        .routes(routes!(handlers::list_requesters))
        .routes(routes!(handlers::bulk_request_action))
        .routes(routes!(handlers::get_my_quota))
        .routes(routes!(handlers::get_request_options))
        .routes(routes!(
            handlers::get_request,
            handlers::update_request,
            handlers::delete_or_cancel_request
        ))
        .routes(routes!(handlers::approve_request))
        .routes(routes!(handlers::decline_request))
        .routes(routes!(handlers::retry_request))
        .routes(routes!(
            watchlist::list_watchlist,
            watchlist::add_watchlist_item
        ))
        .routes(routes!(watchlist::remove_watchlist_item))
        .routes(routes!(watchlist::trigger_watchlist_sync))
        .routes(routes!(
            policies::get_request_settings,
            policies::update_request_settings
        ))
        .routes(routes!(policies::list_role_request_policies))
        .routes(routes!(
            policies::get_role_request_policy,
            policies::put_role_request_policy
        ))
        .routes(routes!(policies::list_user_request_policies))
        .routes(routes!(
            policies::get_user_request_policy,
            policies::put_user_request_policy
        ))
        .routes(routes!(
            policies::get_account_request_preferences,
            policies::put_account_request_preferences
        ))
        .routes(routes!(
            account_links::get_account_plex_status,
            account_links::unlink_account_plex
        ))
        .routes(routes!(account_links::start_account_plex_link))
        .routes(routes!(account_links::poll_account_plex_link))
        .routes(routes!(
            account_links::get_account_mdblist_status,
            account_links::put_account_mdblist,
            account_links::unlink_account_mdblist
        ))
        .routes(routes!(account_links::trigger_account_mdblist_sync))
        .routes(routes!(
            account_links::get_account_trakt_status,
            account_links::put_account_trakt,
            account_links::unlink_account_trakt
        ))
        .routes(routes!(account_links::start_account_trakt_link))
        .routes(routes!(account_links::poll_account_trakt_link))
        .routes(routes!(account_links::trigger_account_trakt_sync))
        .routes(routes!(invites::get_invite_email_status))
        .routes(routes!(invites::list_invites, invites::create_invite))
        .routes(routes!(invites::revoke_invite))
        .merge(issues::router_routes())
}
