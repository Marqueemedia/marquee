//! Admin HTTP routes managing pluggable streaming activity monitors (`/activity-monitors/*`).
//!
//! Owns thin Axum handlers and `utoipa` DTOs delegating CRUD and connection testing to
//! `marquee-core::activity_monitors`. Does *not* own live stream/history proxying (`activity.rs`).
//! Invariants: every route requires `system.settings`; API tokens are wrapped in `SecretString`
//! and never returned in responses or `Debug` output.

use std::fmt;
use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::{ActivityMonitorView, SaveActivityMonitorInput};
use marquee_domain::{ActivityMonitorId, ActivityMonitorType};
use marquee_integrations::activity_monitors::{
    ActivityMonitorCapabilities, MonitorConnectionTestResult,
};
use marquee_integrations::http::redact_url_secrets;

use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{RequireSystemSettings, ServerState};

fn default_true() -> bool {
    true
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ActivityMonitorResponse {
    pub id: ActivityMonitorId,
    pub name: String,
    pub monitor_type: ActivityMonitorType,
    pub capabilities: ActivityMonitorCapabilities,
    pub base_url: String,
    pub has_api_token: bool,
    pub allow_insecure_tls: bool,
    pub enabled: bool,
    pub server_name: Option<String>,
    pub server_version: Option<String>,
    pub last_status: Option<String>,
    pub last_error: Option<String>,
    pub last_checked_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<ActivityMonitorView> for ActivityMonitorResponse {
    fn from(v: ActivityMonitorView) -> Self {
        Self {
            id: v.id,
            name: v.name,
            monitor_type: v.monitor_type,
            capabilities: v.capabilities,
            base_url: v.base_url,
            has_api_token: v.has_api_token,
            allow_insecure_tls: v.allow_insecure_tls,
            enabled: v.enabled,
            server_name: v.server_name,
            server_version: v.server_version,
            last_status: v.last_status,
            last_error: v.last_error,
            last_checked_at: v.last_checked_at,
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Deserialize, ToSchema)]
pub struct SaveActivityMonitorBody {
    /// Optional existing monitor ID (used by `POST /activity-monitors/test` to reuse saved
    /// credentials only when the URL origin is unchanged).
    #[serde(default)]
    pub id: Option<ActivityMonitorId>,
    pub name: String,
    pub monitor_type: ActivityMonitorType,
    pub base_url: String,
    #[schema(value_type = Option<String>)]
    pub api_token: Option<SecretString>,
    #[serde(default)]
    pub allow_insecure_tls: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl fmt::Debug for SaveActivityMonitorBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SaveActivityMonitorBody")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("monitor_type", &self.monitor_type)
            .field("base_url", &redact_url_secrets(&self.base_url))
            .field("api_token", &self.api_token.as_ref().map(|_| "[REDACTED]"))
            .field("allow_insecure_tls", &self.allow_insecure_tls)
            .field("enabled", &self.enabled)
            .finish()
    }
}

impl From<SaveActivityMonitorBody> for SaveActivityMonitorInput {
    fn from(b: SaveActivityMonitorBody) -> Self {
        Self {
            name: b.name,
            monitor_type: b.monitor_type,
            base_url: b.base_url,
            api_token: b.api_token,
            allow_insecure_tls: b.allow_insecure_tls,
            enabled: b.enabled,
        }
    }
}

#[utoipa::path(
    get,
    path = "/activity-monitors",
    tag = "ActivityMonitors",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Configured streaming activity monitors", body = [ActivityMonitorResponse]),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Missing system.settings permission", body = ErrorEnvelope)
    )
)]
async fn list_activity_monitors(
    State(state): State<Arc<ServerState>>,
    _principal: RequireSystemSettings,
) -> Result<Json<Vec<ActivityMonitorResponse>>, ApiError> {
    let items = state.runtime.activity_monitors.list().await?;
    Ok(Json(items.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/activity-monitors",
    tag = "ActivityMonitors",
    request_body = SaveActivityMonitorBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Activity monitor created", body = ActivityMonitorResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Missing system.settings permission", body = ErrorEnvelope),
        (status = 409, description = "Duplicate monitor name", body = ErrorEnvelope)
    )
)]
async fn create_activity_monitor(
    State(state): State<Arc<ServerState>>,
    _principal: RequireSystemSettings,
    JsonObject(body): JsonObject<SaveActivityMonitorBody>,
) -> Result<(StatusCode, Json<ActivityMonitorResponse>), ApiError> {
    let created = state.runtime.activity_monitors.create(body.into()).await?;
    Ok((StatusCode::CREATED, Json(created.into())))
}

#[utoipa::path(
    post,
    path = "/activity-monitors/test",
    tag = "ActivityMonitors",
    request_body = SaveActivityMonitorBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Connection succeeded", body = MonitorConnectionTestResult),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Missing system.settings permission", body = ErrorEnvelope),
        (status = 404, description = "Referenced existing monitor not found", body = ErrorEnvelope),
        (status = 502, description = "Upstream connection failed", body = ErrorEnvelope)
    )
)]
async fn test_unsaved_activity_monitor(
    State(state): State<Arc<ServerState>>,
    _principal: RequireSystemSettings,
    JsonObject(body): JsonObject<SaveActivityMonitorBody>,
) -> Result<Json<MonitorConnectionTestResult>, ApiError> {
    let existing_id = body.id;
    let res = state
        .runtime
        .activity_monitors
        .test_unsaved(existing_id, body.into())
        .await?;
    Ok(Json(res))
}

#[utoipa::path(
    get,
    path = "/activity-monitors/{id}",
    tag = "ActivityMonitors",
    params(("id" = String, Path, description = "Activity monitor ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Activity monitor details", body = ActivityMonitorResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Missing system.settings permission", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn get_activity_monitor(
    State(state): State<Arc<ServerState>>,
    _principal: RequireSystemSettings,
    Path(id): Path<ActivityMonitorId>,
) -> Result<Json<ActivityMonitorResponse>, ApiError> {
    let item = state.runtime.activity_monitors.get(id).await?;
    Ok(Json(item.into()))
}

#[utoipa::path(
    put,
    path = "/activity-monitors/{id}",
    tag = "ActivityMonitors",
    params(("id" = String, Path, description = "Activity monitor ID")),
    request_body = SaveActivityMonitorBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Activity monitor updated", body = ActivityMonitorResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Missing system.settings permission", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 409, description = "Duplicate monitor name", body = ErrorEnvelope)
    )
)]
async fn update_activity_monitor(
    State(state): State<Arc<ServerState>>,
    _principal: RequireSystemSettings,
    Path(id): Path<ActivityMonitorId>,
    JsonObject(body): JsonObject<SaveActivityMonitorBody>,
) -> Result<Json<ActivityMonitorResponse>, ApiError> {
    let updated = state
        .runtime
        .activity_monitors
        .update(id, body.into())
        .await?;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    delete,
    path = "/activity-monitors/{id}",
    tag = "ActivityMonitors",
    params(("id" = String, Path, description = "Activity monitor ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Activity monitor deleted"),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Missing system.settings permission", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn delete_activity_monitor(
    State(state): State<Arc<ServerState>>,
    _principal: RequireSystemSettings,
    Path(id): Path<ActivityMonitorId>,
) -> Result<StatusCode, ApiError> {
    state.runtime.activity_monitors.delete(id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/activity-monitors/{id}/test",
    tag = "ActivityMonitors",
    params(("id" = String, Path, description = "Activity monitor ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Connection succeeded", body = MonitorConnectionTestResult),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Missing system.settings permission", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 502, description = "Upstream connection failed", body = ErrorEnvelope)
    )
)]
async fn test_activity_monitor(
    State(state): State<Arc<ServerState>>,
    _principal: RequireSystemSettings,
    Path(id): Path<ActivityMonitorId>,
) -> Result<Json<MonitorConnectionTestResult>, ApiError> {
    let res = state.runtime.activity_monitors.test_connection(id).await?;
    Ok(Json(res))
}

pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(list_activity_monitors, create_activity_monitor))
        .routes(routes!(test_unsaved_activity_monitor))
        .routes(routes!(
            get_activity_monitor,
            update_activity_monitor,
            delete_activity_monitor
        ))
        .routes(routes!(test_activity_monitor))
}
