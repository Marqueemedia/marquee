//! Self-service API key, active session, and security audit log HTTP routes (`/security/*`).
//!
//! Delegates API key lifecycle, session revocation, and audit log queries to `marquee-core::auth`.
//! Invariants: all `/security/*` endpoints (API keys, sessions, and `/security/audit-logs`)
//! require an interactive `SessionUser` (rejecting `AuthMethod::ApiKey`); API keys and sessions
//! scope strictly to the signed-in user, and `/security/audit-logs` requires `system.audit`.

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use axum_extra::extract::CookieJar;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use marquee_core::{
    ApiKeySummary, AuditLogFilter, AuditLogPageResponse, AuditLogView,
};
use marquee_domain::{ApiKeyId, AuditLogId, SessionId, UserId};

use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{SESSION_COOKIE_NAME, ServerState, SessionUser};
use crate::proxy::RequestContext;

const MAX_API_KEY_SCOPES: usize = 64;

fn deserialize_double_option<'de, T, D>(de: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Option::<T>::deserialize(de).map(Some)
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ApiKeyResponse {
    pub id: ApiKeyId,
    pub name: String,
    pub key_prefix: String,
    pub scopes: Option<Vec<String>>,
    pub expires_at: Option<DateTime<Utc>>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

impl From<ApiKeySummary> for ApiKeyResponse {
    fn from(s: ApiKeySummary) -> Self {
        Self {
            id: s.id,
            name: s.name,
            key_prefix: s.key_prefix,
            scopes: s.scopes,
            expires_at: s.expires_at,
            last_used_at: s.last_used_at,
            created_at: s.created_at,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateApiKeyBody {
    pub name: String,
    pub scopes: Option<Vec<String>>,
    pub expires_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateApiKeyBody {
    pub name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<Vec<String>>)]
    pub scopes: Option<Option<Vec<String>>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<DateTime<Utc>>)]
    pub expires_at: Option<Option<DateTime<Utc>>>,
}

#[derive(Serialize, ToSchema)]
pub struct CreatedApiKeyResponse {
    pub key: ApiKeyResponse,
    pub raw_key: String,
}

impl std::fmt::Debug for CreatedApiKeyResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreatedApiKeyResponse")
            .field("key", &self.key)
            .field("raw_key", &"[REDACTED]")
            .finish()
    }
}

#[utoipa::path(
    get,
    path = "/security/api-keys",
    tag = "Security",
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "List current user's API keys", body = [ApiKeyResponse]),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Session authentication required", body = ErrorEnvelope)
    )
)]
async fn list_api_keys(
    State(state): State<Arc<ServerState>>,
    SessionUser(principal): SessionUser,
) -> Result<Json<Vec<ApiKeyResponse>>, ApiError> {
    let keys = state
        .runtime
        .auth
        .list_api_keys(principal.user_id)
        .await?;
    Ok(Json(keys.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/security/api-keys",
    tag = "Security",
    request_body = CreateApiKeyBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 201, description = "API key created", body = CreatedApiKeyResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Session authentication required", body = ErrorEnvelope)
    )
)]
async fn create_api_key(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionUser(principal): SessionUser,
    Json(body): Json<CreateApiKeyBody>,
) -> Result<(StatusCode, Json<CreatedApiKeyResponse>), ApiError> {
    if body
        .scopes
        .as_ref()
        .is_some_and(|scopes| scopes.len() > MAX_API_KEY_SCOPES)
    {
        return Err(ApiError::validation(
            "scopes",
            format!("scopes must contain at most {MAX_API_KEY_SCOPES} entries"),
        ));
    }
    let (summary, raw_key) = state
        .runtime
        .auth
        .create_api_key_with_options(
            principal.user_id,
            &body.name,
            body.scopes,
            body.expires_at,
            ctx.audit_context(),
        )
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(CreatedApiKeyResponse {
            key: summary.into(),
            raw_key,
        }),
    ))
}

#[utoipa::path(
    patch,
    path = "/security/api-keys/{id}",
    tag = "Security",
    params(("id" = ApiKeyId, Path, description = "API key ID")),
    request_body = UpdateApiKeyBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "API key updated", body = ApiKeyResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Session authentication required", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn update_api_key(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionUser(principal): SessionUser,
    Path(id): Path<i64>,
    Json(body): Json<UpdateApiKeyBody>,
) -> Result<Json<ApiKeyResponse>, ApiError> {
    if let Some(Some(ref scopes)) = body.scopes
        && scopes.len() > MAX_API_KEY_SCOPES
    {
        return Err(ApiError::validation(
            "scopes",
            format!("scopes must contain at most {MAX_API_KEY_SCOPES} entries"),
        ));
    }
    let updated = state
        .runtime
        .auth
        .update_api_key_with_audit(
            principal.user_id,
            ApiKeyId::new(id),
            body.name.as_deref(),
            body.scopes,
            body.expires_at,
            ctx.audit_context(),
        )
        .await?;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    delete,
    path = "/security/api-keys/{id}",
    tag = "Security",
    params(("id" = ApiKeyId, Path, description = "API key ID")),
    security(("CookieAuth" = [])),
    responses(
        (status = 204, description = "API key deleted"),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Session authentication required", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn delete_api_key(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionUser(principal): SessionUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    state
        .runtime
        .auth
        .delete_api_key_with_audit(principal.user_id, ApiKeyId::new(id), ctx.audit_context())
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SessionResponse {
    pub id: SessionId,
    pub user_id: UserId,
    pub ip_address: Option<String>,
    pub user_agent: Option<String>,
    pub auth_provider: Option<String>,
    pub client_kind: String,
    pub device_name: Option<String>,
    pub device_model: Option<String>,
    pub app_version: Option<String>,
    pub last_seen_at: Option<DateTime<Utc>>,
    pub expires_at: DateTime<Utc>,
    pub refresh_expires_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub is_current: bool,
}

impl SessionResponse {
    pub fn from_view(s: marquee_core::SessionView, is_current: bool) -> Self {
        Self {
            id: s.id,
            user_id: s.user_id,
            ip_address: s.ip_address,
            user_agent: s.user_agent,
            auth_provider: s.auth_provider,
            client_kind: s.client_kind,
            device_name: s.device_name,
            device_model: s.device_model,
            app_version: s.app_version,
            last_seen_at: s.last_seen_at,
            expires_at: s.expires_at,
            refresh_expires_at: s.refresh_expires_at,
            created_at: s.created_at,
            is_current,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RevokeSessionsResponse {
    pub revoked: u64,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct AuditLogsQuery {
    pub user_id: Option<Uuid>,
    pub event_type: Option<String>,
    pub page: Option<u64>,
    pub page_size: Option<u64>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AuditLogResponse {
    pub id: AuditLogId,
    pub user_id: Option<String>,
    pub event_type: String,
    pub provider: Option<String>,
    pub ip_address: Option<String>,
    pub user_agent: Option<String>,
    pub details: Option<Value>,
    pub created_at: DateTime<Utc>,
}

impl From<AuditLogView> for AuditLogResponse {
    fn from(v: AuditLogView) -> Self {
        Self {
            id: v.id,
            user_id: v.user_id,
            event_type: v.event_type,
            provider: v.provider,
            ip_address: v.ip_address,
            user_agent: v.user_agent,
            details: v.details,
            created_at: v.created_at,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AuditLogPageDto {
    pub items: Vec<AuditLogResponse>,
    pub total: u64,
    pub page: u64,
    pub page_size: u64,
    pub has_more: bool,
}

impl From<AuditLogPageResponse> for AuditLogPageDto {
    fn from(p: AuditLogPageResponse) -> Self {
        Self {
            items: p.items.into_iter().map(Into::into).collect(),
            total: p.total,
            page: p.page,
            page_size: p.page_size,
            has_more: p.has_more,
        }
    }
}

#[utoipa::path(
    get,
    path = "/security/sessions",
    tag = "Security",
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "List current user's active sessions", body = [SessionResponse]),
        (status = 403, description = "Session authentication required", body = ErrorEnvelope)
    )
)]
async fn list_sessions(
    State(state): State<Arc<ServerState>>,
    jar: CookieJar,
    SessionUser(principal): SessionUser,
) -> Result<Json<Vec<SessionResponse>>, ApiError> {
    let rows = state
        .runtime
        .iam
        .list_user_sessions(principal.user_id)
        .await?;
    let current_sid = if let Some(ref hash) = principal.session_token_hash {
        state
            .runtime
            .iam
            .session_id_for_token_hash(hash)
            .await?
    } else if let Some(cookie) = jar.get(SESSION_COOKIE_NAME) {
        state
            .runtime
            .iam
            .session_id_for_token(cookie.value())
            .await?
    } else {
        None
    };
    Ok(Json(
        rows.into_iter()
            .map(|s| {
                let is_current = current_sid == Some(s.id);
                SessionResponse::from_view(s, is_current)
            })
            .collect(),
    ))
}

#[utoipa::path(
    post,
    path = "/security/sessions/revoke-others",
    tag = "Security",
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Other sessions revoked", body = RevokeSessionsResponse),
        (status = 403, description = "Session authentication required", body = ErrorEnvelope)
    )
)]
async fn revoke_other_sessions(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    jar: CookieJar,
    SessionUser(principal): SessionUser,
) -> Result<Json<RevokeSessionsResponse>, ApiError> {
    let current_sid = if let Some(ref hash) = principal.session_token_hash {
        state
            .runtime
            .iam
            .session_id_for_token_hash(hash)
            .await?
    } else if let Some(cookie) = jar.get(SESSION_COOKIE_NAME) {
        state
            .runtime
            .iam
            .session_id_for_token(cookie.value())
            .await?
    } else {
        None
    };
    let revoked = state
        .runtime
        .iam
        .revoke_other_sessions(principal.user_id, current_sid, ctx.audit_context())
        .await?;
    Ok(Json(RevokeSessionsResponse { revoked }))
}

#[utoipa::path(
    delete,
    path = "/security/sessions/{id}",
    tag = "Security",
    params(("id" = SessionId, Path, description = "Session UUID")),
    security(("CookieAuth" = [])),
    responses(
        (status = 204, description = "Session revoked"),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn revoke_session(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionUser(principal): SessionUser,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let owner_scope = if principal.has_permission("system.users") {
        None
    } else {
        Some(principal.user_id)
    };
    state
        .runtime
        .iam
        .revoke_session_with_actor_permissions(
            SessionId::new(id),
            owner_scope,
            Some(principal.user_id),
            Some(&principal.permissions),
            ctx.audit_context(),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    get,
    path = "/security/audit-logs",
    tag = "Security",
    params(AuditLogsQuery),
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Paginated security audit logs", body = AuditLogPageDto),
        (status = 403, description = "Requires interactive session with system.audit permission", body = ErrorEnvelope)
    )
)]
async fn list_audit_logs(
    State(state): State<Arc<ServerState>>,
    SessionUser(principal): SessionUser,
    Query(q): Query<AuditLogsQuery>,
) -> Result<Json<AuditLogPageDto>, ApiError> {
    principal.require_permission("system.audit")?;
    let page = state
        .runtime
        .iam
        .list_audit_logs(AuditLogFilter {
            user_id: q.user_id.map(UserId::new),
            event_type: q.event_type,
            page: q.page,
            page_size: q.page_size,
        })
        .await?;
    Ok(Json(page.into()))
}

pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(list_api_keys, create_api_key))
        .routes(routes!(update_api_key, delete_api_key))
        .routes(routes!(list_sessions))
        .routes(routes!(revoke_other_sessions))
        .routes(routes!(revoke_session))
        .routes(routes!(list_audit_logs))
}
