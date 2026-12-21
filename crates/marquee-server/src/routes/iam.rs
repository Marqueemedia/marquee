//! Identity & Access Management HTTP routes (`/iam/users/*`, `/iam/roles/*`).
//!
//! Owns user/role/override DTOs and delegates user CRUD, role CRUD, anti-escalation checks,
//! admin session inspection, and external identity unlinking to `marquee-core::iam`.
//! Invariants: requires `system.users`; all mutations and session/identity management require an
//! interactive `SessionUser` (rejecting `AuthMethod::ApiKey`).

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Deserializer, Serialize};
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use marquee_core::{
    CreateUserInput, PermissionOverrideInput, RoleView, SaveRoleInput, UpdateUserInput,
    UserIdentityView, UserRoleAssignmentView, UserView,
};
use marquee_domain::{PermissionEffect, RoleId, UserId, UserIdentityId};

use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{AuthUser, SESSION_COOKIE_NAME, ServerState, SessionUser};
use crate::middleware::{SessionSystemUsers};
use crate::proxy::RequestContext;
use crate::routes::security::SessionResponse;

const MAX_ROLE_IDS: usize = 64;
const MAX_OVERRIDES: usize = 128;
const MAX_PERMISSIONS: usize = 128;

fn deserialize_double_option<'de, T, D>(de: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Option::<T>::deserialize(de).map(Some)
}

#[derive(Debug, Serialize, ToSchema)]
pub struct UserIdentityResponse {
    pub id: UserIdentityId,
    pub provider: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_issuer: Option<String>,
    pub provider_subject: String,
    pub created_at: DateTime<Utc>,
}

impl From<UserIdentityView> for UserIdentityResponse {
    fn from(v: UserIdentityView) -> Self {
        Self {
            id: v.id,
            provider: v.provider,
            provider_issuer: v.provider_issuer,
            provider_subject: v.provider_subject,
            created_at: v.created_at,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct UserRoleAssignmentResponse {
    pub role_id: RoleId,
    pub role_name: String,
    pub source: String,
}

impl From<UserRoleAssignmentView> for UserRoleAssignmentResponse {
    fn from(v: UserRoleAssignmentView) -> Self {
        Self {
            role_id: v.role_id,
            role_name: v.role_name,
            source: v.source,
        }
    }
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct PermissionOverrideDto {
    pub permission: String,
    pub effect: PermissionEffect,
}

impl From<PermissionOverrideInput> for PermissionOverrideDto {
    fn from(v: PermissionOverrideInput) -> Self {
        Self {
            permission: v.permission,
            effect: v.effect,
        }
    }
}

impl From<PermissionOverrideDto> for PermissionOverrideInput {
    fn from(v: PermissionOverrideDto) -> Self {
        Self {
            permission: v.permission,
            effect: v.effect,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct UserResponse {
    pub id: UserId,
    pub username: String,
    pub email: Option<String>,
    pub disabled: bool,
    pub has_local_password: bool,
    pub roles: Vec<String>,
    pub role_assignments: Vec<UserRoleAssignmentResponse>,
    pub permissions: Vec<String>,
    pub overrides: Vec<PermissionOverrideDto>,
    pub identities: Vec<UserIdentityResponse>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<UserView> for UserResponse {
    fn from(v: UserView) -> Self {
        Self {
            id: v.id,
            username: v.username,
            email: v.email,
            disabled: v.disabled,
            has_local_password: v.has_local_password,
            roles: v.roles,
            role_assignments: v.role_assignments.into_iter().map(Into::into).collect(),
            permissions: v.permissions.into_iter().collect(),
            overrides: v.overrides.into_iter().map(Into::into).collect(),
            identities: v.identities.into_iter().map(Into::into).collect(),
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Deserialize, ToSchema)]
pub struct CreateUserBody {
    pub username: String,
    pub email: Option<String>,
    #[schema(value_type = Option<String>)]
    pub password: Option<SecretString>,
    #[serde(default)]
    pub role_ids: Vec<RoleId>,
    #[serde(default)]
    pub disabled: bool,
}

impl std::fmt::Debug for CreateUserBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreateUserBody")
            .field("username", &self.username)
            .field("email", &self.email)
            .field("password", &self.password.as_ref().map(|_| "[REDACTED]"))
            .field("role_ids", &self.role_ids)
            .field("disabled", &self.disabled)
            .finish()
    }
}

#[derive(Deserialize, ToSchema)]
pub struct UpdateUserBody {
    pub username: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<String>)]
    pub email: Option<Option<String>>,
    #[schema(value_type = Option<String>)]
    pub password: Option<SecretString>,
    pub role_ids: Option<Vec<RoleId>>,
    pub disabled: Option<bool>,
}

impl std::fmt::Debug for UpdateUserBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpdateUserBody")
            .field("username", &self.username)
            .field("email", &self.email)
            .field("password", &self.password.as_ref().map(|_| "[REDACTED]"))
            .field("role_ids", &self.role_ids)
            .field("disabled", &self.disabled)
            .finish()
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SetOverridesBody {
    pub overrides: Vec<PermissionOverrideDto>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RoleResponse {
    pub id: RoleId,
    pub name: String,
    pub description: Option<String>,
    pub is_system: bool,
    pub permissions: Vec<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<RoleView> for RoleResponse {
    fn from(v: RoleView) -> Self {
        Self {
            id: v.id,
            name: v.name,
            description: v.description,
            is_system: v.is_system,
            permissions: v.permissions,
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SaveRoleBody {
    pub name: String,
    pub description: Option<String>,
    #[serde(default)]
    pub permissions: Vec<String>,
}

#[utoipa::path(
    get,
    path = "/iam/users",
    tag = "IAM",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "List users with roles and effective permissions", body = [UserResponse]))
)]
async fn list_users(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<Vec<UserResponse>>, ApiError> {
    principal.require_permission("system.users")?;
    let rows = state.runtime.iam.list_users().await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/iam/users",
    tag = "IAM",
    request_body = CreateUserBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 201, description = "User created", body = UserResponse),
        (status = 403, description = "Requires interactive session with system.users", body = ErrorEnvelope),
        (status = 409, description = "Duplicate username or email", body = ErrorEnvelope)
    )
)]
async fn create_user(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionSystemUsers(principal): SessionSystemUsers,
    Json(body): Json<CreateUserBody>,
) -> Result<(StatusCode, Json<UserResponse>), ApiError> {
    principal.require_permission("system.users")?;
    if body.role_ids.len() > MAX_ROLE_IDS {
        return Err(ApiError::validation(
            "role_ids",
            format!("role_ids must contain at most {MAX_ROLE_IDS} entries"),
        ));
    }
    let saved = state
        .runtime
        .iam
        .create_user_with_actor_permissions(
            CreateUserInput {
                username: body.username,
                email: body.email,
                password: body.password.map(|s| s.expose_secret().to_string()),
                role_ids: body.role_ids,
                disabled: body.disabled,
            },
            Some(principal.user_id),
            Some(&principal.permissions),
            ctx.audit_context(),
        )
        .await?;
    Ok((StatusCode::CREATED, Json(saved.into())))
}

#[utoipa::path(
    get,
    path = "/iam/users/{id}",
    tag = "IAM",
    params(("id" = UserId, Path, description = "User UUID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "User detail", body = UserResponse),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn get_user(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<UserResponse>, ApiError> {
    principal.require_permission("system.users")?;
    let row = state.runtime.iam.get_user(UserId::new(id)).await?;
    Ok(Json(row.into()))
}

#[utoipa::path(
    patch,
    path = "/iam/users/{id}",
    tag = "IAM",
    params(("id" = UserId, Path, description = "User UUID")),
    request_body = UpdateUserBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "User updated", body = UserResponse),
        (status = 403, description = "Requires interactive session with system.users", body = ErrorEnvelope),
        (status = 409, description = "Last Admin lockout or duplicate", body = ErrorEnvelope)
    )
)]
async fn update_user(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionSystemUsers(principal): SessionSystemUsers,
    Path(id): Path<Uuid>,
    Json(body): Json<UpdateUserBody>,
) -> Result<Json<UserResponse>, ApiError> {
    principal.require_permission("system.users")?;
    if body
        .role_ids
        .as_ref()
        .is_some_and(|roles| roles.len() > MAX_ROLE_IDS)
    {
        return Err(ApiError::validation(
            "role_ids",
            format!("role_ids must contain at most {MAX_ROLE_IDS} entries"),
        ));
    }
    let updated = state
        .runtime
        .iam
        .update_user_with_actor_permissions(
            UserId::new(id),
            UpdateUserInput {
                username: body.username,
                email: body.email,
                password: body.password.map(|s| s.expose_secret().to_string()),
                role_ids: body.role_ids,
                disabled: body.disabled,
            },
            Some(principal.user_id),
            Some(&principal.permissions),
            ctx.audit_context(),
        )
        .await?;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    delete,
    path = "/iam/users/{id}",
    tag = "IAM",
    params(("id" = UserId, Path, description = "User UUID")),
    security(("CookieAuth" = [])),
    responses(
        (status = 204, description = "User deleted"),
        (status = 403, description = "Requires interactive session with system.users", body = ErrorEnvelope),
        (status = 409, description = "Cannot delete last Admin", body = ErrorEnvelope)
    )
)]
async fn delete_user(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionUser(principal): SessionUser,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("system.users")?;
    state
        .runtime
        .iam
        .delete_user_with_actor_permissions(
            UserId::new(id),
            Some(principal.user_id),
            Some(&principal.permissions),
            ctx.audit_context(),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    put,
    path = "/iam/users/{id}/overrides",
    tag = "IAM",
    params(("id" = UserId, Path, description = "User UUID")),
    request_body = SetOverridesBody,
    security(("CookieAuth" = [])),
    responses((status = 200, description = "User permission overrides updated", body = UserResponse))
)]
async fn set_user_overrides(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionSystemUsers(principal): SessionSystemUsers,
    Path(id): Path<Uuid>,
    Json(body): Json<SetOverridesBody>,
) -> Result<Json<UserResponse>, ApiError> {
    principal.require_permission("system.users")?;
    if body.overrides.len() > MAX_OVERRIDES {
        return Err(ApiError::validation(
            "overrides",
            format!("overrides must contain at most {MAX_OVERRIDES} entries"),
        ));
    }
    let updated = state
        .runtime
        .iam
        .set_user_permission_overrides_with_actor_permissions(
            UserId::new(id),
            body.overrides.into_iter().map(Into::into).collect(),
            Some(principal.user_id),
            Some(&principal.permissions),
            ctx.audit_context(),
        )
        .await?;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    get,
    path = "/iam/roles",
    tag = "IAM",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "List roles and permissions", body = [RoleResponse]))
)]
async fn list_roles(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<Vec<RoleResponse>>, ApiError> {
    principal.require_permission("system.users")?;
    let rows = state.runtime.iam.list_roles().await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/iam/roles",
    tag = "IAM",
    request_body = SaveRoleBody,
    security(("CookieAuth" = [])),
    responses((status = 201, description = "Role created", body = RoleResponse))
)]
async fn create_role(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionSystemUsers(principal): SessionSystemUsers,
    Json(body): Json<SaveRoleBody>,
) -> Result<(StatusCode, Json<RoleResponse>), ApiError> {
    principal.require_permission("system.users")?;
    if body.permissions.len() > MAX_PERMISSIONS {
        return Err(ApiError::validation(
            "permissions",
            format!("permissions must contain at most {MAX_PERMISSIONS} entries"),
        ));
    }
    let saved = state
        .runtime
        .iam
        .create_role_with_actor_permissions(
            SaveRoleInput {
                name: body.name,
                description: body.description,
                permissions: body.permissions,
            },
            Some(principal.user_id),
            Some(&principal.permissions),
            ctx.audit_context(),
        )
        .await?;
    Ok((StatusCode::CREATED, Json(saved.into())))
}

#[utoipa::path(
    patch,
    path = "/iam/roles/{id}",
    tag = "IAM",
    params(("id" = RoleId, Path, description = "Role ID")),
    request_body = SaveRoleBody,
    security(("CookieAuth" = [])),
    responses((status = 200, description = "Role updated", body = RoleResponse))
)]
async fn update_role(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionSystemUsers(principal): SessionSystemUsers,
    Path(id): Path<i64>,
    Json(body): Json<SaveRoleBody>,
) -> Result<Json<RoleResponse>, ApiError> {
    principal.require_permission("system.users")?;
    if body.permissions.len() > MAX_PERMISSIONS {
        return Err(ApiError::validation(
            "permissions",
            format!("permissions must contain at most {MAX_PERMISSIONS} entries"),
        ));
    }
    let updated = state
        .runtime
        .iam
        .update_role_with_actor_permissions(
            RoleId::new(id),
            SaveRoleInput {
                name: body.name,
                description: body.description,
                permissions: body.permissions,
            },
            Some(principal.user_id),
            Some(&principal.permissions),
            ctx.audit_context(),
        )
        .await?;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    delete,
    path = "/iam/roles/{id}",
    tag = "IAM",
    params(("id" = RoleId, Path, description = "Role ID")),
    security(("CookieAuth" = [])),
    responses((status = 204, description = "Role deleted"))
)]
async fn delete_role(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionUser(principal): SessionUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("system.users")?;
    state
        .runtime
        .iam
        .delete_role_with_actor_permissions(
            RoleId::new(id),
            Some(principal.user_id),
            Some(&principal.permissions),
            ctx.audit_context(),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    get,
    path = "/iam/users/{id}/sessions",
    tag = "IAM",
    params(("id" = UserId, Path, description = "User UUID")),
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Active sessions for target user", body = [SessionResponse]),
        (status = 403, description = "Requires interactive session with system.users", body = ErrorEnvelope),
        (status = 404, description = "User not found", body = ErrorEnvelope)
    )
)]
async fn list_user_sessions_admin(
    State(state): State<Arc<ServerState>>,
    jar: axum_extra::extract::CookieJar,
    SessionUser(principal): SessionUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<SessionResponse>>, ApiError> {
    principal.require_permission("system.users")?;
    let target_uid = UserId::new(id);
    // Ensure target user exists before returning sessions.
    let _ = state.runtime.iam.get_user(target_uid).await?;
    let rows = state.runtime.iam.list_user_sessions(target_uid).await?;
    let current_sid = if target_uid == principal.user_id {
        match jar.get(SESSION_COOKIE_NAME) {
            Some(cookie) => state
                .runtime
                .iam
                .session_id_for_token(cookie.value())
                .await?,
            None => None,
        }
    } else {
        None
    };
    Ok(Json(
        rows.into_iter()
            .map(|s| SessionResponse {
                is_current: current_sid == Some(s.id),
                id: s.id,
                user_id: s.user_id,
                ip_address: s.ip_address,
                user_agent: s.user_agent,
                auth_provider: s.auth_provider,
                expires_at: s.expires_at,
                created_at: s.created_at,
            })
            .collect(),
    ))
}

#[utoipa::path(
    delete,
    path = "/iam/users/{id}/identities/{identity_id}",
    tag = "IAM",
    params(
        ("id" = UserId, Path, description = "User UUID"),
        ("identity_id" = UserIdentityId, Path, description = "External identity ID")
    ),
    security(("CookieAuth" = [])),
    responses(
        (status = 204, description = "External login identity unlinked"),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Identity not found", body = ErrorEnvelope),
        (status = 409, description = "Cannot unlink sole login method for last active Admin", body = ErrorEnvelope)
    )
)]
async fn revoke_user_identity_admin(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionUser(principal): SessionUser,
    Path((id, identity_id)): Path<(Uuid, i64)>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("system.users")?;
    state
        .runtime
        .iam
        .revoke_user_identity_with_actor_permissions(
            UserId::new(id),
            UserIdentityId::new(identity_id),
            Some(principal.user_id),
            Some(&principal.permissions),
            ctx.audit_context(),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(list_users, create_user))
        .routes(routes!(get_user, update_user, delete_user))
        .routes(routes!(set_user_overrides))
        .routes(routes!(list_user_sessions_admin))
        .routes(routes!(revoke_user_identity_admin))
        .routes(routes!(list_roles, create_role))
        .routes(routes!(update_role, delete_role))
}
