//! Media server and notification channel HTTP routes (`/media-servers/*`, `/notifications/*`).
//!
//! Delegates CRUD, connectivity tests, Plex PIN auth flow, and library refresh triggers to
//! `marquee-core::media_servers` and `marquee-core::notifications`.
//! Invariants: configuration/test endpoints require `system.settings`; refreshes require `library.manage`;
//! Plex PIN creation/polling require an interactive `SessionUser` with `system.settings`;
//! `custom_script` notification channels require an interactive effective-`Admin` session
//! (`require_admin_session`, rejecting API keys and non-Admin `system.settings` delegates).

use std::fmt;
use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::{
    MediaServerRefreshOutcome, MediaServerView, NotificationChannelView, SaveMediaServerInput,
    SaveNotificationChannelInput,
};
use marquee_domain::{
    MediaServerId, MediaServerType, NotificationChannelId, NotificationChannelType,
};
use marquee_integrations::media_servers::plex_discovery::{
    PlexDiscoveryPollResponse, PlexPinResponse,
};
use marquee_integrations::{
    ChannelPublicConfig, ChannelSecretConfig, MediaServerEvent, MediaServerTestResult, PathMapping,
};

use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{AuthUser, ServerState, SessionUser};
use crate::middleware::{RequireLibraryManage, RequireSystemSettings};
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
    pub path_mappings: Vec<PathMapping>,
}

impl fmt::Debug for SaveMediaServerBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SaveMediaServerBody")
            .field("name", &self.name)
            .field("server_type", &self.server_type)
            .field("base_url", &self.base_url)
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
            api_token: b.api_token.map(|s| s.expose_secret().to_string()),
            plex_discovery_token: b
                .plex_discovery_token
                .map(|s| s.expose_secret().to_string()),
            plex_machine_id: b.plex_machine_id,
            allow_insecure_tls: b.allow_insecure_tls,
            enabled: b.enabled,
            notify_on_import: b.notify_on_import,
            notify_on_upgrade: b.notify_on_upgrade,
            notify_on_rename: b.notify_on_rename,
            notify_on_delete: b.notify_on_delete,
            path_mappings: b.path_mappings,
        }
    }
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

#[derive(Debug, Serialize, ToSchema)]
pub struct NotificationChannelResponse {
    pub id: NotificationChannelId,
    pub name: String,
    pub channel_type: NotificationChannelType,
    pub enabled: bool,
    pub allow_insecure_tls: bool,
    pub on_grab: bool,
    pub on_import: bool,
    pub on_upgrade: bool,
    pub on_rename: bool,
    pub on_delete: bool,
    pub on_download_failed: bool,
    pub on_health_issue: bool,
    pub on_request_pending: bool,
    pub on_request_approved: bool,
    pub on_request_declined: bool,
    pub on_request_available: bool,
    pub config: ChannelPublicConfig,
    pub has_webhook_url: bool,
    pub has_token: bool,
    pub has_user_key: bool,
    pub has_signing_secret: bool,
    pub has_apprise_urls: bool,
    pub has_apprise_config_key: bool,
    pub last_status: Option<String>,
    pub last_error: Option<String>,
    pub last_sent_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<NotificationChannelView> for NotificationChannelResponse {
    fn from(v: NotificationChannelView) -> Self {
        Self {
            id: v.id,
            name: v.name,
            channel_type: v.channel_type,
            enabled: v.enabled,
            allow_insecure_tls: v.allow_insecure_tls,
            on_grab: v.on_grab,
            on_import: v.on_import,
            on_upgrade: v.on_upgrade,
            on_rename: v.on_rename,
            on_delete: v.on_delete,
            on_download_failed: v.on_download_failed,
            on_health_issue: v.on_health_issue,
            on_request_pending: v.on_request_pending,
            on_request_approved: v.on_request_approved,
            on_request_declined: v.on_request_declined,
            on_request_available: v.on_request_available,
            config: v.config,
            has_webhook_url: v.has_webhook_url,
            has_token: v.has_token,
            has_user_key: v.has_user_key,
            has_signing_secret: v.has_signing_secret,
            has_apprise_urls: v.has_apprise_urls,
            has_apprise_config_key: v.has_apprise_config_key,
            last_status: v.last_status,
            last_error: v.last_error,
            last_sent_at: v.last_sent_at,
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Default, Deserialize, ToSchema)]
pub struct ChannelSecretBody {
    #[schema(value_type = Option<String>)]
    pub webhook_url: Option<SecretString>,
    #[schema(value_type = Option<String>)]
    pub token: Option<SecretString>,
    #[schema(value_type = Option<String>)]
    pub user_key: Option<SecretString>,
    #[schema(value_type = Option<String>)]
    pub signing_secret: Option<SecretString>,
    #[schema(value_type = Option<String>)]
    pub apprise_urls: Option<SecretString>,
    #[schema(value_type = Option<String>)]
    pub apprise_config_key: Option<SecretString>,
}

impl fmt::Debug for ChannelSecretBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChannelSecretBody")
            .field(
                "webhook_url",
                &self.webhook_url.as_ref().map(|_| "[REDACTED]"),
            )
            .field("token", &self.token.as_ref().map(|_| "[REDACTED]"))
            .field("user_key", &self.user_key.as_ref().map(|_| "[REDACTED]"))
            .field(
                "signing_secret",
                &self.signing_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "apprise_urls",
                &self.apprise_urls.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "apprise_config_key",
                &self.apprise_config_key.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

impl From<ChannelSecretBody> for ChannelSecretConfig {
    fn from(s: ChannelSecretBody) -> Self {
        Self {
            webhook_url: s.webhook_url.map(|v| v.expose_secret().to_string()),
            token: s.token.map(|v| v.expose_secret().to_string()),
            user_key: s.user_key.map(|v| v.expose_secret().to_string()),
            signing_secret: s.signing_secret.map(|v| v.expose_secret().to_string()),
            apprise_urls: s.apprise_urls.map(|v| v.expose_secret().to_string()),
            apprise_config_key: s.apprise_config_key.map(|v| v.expose_secret().to_string()),
        }
    }
}

#[derive(Deserialize, ToSchema)]
pub struct SaveNotificationChannelBody {
    /// Optional existing notification channel ID (used by `POST /notifications/test` to reuse stored credentials when origin is unchanged).
    #[serde(default)]
    pub id: Option<NotificationChannelId>,
    pub name: String,
    pub channel_type: NotificationChannelType,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub allow_insecure_tls: bool,
    #[serde(default)]
    pub on_grab: bool,
    #[serde(default = "default_true")]
    pub on_import: bool,
    #[serde(default = "default_true")]
    pub on_upgrade: bool,
    #[serde(default)]
    pub on_rename: bool,
    #[serde(default)]
    pub on_delete: bool,
    #[serde(default = "default_true")]
    pub on_download_failed: bool,
    #[serde(default = "default_true")]
    pub on_health_issue: bool,
    #[serde(default)]
    pub on_request_pending: bool,
    #[serde(default)]
    pub on_request_approved: bool,
    #[serde(default)]
    pub on_request_declined: bool,
    #[serde(default)]
    pub on_request_available: bool,
    #[serde(default)]
    pub config: ChannelPublicConfig,
    pub secrets: Option<ChannelSecretBody>,
}

impl From<SaveNotificationChannelBody> for SaveNotificationChannelInput {
    fn from(b: SaveNotificationChannelBody) -> Self {
        Self {
            name: b.name,
            channel_type: b.channel_type,
            enabled: b.enabled,
            allow_insecure_tls: b.allow_insecure_tls,
            on_grab: b.on_grab,
            on_import: b.on_import,
            on_upgrade: b.on_upgrade,
            on_rename: b.on_rename,
            on_delete: b.on_delete,
            on_download_failed: b.on_download_failed,
            on_health_issue: b.on_health_issue,
            on_request_pending: b.on_request_pending,
            on_request_approved: b.on_request_approved,
            on_request_declined: b.on_request_declined,
            on_request_available: b.on_request_available,
            config: b.config,
            secrets: b.secrets.map(Into::into),
        }
    }
}

// ---------------------------------------------------------------------------
// Media Servers
// ---------------------------------------------------------------------------

#[utoipa::path(
    get,
    path = "/media-servers",
    tag = "MediaServers",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "List configured media servers", body = [MediaServerResponse]))
)]
async fn list_media_servers(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<Vec<MediaServerResponse>>, ApiError> {
    principal.require_permission("system.settings")?;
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
    principal.require_permission("system.settings")?;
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
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<MediaServerResponse>, ApiError> {
    principal.require_permission("system.settings")?;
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
    principal.require_permission("system.settings")?;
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
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("system.settings")?;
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
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<MediaServerTestResult>, ApiError> {
    principal.require_permission("system.settings")?;
    let res = state
        .runtime
        .media_servers
        .test_connection(MediaServerId::new(id))
        .await?;
    Ok(Json(res))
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
    RequireSystemSettings(principal): RequireSystemSettings,
    Json(body): Json<SaveMediaServerBody>,
) -> Result<Json<MediaServerTestResult>, ApiError> {
    principal.require_permission("system.settings")?;
    let uid = principal.user_id.to_string();
    let existing_id = body.id;
    let res = state
        .runtime
        .media_servers
        .test_unsaved(body.into(), existing_id, Some(&uid))
        .await?;
    Ok(Json(res))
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
    RequireLibraryManage(principal): RequireLibraryManage,
    Path(id): Path<i64>,
    body: Option<Json<Option<RefreshMediaServerBody>>>,
) -> Result<Json<MediaServerRefreshOutcomeResponse>, ApiError> {
    principal.require_permission("library.manage")?;
    let (path, event) = match body {
        Some(Json(Some(b))) => (b.path, b.event.unwrap_or(MediaServerEvent::Import)),
        _ => (None, MediaServerEvent::Import),
    };
    let outcome = state
        .runtime
        .media_servers
        .refresh_server(MediaServerId::new(id), path.as_deref(), event)
        .await?;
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
    RequireLibraryManage(principal): RequireLibraryManage,
    body: Option<Json<Option<RefreshMediaServerBody>>>,
) -> Result<Json<Vec<MediaServerRefreshOutcomeResponse>>, ApiError> {
    principal.require_permission("library.manage")?;
    let (path, event) = match body {
        Some(Json(Some(b))) => (b.path, b.event.unwrap_or(MediaServerEvent::Import)),
        _ => (None, MediaServerEvent::Import),
    };
    let outcomes = state
        .runtime
        .media_servers
        .refresh_all(path.as_deref(), event)
        .await?;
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
    SessionUser(principal): SessionUser,
) -> Result<Json<PlexPinResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let uid = principal.user_id.to_string();
    let pin = state.runtime.media_servers.create_plex_pin(&uid).await?;
    Ok(Json(pin))
}

#[utoipa::path(
    get,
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
    SessionUser(principal): SessionUser,
    Path(pin_id): Path<i64>,
) -> Result<Json<PlexDiscoveryPollResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let uid = principal.user_id.to_string();
    let res = state
        .runtime
        .media_servers
        .poll_plex_pin(&uid, pin_id)
        .await?;
    Ok(Json(res))
}

// ---------------------------------------------------------------------------
// Notifications
// ---------------------------------------------------------------------------

/// Enforces that creating, editing, deleting, or testing a `custom_script` channel requires an
/// interactive effective-`Admin` session (rejecting API keys and non-Admin `system.settings` users).
async fn enforce_custom_script_admin_gate(
    state: &ServerState,
    principal: &marquee_core::AuthPrincipal,
    incoming_type: Option<NotificationChannelType>,
    existing_id: Option<NotificationChannelId>,
) -> Result<(), ApiError> {
    let mut requires_admin_session = incoming_type == Some(NotificationChannelType::CustomScript);
    if !requires_admin_session
        && let Some(id) = existing_id
        && state.runtime.notifications.get_channel_type(id).await?
            == Some(NotificationChannelType::CustomScript)
    {
        requires_admin_session = true;
    }
    if requires_admin_session {
        principal.require_admin_session()?;
    }
    Ok(())
}

#[utoipa::path(
    get,
    path = "/notifications",
    tag = "Notifications",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "List notification channels", body = [NotificationChannelResponse]))
)]
async fn list_notifications(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<Vec<NotificationChannelResponse>>, ApiError> {
    principal.require_permission("system.settings")?;
    let rows = state.runtime.notifications.list().await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/notifications",
    tag = "Notifications",
    request_body = SaveNotificationChannelBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 201, description = "Notification channel created", body = NotificationChannelResponse))
)]
async fn create_notification(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Json(body): Json<SaveNotificationChannelBody>,
) -> Result<(StatusCode, Json<NotificationChannelResponse>), ApiError> {
    principal.require_permission("system.settings")?;
    enforce_custom_script_admin_gate(&state, &principal, Some(body.channel_type), None).await?;
    let saved = state.runtime.notifications.create(body.into()).await?;
    state
        .record_audit(
            Some(principal.user_id),
            "integration.notification_created",
            None,
            &ctx,
            json!({
                "id": saved.id.as_i64(),
                "name": saved.name,
                "channel_type": saved.channel_type,
                "enabled": saved.enabled,
            }),
        )
        .await;
    Ok((StatusCode::CREATED, Json(saved.into())))
}

#[utoipa::path(
    get,
    path = "/notifications/{id}",
    tag = "Notifications",
    params(("id" = NotificationChannelId, Path, description = "Notification channel ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Notification channel detail", body = NotificationChannelResponse))
)]
async fn get_notification(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<NotificationChannelResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let row = state
        .runtime
        .notifications
        .get(NotificationChannelId::new(id))
        .await?;
    Ok(Json(row.into()))
}

#[utoipa::path(
    patch,
    path = "/notifications/{id}",
    tag = "Notifications",
    params(("id" = NotificationChannelId, Path, description = "Notification channel ID")),
    request_body = SaveNotificationChannelBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Notification channel updated", body = NotificationChannelResponse))
)]
async fn update_notification(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
    Json(body): Json<SaveNotificationChannelBody>,
) -> Result<Json<NotificationChannelResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let channel_id = NotificationChannelId::new(id);
    enforce_custom_script_admin_gate(&state, &principal, Some(body.channel_type), Some(channel_id))
        .await?;
    let updated = state
        .runtime
        .notifications
        .update(channel_id, body.into())
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "integration.notification_updated",
            None,
            &ctx,
            json!({
                "id": updated.id.as_i64(),
                "name": updated.name,
                "channel_type": updated.channel_type,
                "enabled": updated.enabled,
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    delete,
    path = "/notifications/{id}",
    tag = "Notifications",
    params(("id" = NotificationChannelId, Path, description = "Notification channel ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 204, description = "Notification channel deleted"))
)]
async fn delete_notification(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("system.settings")?;
    let channel_id = NotificationChannelId::new(id);
    enforce_custom_script_admin_gate(&state, &principal, None, Some(channel_id)).await?;
    state
        .runtime
        .notifications
        .delete(channel_id)
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "integration.notification_deleted",
            None,
            &ctx,
            json!({ "id": id }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/notifications/test",
    tag = "Notifications",
    request_body = SaveNotificationChannelBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Test notification sent for unsaved configuration"),
        (status = 400, description = "Notification channel configuration is incomplete or invalid", body = crate::error::ErrorEnvelope)
    )
)]
async fn test_unsaved_notification(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Json(body): Json<SaveNotificationChannelBody>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("system.settings")?;
    let existing_id = body.id;
    enforce_custom_script_admin_gate(&state, &principal, Some(body.channel_type), existing_id)
        .await?;
    state
        .runtime
        .notifications
        .test_unsaved(body.into(), existing_id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/notifications/{id}/test",
    tag = "Notifications",
    params(("id" = NotificationChannelId, Path, description = "Notification channel ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Test notification sent"),
        (status = 400, description = "Notification channel configuration is incomplete or invalid", body = crate::error::ErrorEnvelope),
        (status = 404, description = "Notification channel not found", body = crate::error::ErrorEnvelope)
    )
)]
async fn test_notification(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("system.settings")?;
    let channel_id = NotificationChannelId::new(id);
    enforce_custom_script_admin_gate(&state, &principal, None, Some(channel_id)).await?;
    state
        .runtime
        .notifications
        .test_channel(channel_id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub fn router() -> OpenApiRouter<Arc<ServerState>> {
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
        .routes(routes!(list_notifications, create_notification))
        .routes(routes!(test_unsaved_notification))
        .routes(routes!(
            get_notification,
            update_notification,
            delete_notification
        ))
        .routes(routes!(test_notification))
}
