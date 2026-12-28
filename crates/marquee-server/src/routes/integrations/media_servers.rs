//! Media server HTTP routes (`/media-servers/*`) and Plex PIN discovery flow.
//!
//! Owns thin Axum handlers and `utoipa` DTOs delegating CRUD, connectivity tests, Plex PIN
//! auth polling, and library refresh triggers to `marquee-core::media_servers`.
//! Does *not* own notification channels (`notifications.rs`) or external HTTP adapters (`marquee-integrations`).
//! Invariants: configuration/test endpoints require `system.settings`; refreshes require `library.manage`;
//! Plex PIN creation/polling require an interactive `SessionUser` with `system.settings`.

use std::fmt;
use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::{MediaServerRefreshOutcome, MediaServerView, SaveMediaServerInput};
use marquee_domain::{MediaServerId, MediaServerType};
use marquee_integrations::http::redact_url_secrets;
use marquee_integrations::media_servers::plex_discovery::{
    PlexDiscoveryPollResponse, PlexPinResponse,
};
use marquee_integrations::{MediaServerEvent, MediaServerTestResult, PathMapping};

use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{
    RequireLibraryManage, RequireSystemSettings, ServerState, SessionUser,
};
use crate::proxy::RequestContext;

fn default_true() -> bool {
    true
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MediaServerResponse {
    pub id: MediaServerId,
    pub name: String,
    pub server_type: MediaServerType,
    pub base_url: String,
    pub has_api_token: bool,
    pub allow_insecure_tls: bool,
    pub enabled: bool,
    pub notify_on_import: bool,
    pub notify_on_upgrade: bool,
    pub notify_on_rename: bool,
    pub notify_on_delete: bool,
    #[serde(default)]
    pub tag_ids: Vec<marquee_domain::TagId>,
    pub path_mappings: Vec<PathMapping>,
    pub server_name: Option<String>,
    pub server_version: Option<String>,
    pub machine_id: Option<String>,
    pub last_status: Option<String>,
    pub last_error: Option<String>,
    pub last_synced_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<MediaServerView> for MediaServerResponse {
    fn from(v: MediaServerView) -> Self {
        Self {
            id: v.id,
            name: v.name,
            server_type: v.server_type,
            base_url: v.base_url,
            has_api_token: v.has_api_token,
            allow_insecure_tls: v.allow_insecure_tls,
            enabled: v.enabled,
            notify_on_import: v.notify_on_import,
            notify_on_upgrade: v.notify_on_upgrade,
            notify_on_rename: v.notify_on_rename,
            notify_on_delete: v.notify_on_delete,
            tag_ids: v.tag_ids,
            path_mappings: v.path_mappings,
            server_name: v.server_name,
            server_version: v.server_version,
            machine_id: v.machine_id,
            last_status: v.last_status,
            last_error: v.last_error,
            last_synced_at: v.last_synced_at,
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Deserialize, ToSchema)]
pub struct SaveMediaServerBody {
    /// Optional existing media server ID (used by `POST /media-servers/test` to reuse stored credentials when origin is unchanged).
    #[serde(default)]
    pub id: Option<MediaServerId>,
    pub name: String,
    pub server_type: MediaServerType,
    pub base_url: String,
    #[schema(value_type = Option<String>)]
    pub api_token: Option<SecretString>,
    #[schema(value_type = Option<String>)]
    pub plex_discovery_token: Option<SecretString>,
    pub plex_machine_id: Option<String>,
    #[serde(default)]
    pub allow_insecure_tls: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub notify_on_import: bool,
    #[serde(default = "default_true")]
    pub notify_on_upgrade: bool,
    #[serde(default = "default_true")]
    pub notify_on_rename: bool,
    #[serde(default = "default_true")]
    pub notify_on_delete: bool,
    #[serde(default)]
    pub tag_ids: Vec<marquee_domain::TagId>,
    #[serde(default)]
    pub path_mappings: Vec<PathMapping>,
}

impl fmt::Debug for SaveMediaServerBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SaveMediaServerBody")
            .field("name", &self.name)
            .field("server_type", &self.server_type)
            .field("base_url", &redact_url_secrets(&self.base_url))
            .field("api_token", &self.api_token.as_ref().map(|_| "[REDACTED]"))
            .field(
                "plex_discovery_token",
                &self.plex_discovery_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("plex_machine_id", &self.plex_machine_id)
            .finish_non_exhaustive()
    }
}

impl From<SaveMediaServerBody> for SaveMediaServerInput {
    fn from(b: SaveMediaServerBody) -> Self {
        Self {
            name: b.name,
            server_type: b.server_type,
            base_url: b.base_url,
            api_token: b.api_token,
            plex_discovery_token: b.plex_discovery_token,
            plex_machine_id: b.plex_machine_id,
            allow_insecure_tls: b.allow_insecure_tls,
            enabled: b.enabled,
            notify_on_import: b.notify_on_import,
            notify_on_upgrade: b.notify_on_upgrade,
            notify_on_rename: b.notify_on_rename,
            notify_on_delete: b.notify_on_delete,
            tag_ids: b.tag_ids,
            path_mappings: b.path_mappings,
        }
    }
}

fn body_has_plex_discovery_token(body: &SaveMediaServerBody) -> bool {
    use secrecy::ExposeSecret;
    body.plex_discovery_token
        .as_ref()
        .is_some_and(|s| !s.expose_secret().trim().is_empty())
}

async fn validate_refresh_path(
    state: &ServerState,
    principal: &marquee_core::AuthPrincipal,
    raw_path: Option<&str>,
) -> Result<Option<String>, ApiError> {
    let Some(p) = raw_path.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if p.chars().count() > 4096 {
        return Err(ApiError::validation(
            "path",
            "Refresh path must be at most 4096 characters",
        ));
    }
    if p.chars().any(char::is_control) {
        return Err(ApiError::validation(
            "path",
            "Refresh path must not contain control characters",
        ));
    }
    if p.split(['/', '\\']).any(|seg| seg == "..") {
        return Err(ApiError::validation(
            "path",
            "Refresh path must not contain '..' path traversal components",
        ));
    }
    if !principal.has_permission("system.settings") {
        state
            .runtime
            .ensure_path_within_configured_roots(
                principal,
                std::path::Path::new(p),
                "Refresh path must reside within a configured library root folder",
            )
            .await?;
    }
    Ok(Some(p.to_string()))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct RefreshMediaServerBody {
    pub path: Option<String>,
    pub event: Option<MediaServerEvent>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MediaServerRefreshOutcomeResponse {
    pub server_id: MediaServerId,
    pub server_name: String,
    pub ok: bool,
    pub message: String,
}

impl From<MediaServerRefreshOutcome> for MediaServerRefreshOutcomeResponse {
    fn from(v: MediaServerRefreshOutcome) -> Self {
        Self {
            server_id: v.server_id,
            server_name: v.server_name,
            ok: v.ok,
            message: v.message,
        }
    }
}

#[utoipa::path(
    get,
    path = "/media-servers",
    tag = "MediaServers",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "List configured media servers", body = [MediaServerResponse]))
)]
async fn list_media_servers(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(_principal): RequireSystemSettings,
) -> Result<Json<Vec<MediaServerResponse>>, ApiError> {
    let rows = state.runtime.media_servers.list().await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/media-servers",
    tag = "MediaServers",
    request_body = SaveMediaServerBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 201, description = "Media server created", body = MediaServerResponse))
)]
async fn create_media_server(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Json(body): Json<SaveMediaServerBody>,
) -> Result<(StatusCode, Json<MediaServerResponse>), ApiError> {
    if body_has_plex_discovery_token(&body) {
        principal.require_session()?;
    }
    if body.tag_ids.len() > 100 {
        return Err(ApiError::validation(
            "tag_ids",
            "tag_ids cannot exceed 100 items",
        ));
    }
    let uid = principal.user_id.to_string();
    let saved = state
        .runtime
        .media_servers
        .create(body.into(), Some(&uid))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "integration.media_server_created",
            None,
            &ctx,
            json!({
                "id": saved.id.as_i64(),
                "name": saved.name,
                "server_type": saved.server_type,
                "base_url": saved.base_url,
            }),
        )
        .await;
    Ok((StatusCode::CREATED, Json(saved.into())))
}

#[utoipa::path(
    get,
    path = "/media-servers/{id}",
    tag = "MediaServers",
    params(("id" = MediaServerId, Path, description = "Media server ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Media server detail", body = MediaServerResponse),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn get_media_server(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(_principal): RequireSystemSettings,
    Path(id): Path<i64>,
) -> Result<Json<MediaServerResponse>, ApiError> {
    let row = state
        .runtime
        .media_servers
        .get(MediaServerId::new(id))
        .await?;
    Ok(Json(row.into()))
}

#[utoipa::path(
    patch,
    path = "/media-servers/{id}",
    tag = "MediaServers",
    params(("id" = MediaServerId, Path, description = "Media server ID")),
    request_body = SaveMediaServerBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Media server updated", body = MediaServerResponse))
)]
async fn update_media_server(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
    Json(body): Json<SaveMediaServerBody>,
) -> Result<Json<MediaServerResponse>, ApiError> {
    if body_has_plex_discovery_token(&body) {
        principal.require_session()?;
    }
    if body.tag_ids.len() > 100 {
        return Err(ApiError::validation(
            "tag_ids",
            "tag_ids cannot exceed 100 items",
        ));
    }
    let uid = principal.user_id.to_string();
    let updated = state
        .runtime
        .media_servers
        .update(MediaServerId::new(id), body.into(), Some(&uid))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "integration.media_server_updated",
            None,
            &ctx,
            json!({
                "id": updated.id.as_i64(),
                "name": updated.name,
                "server_type": updated.server_type,
                "base_url": updated.base_url,
                "enabled": updated.enabled,
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    delete,
    path = "/media-servers/{id}",
    tag = "MediaServers",
    params(("id" = MediaServerId, Path, description = "Media server ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 204, description = "Media server deleted"))
)]
async fn delete_media_server(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    state
        .runtime
        .media_servers
        .delete(MediaServerId::new(id))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "integration.media_server_deleted",
            None,
            &ctx,
            json!({ "id": id }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/media-servers/{id}/test",
    tag = "MediaServers",
    params(("id" = MediaServerId, Path, description = "Media server ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Media server connection test result", body = MediaServerTestResult))
)]
async fn test_media_server(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
) -> Result<Json<MediaServerTestResult>, ApiError> {
    state
        .check_ops_rate_limit("integration.media_server_test", principal.user_id)
        .await?;
    let res = state
        .runtime
        .media_servers
        .test_connection(MediaServerId::new(id))
        .await;
    state
        .record_audit(
            Some(principal.user_id),
            "integration.media_server_tested",
            None,
            &ctx,
            json!({ "id": id, "unsaved": false, "ok": res.is_ok() }),
        )
        .await;
    Ok(Json(res?))
}

#[utoipa::path(
    post,
    path = "/media-servers/test",
    tag = "MediaServers",
    request_body = SaveMediaServerBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Unsaved media server test result", body = MediaServerTestResult))
)]
async fn test_unsaved_media_server(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Json(body): Json<SaveMediaServerBody>,
) -> Result<Json<MediaServerTestResult>, ApiError> {
    if body_has_plex_discovery_token(&body) {
        principal.require_session()?;
    }
    state
        .check_ops_rate_limit("integration.media_server_test", principal.user_id)
        .await?;
    let uid = principal.user_id.to_string();
    let existing_id = body.id;
    let server_type = body.server_type;
    let res = state
        .runtime
        .media_servers
        .test_unsaved(body.into(), existing_id, Some(&uid))
        .await;
    state
        .record_audit(
            Some(principal.user_id),
            "integration.media_server_tested",
            None,
            &ctx,
            json!({
                "id": existing_id.map(|i| i.as_i64()),
                "server_type": server_type,
                "unsaved": true,
                "ok": res.is_ok(),
            }),
        )
        .await;
    Ok(Json(res?))
}

#[utoipa::path(
    post,
    path = "/media-servers/{id}/refresh",
    tag = "MediaServers",
    params(("id" = MediaServerId, Path, description = "Media server ID")),
    request_body = Option<RefreshMediaServerBody>,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Media server refresh outcome", body = MediaServerRefreshOutcomeResponse))
)]
async fn refresh_media_server(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Path(id): Path<i64>,
    body: Option<Json<Option<RefreshMediaServerBody>>>,
) -> Result<Json<MediaServerRefreshOutcomeResponse>, ApiError> {
    state
        .check_ops_rate_limit("integration.media_server_refresh", principal.user_id)
        .await?;
    let (raw_path, event) = match body {
        Some(Json(Some(b))) => (b.path, b.event.unwrap_or(MediaServerEvent::Import)),
        _ => (None, MediaServerEvent::Import),
    };
    let path = validate_refresh_path(&state, &principal, raw_path.as_deref()).await?;
    let outcome = state
        .runtime
        .media_servers
        .refresh_server(MediaServerId::new(id), path.as_deref(), event)
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "integration.media_server_refreshed",
            None,
            &ctx,
            json!({ "id": id, "event": event, "ok": outcome.ok, "targeted": path.is_some() }),
        )
        .await;
    Ok(Json(outcome.into()))
}

#[utoipa::path(
    post,
    path = "/media-servers/refresh-all",
    tag = "MediaServers",
    request_body = Option<RefreshMediaServerBody>,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "All media servers refreshed", body = [MediaServerRefreshOutcomeResponse]))
)]
async fn refresh_all_media_servers(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    body: Option<Json<Option<RefreshMediaServerBody>>>,
) -> Result<Json<Vec<MediaServerRefreshOutcomeResponse>>, ApiError> {
    state
        .check_ops_rate_limit("integration.media_server_refresh", principal.user_id)
        .await?;
    let (raw_path, event) = match body {
        Some(Json(Some(b))) => (b.path, b.event.unwrap_or(MediaServerEvent::Import)),
        _ => (None, MediaServerEvent::Import),
    };
    let path = validate_refresh_path(&state, &principal, raw_path.as_deref()).await?;
    let outcomes = state
        .runtime
        .media_servers
        .refresh_all(path.as_deref(), event)
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "integration.media_server_refreshed_all",
            None,
            &ctx,
            json!({ "event": event, "count": outcomes.len(), "targeted": path.is_some() }),
        )
        .await;
    Ok(Json(outcomes.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/media-servers/plex/pin",
    tag = "MediaServers",
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Plex PIN created for server discovery", body = PlexPinResponse),
        (status = 403, description = "Requires interactive session with system.settings", body = crate::error::ErrorEnvelope),
        (status = 503, description = "Upstream Plex.tv service unavailable", body = crate::error::ErrorEnvelope)
    )
)]
async fn create_plex_pin(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionUser(principal): SessionUser,
) -> Result<Json<PlexPinResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    state
        .check_ops_rate_limit("integration.media_server_plex_pin", principal.user_id)
        .await?;
    let uid = principal.user_id.to_string();
    let pin = state.runtime.media_servers.create_plex_pin(&uid).await?;
    state
        .record_audit(
            Some(principal.user_id),
            "integration.media_server_plex_pin_created",
            Some("plex"),
            &ctx,
            json!({ "pin_id": pin.pin_id }),
        )
        .await;
    Ok(Json(pin))
}

#[utoipa::path(
    post,
    path = "/media-servers/plex/pin/{pin_id}",
    tag = "MediaServers",
    params(("pin_id" = i64, Path, description = "Plex PIN ID")),
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Plex PIN poll status and discovered servers", body = PlexDiscoveryPollResponse),
        (status = 403, description = "Requires interactive session with system.settings or PIN belongs to another user", body = crate::error::ErrorEnvelope),
        (status = 404, description = "Plex PIN is unknown, expired, or already consumed", body = crate::error::ErrorEnvelope),
        (status = 503, description = "Upstream Plex.tv service unavailable", body = crate::error::ErrorEnvelope)
    )
)]
async fn poll_plex_pin(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionUser(principal): SessionUser,
    Path(pin_id): Path<i64>,
) -> Result<Json<PlexDiscoveryPollResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    state
        .check_interactive_rate_limit("integration.media_server_plex_pin", principal.user_id)
        .await?;
    let uid = principal.user_id.to_string();
    let res = state
        .runtime
        .media_servers
        .poll_plex_pin(&uid, pin_id)
        .await?;
    let authenticated = matches!(res, PlexDiscoveryPollResponse::Authenticated { .. });
    if authenticated {
        state
            .record_audit(
                Some(principal.user_id),
                "integration.media_server_plex_pin_authenticated",
                Some("plex"),
                &ctx,
                json!({ "pin_id": pin_id }),
            )
            .await;
    }
    Ok(Json(res))
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(list_media_servers, create_media_server))
        .routes(routes!(test_unsaved_media_server))
        .routes(routes!(refresh_all_media_servers))
        .routes(routes!(create_plex_pin))
        .routes(routes!(poll_plex_pin))
        .routes(routes!(
            get_media_server,
            update_media_server,
            delete_media_server
        ))
        .routes(routes!(test_media_server))
        .routes(routes!(refresh_media_server))
}
