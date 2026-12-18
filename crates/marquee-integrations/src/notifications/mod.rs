pub mod client;

use anyhow::Result;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use utoipa::ToSchema;

use marquee_domain::NotificationChannelType;

use crate::http::{HttpClientFactory, redact_url_secrets};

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
    /// Target URL for `ntfy`, `gotify`, `webhook`, or optional API base override for `pushover`/`telegram`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Optional Discord display username override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// Telegram chat ID (e.g. `-1001234567890`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<String>,
    /// Optional ntfy/Gotify priority (1..5 or 1..10).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i32>,
}

impl std::fmt::Debug for ChannelPublicConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChannelPublicConfig")
            .field("url", &self.url.as_deref().map(redact_url_secrets))
            .field("username", &self.username)
            .field("chat_id", &self.chat_id)
            .field("priority", &self.priority)
            .finish()
    }
}

/// Sensitive per-channel credentials stored AEAD-encrypted. Never returned in API responses.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct ChannelSecretConfig {
    /// Discord webhook URL (contains bearer token in path).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_url: Option<String>,
    /// Bearer/API/Bot/App token (ntfy, Gotify, Pushover, Telegram).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// Pushover user/group key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_key: Option<String>,
    /// Optional HMAC-SHA256 signing secret for generic webhooks (`X-Marquee-Signature-256`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signing_secret: Option<String>,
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
            .finish()
    }
}

impl ChannelSecretConfig {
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
    }
}

#[async_trait]
pub trait NotificationChannel: Send + Sync {
    async fn send(&self, payload: &NotificationPayload) -> Result<()>;
}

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
        client::send_notification(
            &self.http,
            self.channel_type,
            &self.public_config,
            &self.secret_config,
            self.allow_insecure_tls,
            payload,
        )
        .await
    }
}

/// RFC 2104 HMAC-SHA256 hex digest for signing outbound webhook payloads.
pub fn hmac_sha256_hex(secret: &[u8], data: &[u8]) -> String {
    const BLOCK_SIZE: usize = 64;
    let mut key_block = [0u8; BLOCK_SIZE];
    if secret.len() > BLOCK_SIZE {
        let hashed = Sha256::digest(secret);
        key_block[..32].copy_from_slice(&hashed);
    } else {
        key_block[..secret.len()].copy_from_slice(secret);
    }

    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(data);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    hex::encode(outer.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_sha256_matches_rfc4231_test_vector_2() {
        let key = b"Jefe";
        let data = b"what do ya want for nothing?";
        assert_eq!(
            hmac_sha256_hex(key, data),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }
}
