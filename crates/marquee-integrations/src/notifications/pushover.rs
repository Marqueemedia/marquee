//! Pushover notification channel adapter.
//!
//! Owns [`PushoverChannel`] implementing [`NotificationChannel`] via Pushover's Messages API
//! (`POST https://api.pushover.net/1/messages.json` or custom base URL override), clamping
//! priority to `-2..=1` (never sending emergency priority `2` without `retry`/`expire`).
//! Does *not* own outbox persistence or channel CRUD (`marquee-core::notifications`).

use anyhow::{Context, Result};
use async_trait::async_trait;
use serde_json::json;

use crate::http::{HttpClientFactory, reject_cloud_metadata_url};
use crate::resilience::ClassifiedHttpError;

use super::{
    ChannelPublicConfig, ChannelSecretConfig, NotificationChannel, NotificationPayload,
    classified_http_error, format_plain_message,
};

const DEFAULT_PUSHOVER_URL: &str = "https://api.pushover.net/1/messages.json";

#[derive(Debug, Clone)]
pub struct PushoverChannel {
    http: HttpClientFactory,
    public_config: ChannelPublicConfig,
    secret_config: ChannelSecretConfig,
    allow_insecure_tls: bool,
}

impl PushoverChannel {
    pub fn new(
        http: HttpClientFactory,
        public_config: ChannelPublicConfig,
        secret_config: ChannelSecretConfig,
        allow_insecure_tls: bool,
    ) -> Self {
        Self {
            http,
            public_config,
            secret_config,
            allow_insecure_tls,
        }
    }
}

#[async_trait]
impl NotificationChannel for PushoverChannel {
    async fn send(&self, payload: &NotificationPayload) -> Result<()> {
        let url = self
            .public_config
            .url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_PUSHOVER_URL);
        reject_cloud_metadata_url(url)
            .map_err(|e| anyhow::Error::new(ClassifiedHttpError::permanent(e.to_string())))?;

        let token = self
            .secret_config
            .token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                anyhow::Error::new(ClassifiedHttpError::permanent(
                    "Pushover API token is required",
                ))
            })?;
        let user_key = self
            .secret_config
            .user_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                anyhow::Error::new(ClassifiedHttpError::permanent(
                    "Pushover user key is required",
                ))
            })?;

        let client = self
            .http
            .get_or_build_no_redirects(self.allow_insecure_tls, None)
            .await?;

        let pushover_title: String = payload.title.chars().take(250).collect();
        let pushover_msg: String = format_plain_message(&payload.message, payload.details.as_ref())
            .chars()
            .take(1024)
            .collect();
        let body = json!({
            "token": token,
            "user": user_key,
            "title": pushover_title,
            "message": pushover_msg,
            "priority": self.public_config.priority.unwrap_or(0).clamp(-2, 1),
        });

        let res = client
            .post(url)
            .json(&body)
            .send()
            .await
            .map_err(|e| e.without_url())
            .context("Failed to deliver Pushover notification")?;

        if !res.status().is_success() {
            return Err(classified_http_error("Pushover", res, &[token, user_key, url])
                .await
                .into());
        }
        Ok(())
    }
}
