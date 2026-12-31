//! Pushover notification channel adapter.
//!
//! Owns [`PushoverChannel`] implementing [`NotificationChannel`] via Pushover's Messages API
//! (`POST https://api.pushover.net/1/messages.json` or custom base URL override), clamping
//! priority to `-2..=1` (never sending emergency priority `2` without `retry`/`expire`).
//! Does *not* own outbox persistence or channel CRUD (`marquee-core::notifications`).

use anyhow::{Context, Result};
use async_trait::async_trait;
use serde_json::{Value, json};

use crate::http::{HttpClientFactory, read_limited_text, reject_cloud_metadata_url};
use crate::resilience::ClassifiedHttpError;

use super::{
    ChannelPublicConfig, ChannelSecretConfig, NotificationChannel, NotificationPayload,
    classified_http_error, format_plain_message, scrub_secrets_in_error_text,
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
        if pushover_msg.trim().is_empty() {
            return Err(ClassifiedHttpError::permanent(
                "Pushover message must not be empty",
            )
            .into());
        }
        let mut body = json!({
            "token": token,
            "user": user_key,
            "title": pushover_title,
            "message": pushover_msg,
            "priority": self.public_config.priority.unwrap_or(0).clamp(-2, 1),
        });
        if self.public_config.include_mobile_deep_links
            && let Some(ref link) = payload.deep_link
            && crate::mobile_push::validate_mobile_deep_link(link).is_ok()
        {
            body["url"] = json!(link.trim());
            body["url_title"] = json!("Open in Marquee");
        }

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
        if let Ok(raw_body) = read_limited_text(res, 64 * 1024).await
            && let Ok(val) = serde_json::from_str::<Value>(raw_body.trim())
            && val.get("status").and_then(Value::as_i64) == Some(0)
        {
            let detail = val
                .get("errors")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("; ")
                })
                .filter(|s| !s.is_empty())
                .map(|s| {
                    scrub_secrets_in_error_text(&s, &[token, user_key, url])
                        .chars()
                        .take(180)
                        .collect::<String>()
                })
                .unwrap_or_else(|| "Pushover API reported status=0".to_string());
            return Err(
                ClassifiedHttpError::permanent(format!("Pushover error: {detail}")).into(),
            );
        }
        Ok(())
    }
}
