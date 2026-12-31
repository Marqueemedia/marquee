//! Gotify notification channel adapter.
//!
//! Owns [`GotifyChannel`] implementing [`NotificationChannel`] via `POST {base}/message` with
//! `X-Gotify-Key` header (never `?token=` query string) and priority `0..=10`.
//! Does *not* own outbox persistence or channel CRUD (`marquee-core::notifications`).

use anyhow::{Context, Result};
use async_trait::async_trait;
use serde_json::json;
use url::Url;

use crate::http::{HttpClientFactory, reject_cloud_metadata_url};
use crate::resilience::ClassifiedHttpError;

use super::{
    ChannelPublicConfig, ChannelSecretConfig, NotificationChannel, NotificationPayload,
    classified_http_error, format_plain_message, validate_http_header_token,
};

#[derive(Debug, Clone)]
pub struct GotifyChannel {
    http: HttpClientFactory,
    public_config: ChannelPublicConfig,
    secret_config: ChannelSecretConfig,
    allow_insecure_tls: bool,
}

impl GotifyChannel {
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
impl NotificationChannel for GotifyChannel {
    async fn send(&self, payload: &NotificationPayload) -> Result<()> {
        let raw_base = self
            .public_config
            .url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                anyhow::Error::new(ClassifiedHttpError::permanent(
                    "Gotify server URL is required",
                ))
            })?;
        reject_cloud_metadata_url(raw_base)
            .map_err(|e| anyhow::Error::new(ClassifiedHttpError::permanent(e.to_string())))?;
        let mut parsed = Url::parse(raw_base).map_err(|e| {
            anyhow::Error::new(ClassifiedHttpError::permanent(format!(
                "Invalid Gotify server URL: {e}"
            )))
        })?;
        let trimmed_path = parsed.path().trim_end_matches('/').to_string();
        if !trimmed_path.ends_with("/message") {
            let next_path = if trimmed_path.is_empty() {
                "/message".to_string()
            } else {
                format!("{trimmed_path}/message")
            };
            parsed.set_path(&next_path);
        }
        parsed.set_query(None);
        parsed.set_fragment(None);
        let url = parsed.as_str();

        let token = self
            .secret_config
            .token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                anyhow::Error::new(ClassifiedHttpError::permanent(
                    "Gotify app token is required",
                ))
            })?;
        validate_http_header_token("Gotify app token", token)?;

        let client = self
            .http
            .get_or_build_no_redirects(self.allow_insecure_tls, None)
            .await?;

        let mut body = json!({
            "title": payload.title,
            "message": format_plain_message(&payload.message, payload.details.as_ref()),
            "priority": self.public_config.priority.unwrap_or(5).clamp(0, 10),
        });
        if self.public_config.include_mobile_deep_links
            && let Some(ref link) = payload.deep_link
            && crate::mobile_push::validate_mobile_deep_link(link).is_ok()
        {
            body["extras"] = json!({
                "client::notification": {
                    "click": { "url": link.trim() }
                }
            });
        }

        let res = client
            .post(url)
            .header("X-Gotify-Key", token)
            .json(&body)
            .send()
            .await
            .map_err(|e| e.without_url())
            .context("Failed to deliver Gotify notification")?;

        if !res.status().is_success() {
            return Err(classified_http_error("Gotify", res, &[token, url])
                .await
                .into());
        }
        Ok(())
    }
}
