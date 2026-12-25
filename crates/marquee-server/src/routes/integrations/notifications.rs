//! Notification channel HTTP routes (`/notifications/*`).
//!
//! Owns thin Axum handlers and `utoipa` DTOs delegating CRUD and delivery tests to
//! `marquee-core::notifications`. Does *not* own media server integrations (`media_servers.rs`),
//! outbox dispatch, or secret encryption (`marquee-core::notifications`).
//! Invariants: all endpoints require `system.settings`; `custom_script` channels require an
//! interactive effective-`Admin` session via `NotificationService::require_custom_script_admin_gate`;
//! all mutations and test deliveries (including unsaved `custom_script` tests) write audit logs.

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

use marquee_core::{NotificationChannelView, SaveNotificationChannelInput};
use marquee_domain::{NotificationChannelId, NotificationChannelType};
use marquee_integrations::{ChannelPublicConfig, ChannelSecretConfig};

use crate::error::ApiError;
use crate::middleware::{AuthUser, RequireSystemSettings, ServerState};
use crate::proxy::RequestContext;

fn default_true() -> bool {
    true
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
    #[serde(default)]
    pub tag_ids: Vec<marquee_domain::TagId>,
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
            tag_ids: v.tag_ids,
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
    pub tag_ids: Vec<marquee_domain::TagId>,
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
            tag_ids: b.tag_ids,
            config: b.config,
            secrets: b.secrets.map(Into::into),
        }
    }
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
    if body.tag_ids.len() > 100 {
        return Err(ApiError::validation(
            "tag_ids",
            "tag_ids cannot exceed 100 items",
        ));
    }
    state
        .runtime
        .notifications
        .require_custom_script_admin_gate(&principal, Some(body.channel_type), None)
        .await?;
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
    if body.tag_ids.len() > 100 {
        return Err(ApiError::validation(
            "tag_ids",
            "tag_ids cannot exceed 100 items",
        ));
    }
    let channel_id = NotificationChannelId::new(id);
    state
        .runtime
        .notifications
        .require_custom_script_admin_gate(&principal, Some(body.channel_type), Some(channel_id))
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
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("system.settings")?;
    let channel_id = NotificationChannelId::new(id);
    state
        .runtime
        .notifications
        .require_custom_script_admin_gate(&principal, None, Some(channel_id))
        .await?;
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
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Json(body): Json<SaveNotificationChannelBody>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("system.settings")?;
    let existing_id = body.id;
    let channel_type = body.channel_type;
    let script_path = (channel_type == NotificationChannelType::CustomScript)
        .then(|| body.config.script_path.clone())
        .flatten();
    state
        .runtime
        .notifications
        .require_custom_script_admin_gate(&principal, Some(channel_type), existing_id)
        .await?;
    let result = state
        .runtime
        .notifications
        .test_unsaved(body.into(), existing_id)
        .await;
    let mut details = json!({
        "channel_type": channel_type,
        "unsaved": true,
        "ok": result.is_ok(),
    });
    if let Some(id) = existing_id
        && let Some(obj) = details.as_object_mut()
    {
        obj.insert("id".to_string(), json!(id.as_i64()));
    }
    if let Some(path) = script_path
        && let Some(obj) = details.as_object_mut()
    {
        obj.insert("script_path".to_string(), json!(path));
    }
    state
        .record_audit(
            Some(principal.user_id),
            "integration.notification_tested",
            None,
            &ctx,
            details,
        )
        .await;
    result?;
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
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("system.settings")?;
    let channel_id = NotificationChannelId::new(id);
    state
        .runtime
        .notifications
        .require_custom_script_admin_gate(&principal, None, Some(channel_id))
        .await?;
    let channel_view = state.runtime.notifications.get(channel_id).await.ok();
    let result = state
        .runtime
        .notifications
        .test_channel(channel_id)
        .await;
    let mut details = json!({
        "id": id,
        "unsaved": false,
        "ok": result.is_ok(),
    });
    if let Some(ref view) = channel_view
        && let Some(obj) = details.as_object_mut()
    {
        obj.insert("channel_type".to_string(), json!(view.channel_type));
        if view.channel_type == NotificationChannelType::CustomScript
            && let Some(ref path) = view.config.script_path
        {
            obj.insert("script_path".to_string(), json!(path));
        }
    }
    state
        .record_audit(
            Some(principal.user_id),
            "integration.notification_tested",
            None,
            &ctx,
            details,
        )
        .await;
    result?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(list_notifications, create_notification))
        .routes(routes!(test_unsaved_notification))
        .routes(routes!(
            get_notification,
            update_notification,
            delete_notification
        ))
        .routes(routes!(test_notification))
}
