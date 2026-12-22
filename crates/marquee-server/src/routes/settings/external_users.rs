//! External media-server user directory and login-access grant/revoke HTTP routes (`/settings/auth/{plex,jellyfin}/users`, `/settings/auth/providers/{provider}/users/*`).
//!
//! Delegates server user discovery, link/create access grants, and identity revocation to
//! `marquee-core::external_auth` and `marquee-core::media_servers`.
//! Invariants: requires both `system.settings` and `system.users`; interactive `SessionUser` is enforced on Plex listing, grant, and revoke mutations.

use std::fmt;
use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::{
    ExternalAuthUsersView, ExternalLinkedUserView, ExternalServerUserView,
    GrantExternalUserInput, MarqueeUserOptionView,
};
use marquee_domain::MediaServerId;

use crate::error::ApiError;
use crate::middleware::{AuthUser, ServerState, SessionUser};
use crate::middleware::{SessionSystemSettingsAndUsers};
use crate::proxy::RequestContext;

const MAX_EXTERNAL_ID_LEN: usize = 256;
const MAX_EXTERNAL_USERNAME_LEN: usize = 128;
const MAX_EXTERNAL_EMAIL_LEN: usize = 254;

#[derive(Default, Deserialize, ToSchema)]
pub struct PlexAuthUsersBody {
    #[schema(value_type = Option<String>)]
    pub discovery_token: Option<SecretString>,
    pub machine_id: Option<String>,
}

impl fmt::Debug for PlexAuthUsersBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlexAuthUsersBody")
            .field(
                "discovery_token",
                &self.discovery_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("machine_id", &self.machine_id)
            .finish()
    }
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct JellyfinAuthUsersQuery {
    pub media_server_id: Option<MediaServerId>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ExternalServerUserResponse {
    pub external_id: String,
    pub username: String,
    pub email: Option<String>,
    pub thumb: Option<String>,
    pub is_owner: bool,
    pub is_admin: bool,
    pub disabled: bool,
    pub linked_user_id: Option<String>,
    pub linked_username: Option<String>,
    pub linked_roles: Vec<String>,
}

impl From<ExternalServerUserView> for ExternalServerUserResponse {
    fn from(v: ExternalServerUserView) -> Self {
        Self {
            external_id: v.external_id,
            username: v.username,
            email: v.email,
            thumb: v.thumb,
            is_owner: v.is_owner,
            is_admin: v.is_admin,
            disabled: v.disabled,
            linked_user_id: v.linked_user_id,
            linked_username: v.linked_username,
            linked_roles: v.linked_roles,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ExternalLinkedUserResponse {
    pub provider: String,
    pub external_id: String,
    pub external_username: Option<String>,
    pub external_email: Option<String>,
    pub user_id: String,
    pub username: String,
    pub email: Option<String>,
    pub roles: Vec<String>,
    pub created_at: String,
}

impl From<ExternalLinkedUserView> for ExternalLinkedUserResponse {
    fn from(v: ExternalLinkedUserView) -> Self {
        Self {
            provider: v.provider,
            external_id: v.external_id,
            external_username: v.external_username,
            external_email: v.external_email,
            user_id: v.user_id,
            username: v.username,
            email: v.email,
            roles: v.roles,
            created_at: v.created_at,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MarqueeUserOptionResponse {
    pub id: String,
    pub username: String,
    pub email: Option<String>,
    pub roles: Vec<String>,
}

impl From<MarqueeUserOptionView> for MarqueeUserOptionResponse {
    fn from(v: MarqueeUserOptionView) -> Self {
        Self {
            id: v.id,
            username: v.username,
            email: v.email,
            roles: v.roles,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ExternalAuthUsersResponse {
    pub server_users: Vec<ExternalServerUserResponse>,
    pub linked_users: Vec<ExternalLinkedUserResponse>,
    pub marquee_users: Vec<MarqueeUserOptionResponse>,
}

impl From<ExternalAuthUsersView> for ExternalAuthUsersResponse {
    fn from(v: ExternalAuthUsersView) -> Self {
        Self {
            server_users: v.server_users.into_iter().map(Into::into).collect(),
            linked_users: v.linked_users.into_iter().map(Into::into).collect(),
            marquee_users: v.marquee_users.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct GrantExternalUserBody {
    pub external_id: String,
    pub external_username: String,
    pub external_email: Option<String>,
    /// `"link"` or `"create"`
    pub mode: String,
    pub marquee_user_id: Option<String>,
    pub role: Option<String>,
}

fn validate_bounded_text(
    field: &str,
    value: &str,
    max_chars: usize,
    required: bool,
) -> Result<(), ApiError> {
    if value.chars().any(|c| c.is_control()) {
        return Err(ApiError::validation(
            field,
            format!("{field} must not contain control characters"),
        ));
    }
    let trimmed = value.trim();
    if required && trimmed.is_empty() {
        return Err(ApiError::validation(field, format!("{field} is required")));
    }
    if trimmed.chars().count() > max_chars {
        return Err(ApiError::validation(
            field,
            format!("{field} must be {max_chars} characters or fewer"),
        ));
    }
    Ok(())
}

#[utoipa::path(
    post,
    path = "/settings/auth/plex/users",
    tag = "Settings",
    request_body = Option<PlexAuthUsersBody>,
    security(("CookieAuth" = [])),
    responses((status = 200, description = "Discovered Plex server users and granted Marquee accounts", body = ExternalAuthUsersResponse))
)]
async fn list_plex_auth_users(
    State(state): State<Arc<ServerState>>,
    SessionSystemSettingsAndUsers(principal): SessionSystemSettingsAndUsers,
    body: Option<Json<Option<PlexAuthUsersBody>>>,
) -> Result<Json<ExternalAuthUsersResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    principal.require_permission("system.users")?;
    let (discovery_token, machine_id) = match body {
        Some(Json(Some(b))) => (b.discovery_token, b.machine_id),
        _ => (None, None),
    };
    let res = state
        .runtime
        .external_auth
        .list_plex_auth_users(
            state.runtime.media_servers.plex_discovery(),
            &principal.user_id.to_string(),
            discovery_token.as_ref().map(|s| s.expose_secret()),
            machine_id.as_deref(),
        )
        .await?;
    Ok(Json(res.into()))
}

#[utoipa::path(
    get,
    path = "/settings/auth/jellyfin/users",
    tag = "Settings",
    params(JellyfinAuthUsersQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Discovered Jellyfin/Emby server users and granted Marquee accounts", body = ExternalAuthUsersResponse))
)]
async fn list_jellyfin_auth_users(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(q): Query<JellyfinAuthUsersQuery>,
) -> Result<Json<ExternalAuthUsersResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    principal.require_permission("system.users")?;
    let res = state
        .runtime
        .external_auth
        .list_jellyfin_auth_users(q.media_server_id, &state.runtime.secret_key)
        .await?;
    Ok(Json(res.into()))
}

#[utoipa::path(
    post,
    path = "/settings/auth/providers/{provider}/users/grant",
    tag = "Settings",
    params(("provider" = String, Path, description = "External provider ('plex', 'jellyfin', or 'emby')")),
    request_body = GrantExternalUserBody,
    security(("CookieAuth" = [])),
    responses((status = 200, description = "Granted external user identity link", body = ExternalLinkedUserResponse))
)]
async fn grant_external_auth_user(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionSystemSettingsAndUsers(principal): SessionSystemSettingsAndUsers,
    Path(provider): Path<String>,
    Json(body): Json<GrantExternalUserBody>,
) -> Result<Json<ExternalLinkedUserResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    principal.require_permission("system.users")?;
    validate_bounded_text("external_id", &body.external_id, MAX_EXTERNAL_ID_LEN, true)?;
    validate_bounded_text(
        "external_username",
        &body.external_username,
        MAX_EXTERNAL_USERNAME_LEN,
        true,
    )?;
    if let Some(ref email) = body.external_email {
        validate_bounded_text("external_email", email, MAX_EXTERNAL_EMAIL_LEN, false)?;
    }
    let linked = state
        .runtime
        .external_auth
        .grant_external_user_access(
            &provider,
            GrantExternalUserInput {
                external_id: body.external_id,
                external_username: body.external_username,
                external_email: body.external_email,
                mode: body.mode,
                marquee_user_id: body.marquee_user_id,
                role: body.role,
            },
            Some(principal.user_id),
            ctx.audit_context(),
        )
        .await?;
    Ok(Json(linked.into()))
}

#[utoipa::path(
    delete,
    path = "/settings/auth/providers/{provider}/users/{external_id}",
    tag = "Settings",
    params(
        ("provider" = String, Path, description = "External provider ('plex', 'jellyfin', or 'emby')"),
        ("external_id" = String, Path, description = "External user ID / subject")
    ),
    security(("CookieAuth" = [])),
    responses((status = 204, description = "External user access revoked"))
)]
async fn revoke_external_auth_user(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionUser(principal): SessionUser,
    Path((provider, external_id)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("system.settings")?;
    principal.require_permission("system.users")?;
    validate_bounded_text("external_id", &external_id, MAX_EXTERNAL_ID_LEN, true)?;
    state
        .runtime
        .external_auth
        .revoke_external_user_access(
            &provider,
            &external_id,
            Some(principal.user_id),
            ctx.audit_context(),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(list_plex_auth_users))
        .routes(routes!(list_jellyfin_auth_users))
        .routes(routes!(grant_external_auth_user))
        .routes(routes!(revoke_external_auth_user))
}
