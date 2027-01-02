//! Core mobile companion push devices, preferences, inbox, live activities, outbox, and cleanup.
//!
//! Owns [`MobilePushService`], canonical ChaCha20-Poly1305 per-row AAD helpers
//! ([`aad_mobile_push_device`], [`aad_mobile_live_activity`]), category RBAC/permission mapping,
//! and submodules (`devices`, `preferences`, `inbox`, `live_activities`, `dispatch`, `outbox`,
//! `cleanup`). Does *not* own HTTP routes (`marquee-server`), RFC 8291 crypto, or UnifiedPush /
//! Metadata Relay wire clients (`marquee-integrations::mobile_push`).
//! Invariants: strictly Core Kernel (zero sidecar imports); `MobilePushService` wraps all state
//! in `Arc<MobilePushServiceInner>` (8 bytes on stack); all locked writes use `.write_tx_retry`
//! and lock `users(uid)` `FOR UPDATE` before child tables on PostgreSQL.

mod cleanup;
mod devices;
mod dispatch;
mod inbox;
mod live_activities;
mod outbox;
mod preferences;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use moka::future::Cache;
use sea_orm::{ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use marquee_db::DbPools;
use marquee_db::entities::sessions;
use marquee_domain::UserId;
use marquee_integrations::http::HttpClientFactory;
use marquee_integrations::resilience::HttpResilience;

use crate::auth::AuthPrincipal;
use crate::config_store::ConfigStore;
use crate::crypto::SecretKey;
use crate::error::CoreError;
use crate::settings::SettingsService;

pub use self::cleanup::MobileCleanupJobHandler;
pub use self::dispatch::{
    enqueue_mobile_notification_for_permission_tx, enqueue_mobile_notification_for_users_tx,
    resolve_active_users_with_permission_tx, resolve_live_user_permissions_conn,
};
pub use self::outbox::MobilePushOutboxHandler;
pub use self::preferences::is_in_quiet_hours;

pub const MAX_PUSH_DEVICES_PER_USER: u64 = 10;
pub const MAX_LIVE_ACTIVITIES_PER_USER: u64 = 10;
pub const TEST_PUSH_COOLDOWN_SECS: u64 = 15;
pub const MAX_INBOX_TITLE_CHARS: usize = 200;
pub const MAX_INBOX_BODY_CHARS: usize = 500;
pub const MAX_DEVICE_LAST_ERROR_CHARS: usize = 255;

/// User-configurable mobile notification categories persisted in `user_push_preferences`.
pub const ALL_MOBILE_CATEGORIES: &[&str] = &[
    "request_pending",
    "request_approved",
    "request_declined",
    "request_available",
    "issue_created",
    "issue_resolved",
    "download_failed",
    "health_issue",
    "leaving_soon",
    "matchmaker_invite",
    "activity_violation",
];

/// Canonical per-row AAD for `user_push_devices.{endpoint_or_token_enc, e2e_auth_secret_enc}`.
pub fn aad_mobile_push_device(id: i64) -> Vec<u8> {
    format!("mobile_push_device:{id}").into_bytes()
}

/// Canonical per-row AAD for `user_live_activities.push_token_enc`.
pub fn aad_mobile_live_activity(id: i64) -> Vec<u8> {
    format!("mobile_live_activity:{id}").into_bytes()
}

/// Returns the live RBAC permission required to receive a push notification for `category`.
/// Targeted personal notifications (`request_approved`, `issue_resolved`, `matchmaker_invite`,
/// `test`) return `None` and still require the recipient account to exist and remain enabled.
pub fn category_required_permission(category: &str) -> Option<&'static str> {
    match category {
        "request_pending" | "issue_created" => Some("requests.manage"),
        "download_failed" => Some("queue.view"),
        "activity_violation" => Some("queue.manage"),
        "health_issue" => Some("system.settings"),
        "leaving_soon" => Some("library.view"),
        _ => None,
    }
}

pub(crate) fn truncate_utf8_chars(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    trimmed.chars().take(max_chars).collect()
}

pub(super) async fn resolve_caller_session_id_tx(
    tx: &DatabaseTransaction,
    principal: &AuthPrincipal,
) -> Result<String, CoreError> {
    let Some(token_hash) = principal.session_token_hash.as_deref() else {
        return Err(CoreError::Unauthorized(
            "Missing interactive session token hash".to_string(),
        ));
    };
    let now = Utc::now();
    let Some(sess) = sessions::Entity::find()
        .filter(sessions::Column::TokenHash.eq(token_hash))
        .one(tx)
        .await?
    else {
        return Err(CoreError::Unauthorized(
            "Interactive session no longer exists".to_string(),
        ));
    };
    if sess.user_id != principal.user_id.to_string() {
        return Err(CoreError::Unauthorized(
            "Session does not belong to calling user".to_string(),
        ));
    }
    if sess.expires_at.with_timezone(&Utc) <= now {
        return Err(CoreError::Unauthorized(
            "Interactive session expired".to_string(),
        ));
    }
    Ok(sess.id)
}

pub(super) struct MobilePushServiceInner {
    pub(super) db: DbPools,
    pub(super) secret_key: Arc<SecretKey>,
    pub(super) config_store: ConfigStore,
    pub(super) settings: SettingsService,
    pub(super) http: HttpClientFactory,
    pub(super) http_resilience: HttpResilience,
    pub(super) test_push_cooldown: Cache<(UserId, i64), ()>,
}

/// Instance-owned service managing mobile push devices, preferences, inbox, Live Activities,
/// outbox dispatch, and housekeeping cleanup.
#[derive(Clone)]
pub struct MobilePushService {
    pub(super) inner: Arc<MobilePushServiceInner>,
}

impl MobilePushService {
    pub fn new(
        db: DbPools,
        secret_key: Arc<SecretKey>,
        config_store: ConfigStore,
        settings: SettingsService,
        http: HttpClientFactory,
        http_resilience: HttpResilience,
    ) -> Self {
        let test_push_cooldown = Cache::builder()
            .max_capacity(2048)
            .time_to_live(Duration::from_secs(TEST_PUSH_COOLDOWN_SECS))
            .build();
        Self {
            inner: Arc::new(MobilePushServiceInner {
                db,
                secret_key,
                config_store,
                settings,
                http,
                http_resilience,
                test_push_cooldown,
            }),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushDeviceView {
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

#[derive(Clone)]
pub struct RegisterPushDeviceInput {
    pub platform: String,
    pub transport: String,
    pub push_provider: Option<String>,
    pub apns_environment: Option<String>,
    pub endpoint_or_token: Option<secrecy::SecretString>,
    pub e2e_p256dh_b64: Option<String>,
    pub e2e_auth_secret: Option<secrecy::SecretString>,
    pub app_version: Option<String>,
}

impl std::fmt::Debug for RegisterPushDeviceInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegisterPushDeviceInput")
            .field("platform", &self.platform)
            .field("transport", &self.transport)
            .field("push_provider", &self.push_provider)
            .field("apns_environment", &self.apns_environment)
            .field(
                "endpoint_or_token",
                &self.endpoint_or_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("e2e_p256dh_b64", &self.e2e_p256dh_b64.as_deref().map(|_| "[SET]"))
            .field(
                "e2e_auth_secret",
                &self.e2e_auth_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .field("app_version", &self.app_version)
            .finish()
    }
}

#[derive(Clone, Default)]
pub struct UpdatePushDeviceInput {
    pub transport: Option<String>,
    pub push_provider: Option<String>,
    pub apns_environment: Option<String>,
    pub endpoint_or_token: Option<secrecy::SecretString>,
    pub e2e_p256dh_b64: Option<String>,
    pub e2e_auth_secret: Option<secrecy::SecretString>,
    pub app_version: Option<String>,
}

impl std::fmt::Debug for UpdatePushDeviceInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpdatePushDeviceInput")
            .field("transport", &self.transport)
            .field("push_provider", &self.push_provider)
            .field("apns_environment", &self.apns_environment)
            .field(
                "endpoint_or_token",
                &self.endpoint_or_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("e2e_p256dh_b64", &self.e2e_p256dh_b64.as_deref().map(|_| "[SET]"))
            .field(
                "e2e_auth_secret",
                &self.e2e_auth_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .field("app_version", &self.app_version)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PushPreferencesView {
    pub enabled: bool,
    pub categories: BTreeMap<String, bool>,
    pub quiet_hours_start_min: Option<i32>,
    pub quiet_hours_end_min: Option<i32>,
    pub quiet_hours_tz: Option<String>,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpdatePushPreferencesInput {
    pub enabled: bool,
    #[serde(default)]
    pub categories: BTreeMap<String, bool>,
    pub quiet_hours_start_min: Option<i32>,
    pub quiet_hours_end_min: Option<i32>,
    pub quiet_hours_tz: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MobileNotificationView {
    pub id: i64,
    pub category: String,
    pub title: String,
    pub body: String,
    pub deep_link: Option<String>,
    pub metadata: Option<Value>,
    pub read_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default)]
pub struct MobileInboxQuery {
    pub since: Option<DateTime<Utc>>,
    pub unread_only: bool,
    pub before_id: Option<i64>,
    pub limit: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct MobileInboxPage {
    pub items: Vec<MobileNotificationView>,
    pub unread_count: u64,
    pub has_more: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MarkInboxReadInput {
    #[serde(default)]
    pub all: bool,
    #[serde(default)]
    pub ids: Vec<i64>,
}

#[derive(Clone)]
pub struct RegisterLiveActivityInput {
    pub device_id: i64,
    pub version_target_id: i64,
    pub episode_id: Option<i64>,
    pub push_token: secrecy::SecretString,
    pub ttl_hours: Option<i64>,
}

impl std::fmt::Debug for RegisterLiveActivityInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegisterLiveActivityInput")
            .field("device_id", &self.device_id)
            .field("version_target_id", &self.version_target_id)
            .field("episode_id", &self.episode_id)
            .field("push_token", &"[REDACTED]")
            .field("ttl_hours", &self.ttl_hours)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveActivityView {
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

#[derive(Debug, Clone, Serialize)]
pub struct TestPushResult {
    pub queued: bool,
    pub notification_id: i64,
    pub device_id: i64,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct MobileCleanupSummary {
    pub deleted_pairing_codes: u64,
    pub deleted_live_activities: u64,
    pub deleted_notifications: u64,
    pub deleted_stale_devices: u64,
}

fn deserialize_opt_i64_flexible<'de, D>(deserializer: D) -> Result<Option<i64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct OptI64Visitor;

    impl<'de> serde::de::Visitor<'de> for OptI64Visitor {
        type Value = Option<i64>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an integer, numeric string, or null")
        }

        fn visit_none<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            deserializer.deserialize_any(self)
        }

        fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
            Ok(Some(v))
        }

        fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            i64::try_from(v)
                .map(Some)
                .map_err(|_| E::custom("integer out of range for i64"))
        }

        fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            let trimmed = v.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            trimmed
                .parse::<i64>()
                .map(Some)
                .map_err(|_| E::custom(format!("invalid integer string '{trimmed}'")))
        }
    }

    deserializer.deserialize_option(OptI64Visitor)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MobileNotificationMetadata {
    #[serde(
        default,
        deserialize_with = "deserialize_opt_i64_flexible",
        skip_serializing_if = "Option::is_none"
    )]
    pub media_item_id: Option<i64>,
    #[serde(
        default,
        deserialize_with = "deserialize_opt_i64_flexible",
        skip_serializing_if = "Option::is_none"
    )]
    pub request_id: Option<i64>,
    #[serde(
        default,
        deserialize_with = "deserialize_opt_i64_flexible",
        skip_serializing_if = "Option::is_none"
    )]
    pub issue_id: Option<i64>,
    #[serde(
        default,
        deserialize_with = "deserialize_opt_i64_flexible",
        skip_serializing_if = "Option::is_none"
    )]
    pub version_target_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artwork_path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<marquee_integrations::mobile_push::LiveActivityStage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress_pct: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eta_secs: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct MobileNotificationInput {
    pub category: String,
    pub title: String,
    pub body: String,
    pub deep_link: Option<String>,
    pub metadata: MobileNotificationMetadata,
}
