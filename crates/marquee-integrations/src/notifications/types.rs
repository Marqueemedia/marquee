//! Shared notification event, payload, and channel configuration DTOs.
//!
//! Owns [`NotificationEvent`], [`NotificationPayload`], [`ChannelPublicConfig`], and
//! [`ChannelSecretConfig`]. Does *not* own provider transport logic (`notifications::mod`)
//! or AEAD encryption/storage (`marquee-core::notifications`).
//! Invariant: [`ChannelSecretConfig`] is zeroized on drop and redacts every field in `Debug`.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use zeroize::Zeroize;

use crate::http::redact_url_secrets;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NotificationEvent {
    Grab,
    Import,
    Upgrade,
    Rename,
    Delete,
    DownloadFailed,
    HealthIssue,
    RequestPending,
    RequestApproved,
    RequestDeclined,
    RequestAvailable,
    IssueCreated,
    IssueResolved,
    Test,
}

impl NotificationEvent {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Grab => "grab",
            Self::Import => "import",
            Self::Upgrade => "upgrade",
            Self::Rename => "rename",
            Self::Delete => "delete",
            Self::DownloadFailed => "download_failed",
            Self::HealthIssue => "health_issue",
            Self::RequestPending => "request_pending",
            Self::RequestApproved => "request_approved",
            Self::RequestDeclined => "request_declined",
            Self::RequestAvailable => "request_available",
            Self::IssueCreated => "issue_created",
            Self::IssueResolved => "issue_resolved",
            Self::Test => "test",
        }
    }

    pub fn discord_color(&self) -> u32 {
        match self {
            Self::Grab => 0x3B82F6,            // Blue
            Self::Import => 0x10B981,          // Emerald
            Self::Upgrade => 0x8B5CF6,         // Violet
            Self::Rename => 0x06B6D4,          // Cyan
            Self::Delete => 0x64748B,          // Slate
            Self::DownloadFailed => 0xF97316,  // Orange
            Self::HealthIssue => 0xEF4444,     // Red
            Self::RequestPending => 0xF59E0B,  // Amber
            Self::RequestApproved => 0x3B82F6, // Blue
            Self::RequestDeclined => 0xEF4444, // Red
            Self::RequestAvailable => 0x10B981,// Emerald
            Self::IssueCreated => 0xF97316,    // Orange
            Self::IssueResolved => 0x10B981,   // Emerald
            Self::Test => 0xF59E0B,            // Amber
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NotificationPayload {
    pub event: NotificationEvent,
    pub title: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deep_link: Option<String>,
    pub timestamp: DateTime<Utc>,
}

impl NotificationPayload {
    pub fn new(
        event: NotificationEvent,
        title: impl Into<String>,
        message: impl Into<String>,
        details: Option<Value>,
    ) -> Self {
        Self {
            event,
            title: title.into(),
            message: message.into(),
            details,
            deep_link: None,
            timestamp: Utc::now(),
        }
    }

    pub fn with_deep_link(mut self, deep_link: Option<String>) -> Self {
        self.deep_link = deep_link;
        self
    }
}

/// Non-sensitive per-channel configuration stored in `config_json`.
#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct ChannelPublicConfig {
    /// Target URL for `ntfy`, `gotify`, `webhook`, `apprise`, or optional API base override for `pushover`/`telegram`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Optional Discord display username override or ntfy/Apprise Basic Auth username (when paired with `token`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// Telegram chat ID (e.g. `-1001234567890`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<String>,
    /// Optional ntfy/Gotify/Pushover priority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i32>,
    /// Optional Apprise tag filter for stateful `/notify/{key}` requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apprise_tags: Option<String>,
    /// Optional Apprise message format (`text` or `markdown`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apprise_format: Option<String>,
    /// Absolute path to local executable for `custom_script` channels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script_path: Option<String>,
    /// Optional positional arguments passed directly to `custom_script` executable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script_args: Option<Vec<String>>,
    /// Optional execution timeout in seconds for `custom_script` (default 30, clamped 1–120).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    /// Recipient email addresses for `email` notification channels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipients: Option<Vec<String>>,
    /// Opt-in flag attaching `marquee://` native mobile deep links on ntfy/Pushover/Gotify.
    #[serde(default)]
    pub include_mobile_deep_links: bool,
}

impl std::fmt::Debug for ChannelPublicConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChannelPublicConfig")
            .field("url", &self.url.as_deref().map(redact_url_secrets))
            .field("username", &self.username)
            .field("chat_id", &self.chat_id)
            .field("priority", &self.priority)
            .field("apprise_tags", &self.apprise_tags)
            .field("apprise_format", &self.apprise_format)
            .field("script_path", &self.script_path)
            .field("script_args", &self.script_args)
            .field("timeout_secs", &self.timeout_secs)
            .field("recipients", &self.recipients)
            .field("include_mobile_deep_links", &self.include_mobile_deep_links)
            .finish()
    }
}

/// Sensitive per-channel credentials stored AEAD-encrypted. Zeroized on drop and never returned in API responses.
#[derive(Clone, Default, Serialize, Deserialize, Zeroize)]
#[zeroize(drop)]
pub struct ChannelSecretConfig {
    /// Discord webhook URL (contains bearer token in path).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_url: Option<String>,
    /// Bearer/API/Bot/App token (ntfy, Gotify, Pushover, Telegram, Apprise) or Basic Auth password.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// Pushover user/group key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_key: Option<String>,
    /// Optional HMAC-SHA256 signing secret for generic webhooks (`X-Marquee-Signature-256`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signing_secret: Option<String>,
    /// Apprise stateless notification service URLs (newline-separated; may contain credentials).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apprise_urls: Option<String>,
    /// Apprise stateful server configuration key (`POST {base_url}/notify/{config_key}`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apprise_config_key: Option<String>,
}

impl std::fmt::Debug for ChannelSecretConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChannelSecretConfig")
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

impl ChannelSecretConfig {
    pub fn with_webhook_url(mut self, v: impl Into<String>) -> Self {
        self.webhook_url = Some(v.into());
        self
    }

    pub fn with_token(mut self, v: impl Into<String>) -> Self {
        self.token = Some(v.into());
        self
    }

    pub fn with_user_key(mut self, v: impl Into<String>) -> Self {
        self.user_key = Some(v.into());
        self
    }

    pub fn with_signing_secret(mut self, v: impl Into<String>) -> Self {
        self.signing_secret = Some(v.into());
        self
    }

    pub fn with_apprise_urls(mut self, v: impl Into<String>) -> Self {
        self.apprise_urls = Some(v.into());
        self
    }

    pub fn with_apprise_config_key(mut self, v: impl Into<String>) -> Self {
        self.apprise_config_key = Some(v.into());
        self
    }

    pub fn is_empty(&self) -> bool {
        self.webhook_url
            .as_deref()
            .map(str::trim)
            .is_none_or(str::is_empty)
            && self
                .token
                .as_deref()
                .map(str::trim)
                .is_none_or(str::is_empty)
            && self
                .user_key
                .as_deref()
                .map(str::trim)
                .is_none_or(str::is_empty)
            && self
                .signing_secret
                .as_deref()
                .map(str::trim)
                .is_none_or(str::is_empty)
            && self
                .apprise_urls
                .as_deref()
                .map(str::trim)
                .is_none_or(str::is_empty)
            && self
                .apprise_config_key
                .as_deref()
                .map(str::trim)
                .is_none_or(str::is_empty)
    }

    /// Merge incoming secret fields on top of an existing secret config.
    /// `Some("")` explicitly clears a secret field; `None` preserves the existing value.
    pub fn merge_from(&mut self, incoming: &ChannelSecretConfig) {
        if let Some(v) = incoming.webhook_url.as_deref().map(str::trim) {
            self.webhook_url = (!v.is_empty()).then(|| v.to_string());
        }
        if let Some(v) = incoming.token.as_deref().map(str::trim) {
            self.token = (!v.is_empty()).then(|| v.to_string());
        }
        if let Some(v) = incoming.user_key.as_deref().map(str::trim) {
            self.user_key = (!v.is_empty()).then(|| v.to_string());
        }
        if let Some(v) = incoming.signing_secret.as_deref().map(str::trim) {
            self.signing_secret = (!v.is_empty()).then(|| v.to_string());
        }
        if let Some(v) = incoming.apprise_urls.as_deref().map(str::trim) {
            self.apprise_urls = (!v.is_empty()).then(|| v.to_string());
        }
        if let Some(v) = incoming.apprise_config_key.as_deref().map(str::trim) {
            self.apprise_config_key = (!v.is_empty()).then(|| v.to_string());
        }
    }
}
