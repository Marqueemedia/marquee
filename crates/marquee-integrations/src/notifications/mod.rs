//! Pluggable Notification Channel target framework (Discord, Email, ntfy, Gotify, Pushover, Telegram, Webhook, Apprise, Custom Script).
//!
//! Owns the [`NotificationChannel`] trait, declarative [`NotificationChannelCapabilities`] +
//! [`notification_channel_capabilities`], [`build_notification_channel`] factory, shared payload
//! types, RFC 2104 HMAC-SHA256 signing, and shared message-formatting / error-redaction helpers.
//! Each concrete provider lives in its own file (`discord.rs`, `email.rs`, `ntfy.rs`, `gotify.rs`,
//! `pushover.rs`, `telegram.rs`, `webhook.rs`, `apprise.rs`, `custom_script.rs`).
//! Does *not* own DB persistence, outbox dispatch, or secret encryption (`marquee-core::notifications`).

pub mod apprise;
pub mod custom_script;
pub mod discord;
pub mod email;
pub mod gotify;
pub mod ntfy;
pub mod pushover;
pub mod telegram;
pub mod webhook;

use std::path::PathBuf;

use anyhow::Result;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Sha256;
use utoipa::ToSchema;
use zeroize::Zeroize;

use marquee_domain::NotificationChannelType;

use crate::http::{
    HttpClientFactory, read_limited_text, redact_url_secrets, redact_urls_in_text,
};
use crate::resilience::{ClassifiedHttpError, parse_rate_limit_retry_after};

pub use apprise::{
    AppriseChannel, apprise_notification_type, parse_apprise_urls, validate_apprise_config_key,
};
pub use custom_script::{
    CustomScriptChannel, DEFAULT_SCRIPT_TIMEOUT_SECS, MAX_SCRIPT_ARG_LEN, MAX_SCRIPT_ARGS,
    MAX_SCRIPT_TIMEOUT_SECS, MIN_SCRIPT_TIMEOUT_SECS, validate_custom_script_path,
    validate_script_args,
};
pub use discord::DiscordChannel;
pub use email::{EmailChannel, MAX_EMAIL_RECIPIENTS, validate_email_recipients};
pub use gotify::GotifyChannel;
pub use ntfy::NtfyChannel;
pub use pushover::PushoverChannel;
pub use telegram::TelegramChannel;
pub use webhook::WebhookChannel;

/// Declarative per-channel capabilities driving validation and frontend channel descriptors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct NotificationChannelCapabilities {
    pub requires_url: bool,
    pub supports_url_override: bool,
    pub requires_webhook_url_secret: bool,
    pub requires_token: bool,
    pub supports_optional_token: bool,
    pub supports_username: bool,
    pub requires_chat_id: bool,
    pub requires_user_key: bool,
    pub supports_signing_secret: bool,
    pub supports_priority: bool,
    pub priority_min: Option<i32>,
    pub priority_max: Option<i32>,
    pub supports_apprise_urls_secret: bool,
    pub supports_apprise_tags: bool,
    pub supports_apprise_stateless_key: bool,
    pub requires_script_path: bool,
    pub supports_script_args: bool,
    pub supports_script_timeout: bool,
    pub requires_recipients: bool,
}

/// Returns the static declarative capabilities for a [`NotificationChannelType`].
pub const fn notification_channel_capabilities(
    channel_type: NotificationChannelType,
) -> NotificationChannelCapabilities {
    match channel_type {
        NotificationChannelType::Discord => NotificationChannelCapabilities {
            requires_url: false,
            supports_url_override: false,
            requires_webhook_url_secret: true,
            requires_token: false,
            supports_optional_token: false,
            supports_username: true,
            requires_chat_id: false,
            requires_user_key: false,
            supports_signing_secret: false,
            supports_priority: false,
            priority_min: None,
            priority_max: None,
            supports_apprise_urls_secret: false,
            supports_apprise_tags: false,
            supports_apprise_stateless_key: false,
            requires_script_path: false,
            supports_script_args: false,
            supports_script_timeout: false,
            requires_recipients: false,
        },
        NotificationChannelType::Ntfy => NotificationChannelCapabilities {
            requires_url: true,
            supports_url_override: false,
            requires_webhook_url_secret: false,
            requires_token: false,
            supports_optional_token: true,
            supports_username: true,
            requires_chat_id: false,
            requires_user_key: false,
            supports_signing_secret: false,
            supports_priority: true,
            priority_min: Some(1),
            priority_max: Some(5),
            supports_apprise_urls_secret: false,
            supports_apprise_tags: false,
            supports_apprise_stateless_key: false,
            requires_script_path: false,
            supports_script_args: false,
            supports_script_timeout: false,
            requires_recipients: false,
        },
        NotificationChannelType::Gotify => NotificationChannelCapabilities {
            requires_url: true,
            supports_url_override: false,
            requires_webhook_url_secret: false,
            requires_token: true,
            supports_optional_token: false,
            supports_username: false,
            requires_chat_id: false,
            requires_user_key: false,
            supports_signing_secret: false,
            supports_priority: true,
            priority_min: Some(0),
            priority_max: Some(10),
            supports_apprise_urls_secret: false,
            supports_apprise_tags: false,
            supports_apprise_stateless_key: false,
            requires_script_path: false,
            supports_script_args: false,
            supports_script_timeout: false,
            requires_recipients: false,
        },
        NotificationChannelType::Pushover => NotificationChannelCapabilities {
            requires_url: false,
            supports_url_override: true,
            requires_webhook_url_secret: false,
            requires_token: true,
            supports_optional_token: false,
            supports_username: false,
            requires_chat_id: false,
            requires_user_key: true,
            supports_signing_secret: false,
            supports_priority: true,
            priority_min: Some(-2),
            priority_max: Some(1),
            supports_apprise_urls_secret: false,
            supports_apprise_tags: false,
            supports_apprise_stateless_key: false,
            requires_script_path: false,
            supports_script_args: false,
            supports_script_timeout: false,
            requires_recipients: false,
        },
        NotificationChannelType::Telegram => NotificationChannelCapabilities {
            requires_url: false,
            supports_url_override: true,
            requires_webhook_url_secret: false,
            requires_token: true,
            supports_optional_token: false,
            supports_username: false,
            requires_chat_id: true,
            requires_user_key: false,
            supports_signing_secret: false,
            supports_priority: false,
            priority_min: None,
            priority_max: None,
            supports_apprise_urls_secret: false,
            supports_apprise_tags: false,
            supports_apprise_stateless_key: false,
            requires_script_path: false,
            supports_script_args: false,
            supports_script_timeout: false,
            requires_recipients: false,
        },
        NotificationChannelType::Webhook => NotificationChannelCapabilities {
            requires_url: true,
            supports_url_override: false,
            requires_webhook_url_secret: false,
            requires_token: false,
            supports_optional_token: false,
            supports_username: false,
            requires_chat_id: false,
            requires_user_key: false,
            supports_signing_secret: true,
            supports_priority: false,
            priority_min: None,
            priority_max: None,
            supports_apprise_urls_secret: false,
            supports_apprise_tags: false,
            supports_apprise_stateless_key: false,
            requires_script_path: false,
            supports_script_args: false,
            supports_script_timeout: false,
            requires_recipients: false,
        },
        NotificationChannelType::Apprise => NotificationChannelCapabilities {
            requires_url: true,
            supports_url_override: false,
            requires_webhook_url_secret: false,
            requires_token: false,
            supports_optional_token: true,
            supports_username: true,
            requires_chat_id: false,
            requires_user_key: false,
            supports_signing_secret: false,
            supports_priority: false,
            priority_min: None,
            priority_max: None,
            supports_apprise_urls_secret: true,
            supports_apprise_tags: true,
            supports_apprise_stateless_key: true,
            requires_script_path: false,
            supports_script_args: false,
            supports_script_timeout: false,
            requires_recipients: false,
        },
        NotificationChannelType::CustomScript => NotificationChannelCapabilities {
            requires_url: false,
            supports_url_override: false,
            requires_webhook_url_secret: false,
            requires_token: false,
            supports_optional_token: false,
            supports_username: false,
            requires_chat_id: false,
            requires_user_key: false,
            supports_signing_secret: false,
            supports_priority: false,
            priority_min: None,
            priority_max: None,
            supports_apprise_urls_secret: false,
            supports_apprise_tags: false,
            supports_apprise_stateless_key: false,
            requires_script_path: true,
            supports_script_args: true,
            supports_script_timeout: true,
            requires_recipients: false,
        },
        NotificationChannelType::Email => NotificationChannelCapabilities {
            requires_url: false,
            supports_url_override: false,
            requires_webhook_url_secret: false,
            requires_token: false,
            supports_optional_token: false,
            supports_username: false,
            requires_chat_id: false,
            requires_user_key: false,
            supports_signing_secret: false,
            supports_priority: false,
            priority_min: None,
            priority_max: None,
            supports_apprise_urls_secret: false,
            supports_apprise_tags: false,
            supports_apprise_stateless_key: false,
            requires_script_path: false,
            supports_script_args: false,
            supports_script_timeout: false,
            requires_recipients: true,
        },
    }
}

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
            timestamp: Utc::now(),
        }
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
    /// Apprise stateless notification service URLs (newline/comma-separated; may contain credentials).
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

#[async_trait]
pub trait NotificationChannel: Send + Sync {
    async fn send(&self, payload: &NotificationPayload) -> Result<()>;
}

/// Single factory instantiating the target [`NotificationChannel`] for `channel_type`.
pub fn build_notification_channel(
    http: HttpClientFactory,
    channel_type: NotificationChannelType,
    public_config: ChannelPublicConfig,
    secret_config: ChannelSecretConfig,
    allow_insecure_tls: bool,
) -> Box<dyn NotificationChannel> {
    build_notification_channel_with_data_dir(
        http,
        channel_type,
        public_config,
        secret_config,
        allow_insecure_tls,
        None,
    )
}

/// Factory instantiating the target [`NotificationChannel`] with optional `data_dir` confinement
/// for [`CustomScriptChannel`].
pub fn build_notification_channel_with_data_dir(
    http: HttpClientFactory,
    channel_type: NotificationChannelType,
    public_config: ChannelPublicConfig,
    secret_config: ChannelSecretConfig,
    allow_insecure_tls: bool,
    excluded_data_dir: Option<PathBuf>,
) -> Box<dyn NotificationChannel> {
    match channel_type {
        NotificationChannelType::Discord => Box::new(DiscordChannel::new(
            http,
            public_config,
            secret_config,
            allow_insecure_tls,
        )),
        NotificationChannelType::Ntfy => Box::new(NtfyChannel::new(
            http,
            public_config,
            secret_config,
            allow_insecure_tls,
        )),
        NotificationChannelType::Gotify => Box::new(GotifyChannel::new(
            http,
            public_config,
            secret_config,
            allow_insecure_tls,
        )),
        NotificationChannelType::Pushover => Box::new(PushoverChannel::new(
            http,
            public_config,
            secret_config,
            allow_insecure_tls,
        )),
        NotificationChannelType::Telegram => Box::new(TelegramChannel::new(
            http,
            public_config,
            secret_config,
            allow_insecure_tls,
        )),
        NotificationChannelType::Webhook => Box::new(WebhookChannel::new(
            http,
            public_config,
            secret_config,
            allow_insecure_tls,
        )),
        NotificationChannelType::Apprise => Box::new(AppriseChannel::new(
            http,
            public_config,
            secret_config,
            allow_insecure_tls,
        )),
        NotificationChannelType::CustomScript => Box::new(
            CustomScriptChannel::new(public_config).with_excluded_data_dir(excluded_data_dir),
        ),
        NotificationChannelType::Email => Box::new(EmailChannel::unconfigured(public_config)),
    }
}

/// Convenience struct wrapper delegating to [`build_notification_channel`].
#[derive(Debug, Clone)]
pub struct HttpNotificationChannel {
    pub http: HttpClientFactory,
    pub channel_type: NotificationChannelType,
    pub public_config: ChannelPublicConfig,
    pub secret_config: ChannelSecretConfig,
    pub allow_insecure_tls: bool,
}

#[async_trait]
impl NotificationChannel for HttpNotificationChannel {
    async fn send(&self, payload: &NotificationPayload) -> Result<()> {
        build_notification_channel(
            self.http.clone(),
            self.channel_type,
            self.public_config.clone(),
            self.secret_config.clone(),
            self.allow_insecure_tls,
        )
        .send(payload)
        .await
    }
}

/// RFC 2104 HMAC-SHA256 hex digest for signing outbound webhook payloads.
///
/// Uses RustCrypto's audited `hmac` crate (which zeroizes internal key state on drop).
pub fn hmac_sha256_hex(secret: &[u8], data: &[u8]) -> String {
    use hmac::{Hmac, KeyInit, Mac};

    type HmacSha256 = Hmac<Sha256>;
    // HMAC accepts keys of any length; `new_from_slice` is infallible for `Hmac<Sha256>`.
    let mut mac = HmacSha256::new_from_slice(secret).expect("HMAC-SHA256 accepts any key length");
    mac.update(data);
    hex::encode(mac.finalize().into_bytes())
}

pub(super) fn extract_detail_fields(details: Option<&Value>) -> Vec<(String, String)> {
    let Some(Value::Object(map)) = details else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (key, val) in map {
        if matches!(
            key.as_str(),
            "media_item_id" | "version_target_id" | "episode_id" | "source"
        ) {
            continue;
        }
        let formatted_val = match val {
            Value::Null => continue,
            Value::String(s) if s.trim().is_empty() => continue,
            Value::String(s) => s.trim().chars().take(200).collect::<String>(),
            Value::Bool(b) => if *b { "Yes" } else { "No" }.to_string(),
            Value::Number(n) => n.to_string(),
            other => other.to_string().chars().take(200).collect::<String>(),
        };
        let label = match key.as_str() {
            "release_title" => "Release".to_string(),
            "relative_path" | "destination_path" => "Path".to_string(),
            "transfer_method" => "Transfer".to_string(),
            "download_client" => "Client".to_string(),
            "renamed" => "Files Renamed".to_string(),
            other => other
                .split('_')
                .filter(|part| !part.is_empty())
                .map(|part| {
                    let mut chars = part.chars();
                    match chars.next() {
                        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                        None => String::new(),
                    }
                })
                .collect::<Vec<_>>()
                .join(" "),
        };
        out.push((label, formatted_val));
        if out.len() >= 10 {
            break;
        }
    }
    out
}

pub(super) fn format_plain_message(message: &str, details: Option<&Value>) -> String {
    let fields = extract_detail_fields(details);
    if fields.is_empty() {
        return message.to_string();
    }
    let mut out = String::from(message);
    out.push('\n');
    for (k, v) in fields {
        out.push_str(&format!("\n{k}: {v}"));
    }
    out
}

pub(super) async fn classified_http_error(
    provider: &str,
    res: reqwest::Response,
    secrets: &[&str],
) -> ClassifiedHttpError {
    let status = res.status();
    let retry_after = matches!(
        status,
        reqwest::StatusCode::TOO_MANY_REQUESTS | reqwest::StatusCode::SERVICE_UNAVAILABLE
    )
    .then(|| parse_rate_limit_retry_after(res.headers()))
    .flatten();
    let msg = format_http_error(provider, res, secrets).await;
    ClassifiedHttpError::from_status_and_retry(status, retry_after, msg)
}

async fn format_http_error(provider: &str, res: reqwest::Response, secrets: &[&str]) -> String {
    let status = res.status();
    let snippet = read_limited_text(res, 64 * 1024)
        .await
        .ok()
        .map(|body| {
            let trimmed = body.trim();
            let raw = if let Ok(json_val) = serde_json::from_str::<Value>(trimmed) {
                json_val
                    .get("message")
                    .or_else(|| json_val.get("description"))
                    .or_else(|| json_val.get("error"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| {
                        json_val
                            .get("errors")
                            .and_then(Value::as_array)
                            .and_then(|arr| {
                                let joined: Vec<&str> =
                                    arr.iter().filter_map(Value::as_str).collect();
                                (!joined.is_empty()).then(|| joined.join("; "))
                            })
                    })
                    .unwrap_or_else(|| trimmed.replace(['\r', '\n'], " "))
            } else {
                trimmed.replace(['\r', '\n'], " ")
            };
            let mut scrubbed = redact_urls_in_text(&raw);
            for secret in secrets {
                let s = secret.trim();
                if !s.is_empty() {
                    scrubbed = scrubbed.replace(s, "[REDACTED]");
                }
            }
            scrubbed.chars().take(180).collect::<String>()
        })
        .filter(|s| !s.is_empty());

    match snippet {
        Some(detail) => format!("{provider} returned HTTP {status}: {detail}"),
        None => format!("{provider} returned HTTP {status}"),
    }
}

pub(super) fn percent_decode_segment(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Some(byte) = std::str::from_utf8(&bytes[i + 1..i + 3])
                .ok()
                .and_then(|s| u8::from_str_radix(s, 16).ok())
        {
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| raw.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_sha256_matches_rfc_4231_test_case_2() {
        let digest = hmac_sha256_hex(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(
            digest,
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn capabilities_match_expected_channel_contracts() {
        assert!(notification_channel_capabilities(NotificationChannelType::Discord).requires_webhook_url_secret);
        assert!(notification_channel_capabilities(NotificationChannelType::Ntfy).supports_username);
        assert!(notification_channel_capabilities(NotificationChannelType::Pushover).requires_user_key);
        assert!(notification_channel_capabilities(NotificationChannelType::Telegram).requires_chat_id);
        assert!(notification_channel_capabilities(NotificationChannelType::Webhook).supports_signing_secret);
        let apprise = notification_channel_capabilities(NotificationChannelType::Apprise);
        assert!(apprise.requires_url);
        assert!(apprise.supports_apprise_urls_secret);
        assert!(apprise.supports_apprise_tags);
        assert!(apprise.supports_apprise_stateless_key);
        let script = notification_channel_capabilities(NotificationChannelType::CustomScript);
        assert!(script.requires_script_path);
        assert!(script.supports_script_args);
        assert!(script.supports_script_timeout);
        assert!(!script.requires_url);
    }
}
