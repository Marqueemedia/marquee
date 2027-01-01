//! Native mobile companion notification inbox, push device, preference, and Live Activity routes.
//!
//! Owns thin Axum handlers and `utoipa` DTOs under `/mobile/{inbox,devices,preferences,live-activities}`
//! delegating business rules and transactions to `marquee-core::mobile_push`.
//! Does *not* own handshake/resolve-url/home (`routes::mobile::mod`) or admin push settings
//! (`routes::settings::mobile`).
//! Invariants: `GET /mobile/inbox` is `SelfServiceRead` (`ReadDb`-only); all mutations and device/pref
//! reads require interactive `SessionUser` (with `library.view` on Live Activity registration); secret
//! push tokens and auth secrets use `SecretString` and are redacted in `Debug` logs.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::{
    LiveActivityView, MarkInboxReadInput, MobileInboxPage, MobileInboxQuery,
    MobileNotificationView, PushDeviceView, PushPreferencesView, RegisterLiveActivityInput,
    RegisterPushDeviceInput, TestPushResult, UpdatePushDeviceInput, UpdatePushPreferencesInput,
};

use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{AuthUser, ServerState, SessionLibraryView, SessionUser};

#[derive(Debug, Deserialize, IntoParams)]
pub struct MobileInboxQueryParams {
    /// Return only notifications created strictly after this RFC 3339 timestamp.
    pub since: Option<DateTime<Utc>>,
    /// When `true`, returns only unread notifications.
    #[serde(default)]
    pub unread_only: bool,
    /// Cursor returning notifications with ID strictly less than this value.
    pub before_id: Option<i64>,
    /// Maximum number of notifications to return (default 50, max 100).
    #[serde(default)]
    pub limit: u64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MobileNotificationDto {
    pub id: i64,
    pub category: String,
    pub title: String,
    pub body: String,
    pub deep_link: Option<String>,
    pub metadata: Option<Value>,
    pub read_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

impl From<MobileNotificationView> for MobileNotificationDto {
    fn from(v: MobileNotificationView) -> Self {
        Self {
            id: v.id,
            category: v.category,
            title: v.title,
            body: v.body,
            deep_link: v.deep_link,
            metadata: v.metadata,
            read_at: v.read_at,
            created_at: v.created_at,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MobileInboxPageResponse {
    pub items: Vec<MobileNotificationDto>,
    pub unread_count: u64,
    pub has_more: bool,
}

impl From<MobileInboxPage> for MobileInboxPageResponse {
    fn from(p: MobileInboxPage) -> Self {
        Self {
            items: p.items.into_iter().map(Into::into).collect(),
            unread_count: p.unread_count,
            has_more: p.has_more,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct MarkInboxReadBody {
    #[serde(default)]
    pub all: bool,
    #[serde(default)]
    pub ids: Vec<i64>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MarkInboxReadResponse {
    pub marked_count: u64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PushDeviceDto {
    pub id: i64,
    pub session_id: String,
    pub is_current_session: bool,
    pub platform: String,
    pub transport: String,
    pub push_provider: String,
    pub apns_environment: String,
    pub has_endpoint_or_token: bool,
    pub has_e2e_key: bool,
    pub app_version: Option<String>,
    pub last_error: Option<String>,
    pub last_delivered_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<PushDeviceView> for PushDeviceDto {
    fn from(v: PushDeviceView) -> Self {
        Self {
            id: v.id,
            session_id: v.session_id,
            is_current_session: v.is_current_session,
            platform: v.platform,
            transport: v.transport,
            push_provider: v.push_provider,
            apns_environment: v.apns_environment,
            has_endpoint_or_token: v.has_endpoint_or_token,
            has_e2e_key: v.has_e2e_key,
            app_version: v.app_version,
            last_error: v.last_error,
            last_delivered_at: v.last_delivered_at,
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Clone, Deserialize, ToSchema)]
pub struct RegisterPushDeviceBody {
    /// Device platform (`ios` or `android`).
    pub platform: String,
    /// Delivery transport (`direct_poll`, `unified_push`, or `relay`).
    pub transport: String,
    pub push_provider: Option<String>,
    pub apns_environment: Option<String>,
    #[serde(default)]
    #[schema(value_type = Option<String>)]
    pub endpoint_or_token: Option<SecretString>,
    pub e2e_p256dh_b64: Option<String>,
    #[serde(default)]
    #[schema(value_type = Option<String>)]
    pub e2e_auth_secret: Option<SecretString>,
    pub app_version: Option<String>,
}

impl fmt::Debug for RegisterPushDeviceBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegisterPushDeviceBody")
            .field("platform", &self.platform)
            .field("transport", &self.transport)
            .field("push_provider", &self.push_provider)
            .field("apns_environment", &self.apns_environment)
            .field(
                "endpoint_or_token",
                &self.endpoint_or_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "e2e_p256dh_b64",
                &self.e2e_p256dh_b64.as_deref().map(|_| "[SET]"),
            )
            .field(
                "e2e_auth_secret",
                &self.e2e_auth_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .field("app_version", &self.app_version)
            .finish()
    }
}

impl From<RegisterPushDeviceBody> for RegisterPushDeviceInput {
    fn from(b: RegisterPushDeviceBody) -> Self {
        Self {
            platform: b.platform,
            transport: b.transport,
            push_provider: b.push_provider,
            apns_environment: b.apns_environment,
            endpoint_or_token: b.endpoint_or_token,
            e2e_p256dh_b64: b.e2e_p256dh_b64,
            e2e_auth_secret: b.e2e_auth_secret,
            app_version: b.app_version,
        }
    }
}

#[derive(Clone, Default, Deserialize, ToSchema)]
pub struct UpdatePushDeviceBody {
    pub transport: Option<String>,
    pub push_provider: Option<String>,
    pub apns_environment: Option<String>,
    #[serde(default)]
    #[schema(value_type = Option<String>)]
    pub endpoint_or_token: Option<SecretString>,
    pub e2e_p256dh_b64: Option<String>,
    #[serde(default)]
    #[schema(value_type = Option<String>)]
    pub e2e_auth_secret: Option<SecretString>,
    pub app_version: Option<String>,
}

impl fmt::Debug for UpdatePushDeviceBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpdatePushDeviceBody")
            .field("transport", &self.transport)
            .field("push_provider", &self.push_provider)
            .field("apns_environment", &self.apns_environment)
            .field(
                "endpoint_or_token",
                &self.endpoint_or_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "e2e_p256dh_b64",
                &self.e2e_p256dh_b64.as_deref().map(|_| "[SET]"),
            )
            .field(
                "e2e_auth_secret",
                &self.e2e_auth_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .field("app_version", &self.app_version)
            .finish()
    }
}

impl From<UpdatePushDeviceBody> for UpdatePushDeviceInput {
    fn from(b: UpdatePushDeviceBody) -> Self {
        Self {
            transport: b.transport,
            push_provider: b.push_provider,
            apns_environment: b.apns_environment,
            endpoint_or_token: b.endpoint_or_token,
            e2e_p256dh_b64: b.e2e_p256dh_b64,
            e2e_auth_secret: b.e2e_auth_secret,
            app_version: b.app_version,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TestPushResponse {
    pub queued: bool,
    pub notification_id: i64,
    pub device_id: i64,
}

impl From<TestPushResult> for TestPushResponse {
    fn from(r: TestPushResult) -> Self {
        Self {
            queued: r.queued,
            notification_id: r.notification_id,
            device_id: r.device_id,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PushPreferencesDto {
    pub enabled: bool,
    pub categories: BTreeMap<String, bool>,
    pub quiet_hours_start_min: Option<i32>,
    pub quiet_hours_end_min: Option<i32>,
    pub quiet_hours_tz: Option<String>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl From<PushPreferencesView> for PushPreferencesDto {
    fn from(v: PushPreferencesView) -> Self {
        Self {
            enabled: v.enabled,
            categories: v.categories,
            quiet_hours_start_min: v.quiet_hours_start_min,
            quiet_hours_end_min: v.quiet_hours_end_min,
            quiet_hours_tz: v.quiet_hours_tz,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdatePushPreferencesBody {
    pub enabled: bool,
    #[serde(default)]
    pub categories: BTreeMap<String, bool>,
    pub quiet_hours_start_min: Option<i32>,
    pub quiet_hours_end_min: Option<i32>,
    pub quiet_hours_tz: Option<String>,
}

impl From<UpdatePushPreferencesBody> for UpdatePushPreferencesInput {
    fn from(b: UpdatePushPreferencesBody) -> Self {
        Self {
            enabled: b.enabled,
            categories: b.categories,
            quiet_hours_start_min: b.quiet_hours_start_min,
            quiet_hours_end_min: b.quiet_hours_end_min,
            quiet_hours_tz: b.quiet_hours_tz,
        }
    }
}

#[derive(Clone, Deserialize, ToSchema)]
pub struct RegisterLiveActivityBody {
    pub device_id: i64,
    pub version_target_id: i64,
    pub episode_id: Option<i64>,
    #[schema(value_type = String)]
    pub push_token: SecretString,
    pub ttl_hours: Option<i64>,
}

impl fmt::Debug for RegisterLiveActivityBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegisterLiveActivityBody")
            .field("device_id", &self.device_id)
            .field("version_target_id", &self.version_target_id)
            .field("episode_id", &self.episode_id)
            .field("push_token", &"[REDACTED]")
            .field("ttl_hours", &self.ttl_hours)
            .finish()
    }
}

impl From<RegisterLiveActivityBody> for RegisterLiveActivityInput {
    fn from(b: RegisterLiveActivityBody) -> Self {
        Self {
            device_id: b.device_id,
            version_target_id: b.version_target_id,
            episode_id: b.episode_id,
            push_token: b.push_token,
            ttl_hours: b.ttl_hours,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct LiveActivityDto {
    pub id: i64,
    pub device_id: i64,
    pub version_target_id: i64,
    pub episode_id: Option<i64>,
    pub last_stage: Option<String>,
    pub last_progress_pct: Option<i32>,
    pub last_pushed_at: Option<DateTime<Utc>>,
    pub expires_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
}

impl From<LiveActivityView> for LiveActivityDto {
    fn from(v: LiveActivityView) -> Self {
        Self {
            id: v.id,
            device_id: v.device_id,
            version_target_id: v.version_target_id,
            episode_id: v.episode_id,
            last_stage: v.last_stage,
            last_progress_pct: v.last_progress_pct,
            last_pushed_at: v.last_pushed_at,
            expires_at: v.expires_at,
            created_at: v.created_at,
        }
    }
}

#[utoipa::path(
    get,
    path = "/mobile/inbox",
    tag = "Mobile",
    params(MobileInboxQueryParams),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Paginated notification inbox for calling user", body = MobileInboxPageResponse),
        (status = 400, description = "Invalid query parameter", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope)
    )
)]
async fn list_inbox(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(q): Query<MobileInboxQueryParams>,
) -> Result<Json<MobileInboxPageResponse>, ApiError> {
    if let Some(before_id) = q.before_id
        && before_id <= 0
    {
        return Err(ApiError::validation(
            "before_id",
            "before_id must be a positive integer",
        ));
    }
    let page = state
        .runtime
        .mobile_push
        .list_inbox(
            principal.user_id,
            MobileInboxQuery {
                since: q.since,
                unread_only: q.unread_only,
                before_id: q.before_id,
                limit: q.limit,
            },
        )
        .await?;
    Ok(Json(page.into()))
}

#[utoipa::path(
    post,
    path = "/mobile/inbox/read",
    tag = "Mobile",
    request_body = MarkInboxReadBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Notifications marked as read", body = MarkInboxReadResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Interactive session required", body = ErrorEnvelope),
        (status = 404, description = "Notification not found or owned by another user", body = ErrorEnvelope)
    )
)]
async fn mark_inbox_read(
    State(state): State<Arc<ServerState>>,
    SessionUser(principal): SessionUser,
    JsonObject(body): JsonObject<MarkInboxReadBody>,
) -> Result<Json<MarkInboxReadResponse>, ApiError> {
    let marked_count = state
        .runtime
        .mobile_push
        .mark_read(
            &principal,
            MarkInboxReadInput {
                all: body.all,
                ids: body.ids,
            },
        )
        .await?;
    Ok(Json(MarkInboxReadResponse { marked_count }))
}

#[utoipa::path(
    get,
    path = "/mobile/devices",
    tag = "Mobile",
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Push devices owned by calling user", body = Vec<PushDeviceDto>),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Interactive session required", body = ErrorEnvelope)
    )
)]
async fn list_devices(
    State(state): State<Arc<ServerState>>,
    SessionUser(principal): SessionUser,
) -> Result<Json<Vec<PushDeviceDto>>, ApiError> {
    let devices = state.runtime.mobile_push.list_devices(&principal).await?;
    Ok(Json(devices.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/mobile/devices",
    tag = "Mobile",
    request_body = RegisterPushDeviceBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 201, description = "Push device registered", body = PushDeviceDto),
        (status = 400, description = "Validation or SSRF policy error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Interactive session required", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
async fn register_device(
    State(state): State<Arc<ServerState>>,
    SessionUser(principal): SessionUser,
    JsonObject(body): JsonObject<RegisterPushDeviceBody>,
) -> Result<(StatusCode, Json<PushDeviceDto>), ApiError> {
    state
        .check_interactive_rate_limit("mobile_device_register", principal.user_id)
        .await?;
    let created = state
        .runtime
        .mobile_push
        .register_device(&principal, body.into())
        .await?;
    Ok((StatusCode::CREATED, Json(created.into())))
}

#[utoipa::path(
    patch,
    path = "/mobile/devices/{id}",
    tag = "Mobile",
    params(("id" = i64, Path, description = "Push device ID")),
    request_body = UpdatePushDeviceBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Push device updated", body = PushDeviceDto),
        (status = 400, description = "Validation or SSRF policy error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Interactive session required", body = ErrorEnvelope),
        (status = 404, description = "Push device not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
async fn update_device(
    State(state): State<Arc<ServerState>>,
    SessionUser(principal): SessionUser,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<UpdatePushDeviceBody>,
) -> Result<Json<PushDeviceDto>, ApiError> {
    state
        .check_interactive_rate_limit("mobile_device_update", principal.user_id)
        .await?;
    let updated = state
        .runtime
        .mobile_push
        .update_device(&principal, id, body.into())
        .await?;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    delete,
    path = "/mobile/devices/{id}",
    tag = "Mobile",
    params(("id" = i64, Path, description = "Push device ID")),
    security(("CookieAuth" = [])),
    responses(
        (status = 204, description = "Push device deleted"),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Interactive session required", body = ErrorEnvelope),
        (status = 404, description = "Push device not found", body = ErrorEnvelope)
    )
)]
async fn delete_device(
    State(state): State<Arc<ServerState>>,
    SessionUser(principal): SessionUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    state
        .runtime
        .mobile_push
        .delete_device(&principal, id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/mobile/devices/{id}/test",
    tag = "Mobile",
    params(("id" = i64, Path, description = "Push device ID")),
    security(("CookieAuth" = [])),
    responses(
        (status = 202, description = "Test push enqueued", body = TestPushResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Interactive session required", body = ErrorEnvelope),
        (status = 404, description = "Push device not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit or per-device cooldown active", body = ErrorEnvelope)
    )
)]
async fn send_test_push(
    State(state): State<Arc<ServerState>>,
    SessionUser(principal): SessionUser,
    Path(id): Path<i64>,
) -> Result<(StatusCode, Json<TestPushResponse>), ApiError> {
    state
        .check_ops_rate_limit("mobile_device_test_push", principal.user_id)
        .await?;
    let res = state
        .runtime
        .mobile_push
        .send_test_push(&principal, id)
        .await?;
    Ok((StatusCode::ACCEPTED, Json(res.into())))
}

#[utoipa::path(
    get,
    path = "/mobile/preferences",
    tag = "Mobile",
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Mobile push preferences for calling user", body = PushPreferencesDto),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Interactive session required", body = ErrorEnvelope)
    )
)]
async fn get_preferences(
    State(state): State<Arc<ServerState>>,
    SessionUser(principal): SessionUser,
) -> Result<Json<PushPreferencesDto>, ApiError> {
    let prefs = state
        .runtime
        .mobile_push
        .get_preferences(principal.user_id)
        .await?;
    Ok(Json(prefs.into()))
}

#[utoipa::path(
    put,
    path = "/mobile/preferences",
    tag = "Mobile",
    request_body = UpdatePushPreferencesBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Mobile push preferences updated", body = PushPreferencesDto),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Interactive session required", body = ErrorEnvelope)
    )
)]
async fn update_preferences(
    State(state): State<Arc<ServerState>>,
    SessionUser(principal): SessionUser,
    JsonObject(body): JsonObject<UpdatePushPreferencesBody>,
) -> Result<Json<PushPreferencesDto>, ApiError> {
    let updated = state
        .runtime
        .mobile_push
        .update_preferences(&principal, body.into())
        .await?;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    post,
    path = "/mobile/live-activities",
    tag = "Mobile",
    request_body = RegisterLiveActivityBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 201, description = "iOS Live Activity registered", body = LiveActivityDto),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Requires interactive session with library.view", body = ErrorEnvelope),
        (status = 404, description = "Device, target, or episode not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
async fn register_live_activity(
    State(state): State<Arc<ServerState>>,
    SessionLibraryView(principal): SessionLibraryView,
    JsonObject(body): JsonObject<RegisterLiveActivityBody>,
) -> Result<(StatusCode, Json<LiveActivityDto>), ApiError> {
    state
        .check_interactive_rate_limit("mobile_live_activity_register", principal.user_id)
        .await?;
    let created = state
        .runtime
        .mobile_push
        .register_live_activity(&principal, body.into())
        .await?;
    Ok((StatusCode::CREATED, Json(created.into())))
}

#[utoipa::path(
    delete,
    path = "/mobile/live-activities/{id}",
    tag = "Mobile",
    params(("id" = i64, Path, description = "Live Activity ID")),
    security(("CookieAuth" = [])),
    responses(
        (status = 204, description = "Live Activity deleted"),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Interactive session required", body = ErrorEnvelope),
        (status = 404, description = "Live Activity not found", body = ErrorEnvelope)
    )
)]
async fn delete_live_activity(
    State(state): State<Arc<ServerState>>,
    SessionUser(principal): SessionUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    state
        .runtime
        .mobile_push
        .delete_live_activity(&principal, id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(list_inbox))
        .routes(routes!(mark_inbox_read))
        .routes(routes!(list_devices, register_device))
        .routes(routes!(update_device, delete_device))
        .routes(routes!(send_test_push))
        .routes(routes!(get_preferences, update_preferences))
        .routes(routes!(register_live_activity))
        .routes(routes!(delete_live_activity))
}
