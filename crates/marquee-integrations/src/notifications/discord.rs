//! Discord webhook notification channel adapter.
//!
//! Owns [`DiscordChannel`] implementing [`NotificationChannel`] via `POST <webhook_url>` with
//! rich embeds obeying Discord's per-field and 6,000-character total embed limits, optional
//! `username` override, and webhook token redaction on error.
//! Does *not* own outbox persistence or channel CRUD (`marquee-core::notifications`).

use anyhow::{Context, Result};
use async_trait::async_trait;
use serde_json::{Value, json};
use url::Url;

use crate::http::{HttpClientFactory, reject_cloud_metadata_url};
use crate::resilience::ClassifiedHttpError;

use super::{
    ChannelPublicConfig, ChannelSecretConfig, NotificationChannel, NotificationPayload,
    classified_http_error, extract_detail_fields,
};

#[derive(Debug, Clone)]
pub struct DiscordChannel {
    http: HttpClientFactory,
    public_config: ChannelPublicConfig,
    secret_config: ChannelSecretConfig,
    allow_insecure_tls: bool,
}

impl DiscordChannel {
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
impl NotificationChannel for DiscordChannel {
    async fn send(&self, payload: &NotificationPayload) -> Result<()> {
        let url = self
            .secret_config
            .webhook_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                anyhow::Error::new(ClassifiedHttpError::permanent(
                    "Discord webhook URL is required",
                ))
            })?;
        reject_cloud_metadata_url(url)
            .map_err(|e| anyhow::Error::new(ClassifiedHttpError::permanent(e.to_string())))?;

        let client = self
            .http
            .get_or_build_no_redirects(self.allow_insecure_tls, None)
            .await?;

        let detail_fields = extract_detail_fields(payload.details.as_ref());
        let discord_title: String = payload.title.chars().take(256).collect();
        let footer_text = format!("Marquee · {}", payload.event.as_str());
        let base_chars = discord_title.chars().count() + footer_text.chars().count();
        let mut fields_json = Vec::new();
        let mut field_chars = 0usize;
        for (name, value) in detail_fields {
            let name_trunc: String = name.trim().chars().take(256).collect();
            let val_trunc: String = value.trim().chars().take(1024).collect();
            if name_trunc.is_empty() || val_trunc.is_empty() {
                continue;
            }
            let entry_chars = name_trunc.chars().count() + val_trunc.chars().count();
            if base_chars + field_chars + entry_chars > 5800 {
                break;
            }
            field_chars += entry_chars;
            fields_json.push(json!({
                "name": name_trunc,
                "value": val_trunc,
                "inline": val_trunc.chars().count() <= 40,
            }));
        }
        let desc_budget = 6000usize
            .saturating_sub(base_chars)
            .saturating_sub(field_chars)
            .min(4096);
        let discord_desc: String = payload.message.chars().take(desc_budget).collect();
        let mut embed = json!({
            "title": discord_title,
            "description": discord_desc,
            "color": payload.event.discord_color(),
            "footer": { "text": footer_text },
            "timestamp": payload.timestamp.to_rfc3339(),
        });
        if !fields_json.is_empty() {
            embed["fields"] = Value::Array(fields_json);
        }

        let mut body = json!({ "embeds": [embed] });
        if let Some(username) = self
            .public_config
            .username
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let truncated_user: String = username.chars().take(80).collect();
            body["username"] = json!(truncated_user);
        }

        let res = client
            .post(url)
            .json(&body)
            .send()
            .await
            .map_err(|e| e.without_url())
            .context("Failed to deliver Discord webhook")?;

        if !res.status().is_success() {
            let token_seg = extract_discord_webhook_token(url).unwrap_or_default();
            let err = if token_seg.is_empty() {
                classified_http_error("Discord", res, &[url]).await
            } else {
                classified_http_error("Discord", res, &[url, &token_seg]).await
            };
            return Err(err.into());
        }
        Ok(())
    }
}

fn extract_discord_webhook_token(raw_url: &str) -> Option<String> {
    let parsed = Url::parse(raw_url).ok()?;
    let segs: Vec<&str> = parsed
        .path_segments()?
        .filter(|s| !s.is_empty())
        .collect();
    if let Some(pos) = segs.iter().position(|s| s.eq_ignore_ascii_case("webhooks"))
        && let Some(token) = segs.get(pos + 2)
    {
        return Some((*token).to_string());
    }
    segs.last().map(|s| (*s).to_string())
}
