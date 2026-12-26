//! Pluggable Notification Channel target framework (Discord, Email, ntfy, Gotify, Pushover, Telegram, Webhook, Apprise, Custom Script).
//!
//! Owns the [`NotificationChannel`] trait, [`build_notification_channel`] factory,
//! [`HttpNotificationChannel`] wrapper, and submodule re-exports (`capabilities`, `types`,
//! `formatting`). Each concrete provider lives in its own file.
//! Does *not* own DB persistence, outbox dispatch, or secret encryption (`marquee-core::notifications`).

pub mod apprise;
pub mod capabilities;
pub mod custom_script;
pub mod discord;
pub mod email;
pub mod formatting;
pub mod gotify;
pub mod ntfy;
pub mod pushover;
pub mod telegram;
pub mod types;
pub mod webhook;

use std::path::PathBuf;

use anyhow::Result;
use async_trait::async_trait;

use marquee_domain::NotificationChannelType;

use crate::http::HttpClientFactory;

pub use apprise::{
    AppriseChannel, apprise_notification_type, parse_apprise_urls, validate_apprise_config_key,
};
pub use capabilities::{NotificationChannelCapabilities, notification_channel_capabilities};
pub use custom_script::{
    CustomScriptChannel, DEFAULT_SCRIPT_TIMEOUT_SECS, MAX_SCRIPT_ARG_LEN, MAX_SCRIPT_ARGS,
    MAX_SCRIPT_TIMEOUT_SECS, MIN_SCRIPT_TIMEOUT_SECS, validate_custom_script_path,
    validate_custom_script_path_with_allowlist, validate_script_args,
};
pub use discord::DiscordChannel;
pub use email::{EmailChannel, MAX_EMAIL_RECIPIENTS, validate_email_recipients};
pub(crate) use formatting::extract_detail_fields;
pub use formatting::hmac_sha256_hex;
pub(in crate::notifications) use formatting::{
    classified_http_error, classified_http_error_with_options, format_plain_message,
    percent_decode_segment, scrub_secrets_in_error_text, validate_basic_auth_username,
    validate_http_header_token,
};
pub use gotify::GotifyChannel;
pub use ntfy::NtfyChannel;
pub use pushover::PushoverChannel;
pub use telegram::TelegramChannel;
pub use types::{
    ChannelPublicConfig, ChannelSecretConfig, NotificationEvent, NotificationPayload,
};
pub use webhook::WebhookChannel;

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

/// Convenience struct wrapper delegating to [`build_notification_channel_with_data_dir`].
#[derive(Debug, Clone)]
pub struct HttpNotificationChannel {
    pub http: HttpClientFactory,
    pub channel_type: NotificationChannelType,
    pub public_config: ChannelPublicConfig,
    pub secret_config: ChannelSecretConfig,
    pub allow_insecure_tls: bool,
    pub excluded_data_dir: Option<PathBuf>,
}

#[async_trait]
impl NotificationChannel for HttpNotificationChannel {
    async fn send(&self, payload: &NotificationPayload) -> Result<()> {
        build_notification_channel_with_data_dir(
            self.http.clone(),
            self.channel_type,
            self.public_config.clone(),
            self.secret_config.clone(),
            self.allow_insecure_tls,
            self.excluded_data_dir.clone(),
        )
        .send(payload)
        .await
    }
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
