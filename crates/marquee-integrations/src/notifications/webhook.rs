//! Generic outbound JSON webhook notification channel adapter.
//!
//! Owns [`WebhookChannel`] implementing [`NotificationChannel`] via `POST {url}` with
//! `X-Marquee-Event` and optional `X-Marquee-Signature-256` (`sha256=<hmac-hex>`) headers.
//! Does *not* own outbox persistence or channel CRUD (`marquee-core::notifications`).

use anyhow::{Context, Result};
use async_trait::async_trait;

use crate::http::{HttpClientFactory, reject_cloud_metadata_url};
use crate::resilience::ClassifiedHttpError;

use super::{
    ChannelPublicConfig, ChannelSecretConfig, NotificationChannel, NotificationPayload,
    classified_http_error, hmac_sha256_hex,
};

#[derive(Debug, Clone)]
pub struct WebhookChannel {
    http: HttpClientFactory,
    public_config: ChannelPublicConfig,
    secret_config: ChannelSecretConfig,
    allow_insecure_tls: bool,
}

impl WebhookChannel {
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
impl NotificationChannel for WebhookChannel {
    async fn send(&self, payload: &NotificationPayload) -> Result<()> {
        let url = self
            .public_config
            .url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                anyhow::Error::new(ClassifiedHttpError::permanent("Webhook URL is required"))
            })?;
        reject_cloud_metadata_url(url)
            .map_err(|e| anyhow::Error::new(ClassifiedHttpError::permanent(e.to_string())))?;

        let client = self
            .http
            .get_or_build_no_redirects(self.allow_insecure_tls, None)
            .await?;

        let body_bytes =
            serde_json::to_vec(payload).context("Failed to serialize webhook payload")?;
        let sig_header = self
            .secret_config
            .signing_secret
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|secret| format!("sha256={}", hmac_sha256_hex(secret.as_bytes(), &body_bytes)));

        let mut req = client
            .post(url)
            .header("Content-Type", "application/json")
            .header("X-Marquee-Event", payload.event.as_str())
            .body(body_bytes);

        if let Some(sig_val) = sig_header {
            req = req.header("X-Marquee-Signature-256", sig_val);
        }

        let res = req
            .send()
            .await
            .map_err(|e| e.without_url())
            .context("Failed to deliver outbound webhook")?;

        if !res.status().is_success() {
            let mut secrets = vec![url];
            if let Some(sec) = self
                .secret_config
                .signing_secret
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                secrets.push(sec);
            }
            return Err(classified_http_error("Webhook", res, &secrets).await.into());
        }
        Ok(())
    }
}
