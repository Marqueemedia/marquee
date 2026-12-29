//! Public DTOs and internal delivery-classification types for notification channels.
//!
//! Owns [`NotificationChannelView`], [`SaveNotificationChannelInput`],
//! [`NotificationDispatchOutcome`], and internal outbox retry classification helpers.
//! Does *not* own DB persistence (`service.rs`) or outbox orchestration (`outbox.rs`).

use std::time::Duration as StdDuration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use marquee_domain::{NotificationChannelId, NotificationChannelType, TagId};
use marquee_integrations::SmtpError;
use marquee_integrations::http::is_ssrf_blocked_error;
use marquee_integrations::notifications::{ChannelPublicConfig, ChannelSecretConfig};
use marquee_integrations::resilience::ClassifiedHttpError;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationChannelView {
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
    pub on_issue_created: bool,
    pub on_issue_resolved: bool,
    #[serde(default)]
    pub tag_ids: Vec<TagId>,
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

#[derive(Debug, Clone, Deserialize)]
pub struct SaveNotificationChannelInput {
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
    #[serde(default = "default_true")]
    pub on_rename: bool,
    #[serde(default = "default_true")]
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
    pub on_issue_created: bool,
    #[serde(default)]
    pub on_issue_resolved: bool,
    #[serde(default)]
    pub tag_ids: Vec<TagId>,
    #[serde(default)]
    pub config: ChannelPublicConfig,
    /// Sensitive fields; `None` preserves existing values on update, `Some("")` on a subfield clears it.
    pub secrets: Option<ChannelSecretConfig>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationDispatchOutcome {
    pub channel_id: NotificationChannelId,
    pub channel_name: String,
    pub ok: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub(super) struct DetailedNotificationOutcome {
    pub outcome: NotificationDispatchOutcome,
    pub persist_status: bool,
    pub permanent: bool,
    pub retry_after: Option<StdDuration>,
}

pub(super) fn classify_notification_error(err: &anyhow::Error) -> (bool, Option<StdDuration>) {
    if let Some(http_err) = err.downcast_ref::<ClassifiedHttpError>() {
        return (http_err.permanent, http_err.retry_after);
    }
    if let Some(smtp_err) = err.downcast_ref::<SmtpError>() {
        return (smtp_err.is_permanent(), None);
    }
    if is_ssrf_blocked_error(err.as_ref()) {
        return (true, None);
    }
    (false, None)
}
