//! ntfy notification channel adapter.
//!
//! Owns [`NtfyChannel`] implementing [`NotificationChannel`] via ntfy's JSON publish endpoint
//! (preserving reverse-proxy subpaths and UTF-8/emoji titles cleanly).
//! Does *not* own outbox persistence or channel CRUD (`marquee-core::notifications`).
//! Invariant: uses Basic Auth when `username`+`token` are set, Bearer auth when only `token`
//! is set, and caps JSON message bodies at 4,096 UTF-8 bytes.

use anyhow::{Context, Result};
use async_trait::async_trait;
use serde_json::json;
use url::Url;

use crate::http::{HttpClientFactory, reject_cloud_metadata_url};
use crate::resilience::ClassifiedHttpError;

use super::{
    ChannelPublicConfig, ChannelSecretConfig, NotificationChannel, NotificationPayload,
    classified_http_error, format_plain_message, percent_decode_segment,
    validate_basic_auth_username, validate_http_header_token,
};

const NTFY_MAX_MESSAGE_BYTES: usize = 4096;

fn truncate_utf8_bytes(raw: &str, max_bytes: usize) -> &str {
    if raw.len() <= max_bytes {
        return raw;
    }
    let mut end = max_bytes;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    &raw[..end]
}

#[derive(Debug, Clone)]
pub struct NtfyChannel {
    http: HttpClientFactory,
    public_config: ChannelPublicConfig,
    secret_config: ChannelSecretConfig,
    allow_insecure_tls: bool,
}

impl NtfyChannel {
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
impl NotificationChannel for NtfyChannel {
    async fn send(&self, payload: &NotificationPayload) -> Result<()> {
        let raw_url = self
            .public_config
            .url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                anyhow::Error::new(ClassifiedHttpError::permanent(
                    "ntfy topic URL is required",
                ))
            })?;
        reject_cloud_metadata_url(raw_url)
            .map_err(|e| anyhow::Error::new(ClassifiedHttpError::permanent(e.to_string())))?;

        let parsed = Url::parse(raw_url).map_err(|e| {
            anyhow::Error::new(ClassifiedHttpError::permanent(format!(
                "Invalid ntfy topic URL: {e}"
            )))
        })?;
        let segments: Vec<&str> = parsed
            .path_segments()
            .map(|s| s.filter(|seg| !seg.is_empty()).collect())
            .unwrap_or_default();
        let Some(raw_topic) = segments.last().copied() else {
            return Err(ClassifiedHttpError::permanent(
                "ntfy URL must include a topic path segment (e.g. https://ntfy.sh/my-topic)",
            )
            .into());
        };
        let topic_name = percent_decode_segment(raw_topic);

        let prefix_segments = &segments[..segments.len() - 1];
        let mut root = parsed.clone();
        if prefix_segments.is_empty() {
            root.set_path("/");
        } else {
            root.set_path(&format!("/{}/", prefix_segments.join("/")));
        }
        root.set_query(None);
        root.set_fragment(None);

        let client = self
            .http
            .get_or_build_no_redirects(self.allow_insecure_tls, None)
            .await?;

        let full_message = format_plain_message(&payload.message, payload.details.as_ref());
        let capped_message = truncate_utf8_bytes(&full_message, NTFY_MAX_MESSAGE_BYTES);
        let mut body = json!({
            "topic": topic_name,
            "title": payload.title.replace(['\r', '\n'], " "),
            "message": capped_message,
            "tags": ["marquee", payload.event.as_str()],
        });
        if let Some(prio) = self.public_config.priority {
            body["priority"] = json!(prio.clamp(1, 5));
        }
        if self.public_config.include_mobile_deep_links
            && let Some(ref link) = payload.deep_link
            && crate::mobile_push::validate_mobile_deep_link(link).is_ok()
        {
            body["click"] = json!(link.trim());
        }
        let mut req = client.post(root.as_str()).json(&body);

        let username = self
            .public_config
            .username
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let token = self
            .secret_config
            .token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        match (username, token) {
            (Some(user), Some(pass)) => {
                validate_basic_auth_username(user)?;
                validate_http_header_token("ntfy auth token", pass)?;
                req = req.basic_auth(user, Some(pass));
            }
            (None, Some(tok)) => {
                validate_http_header_token("ntfy auth token", tok)?;
                req = req.bearer_auth(tok);
            }
            _ => {}
        }

        let res = req
            .send()
            .await
            .map_err(|e| e.without_url())
            .context("Failed to deliver ntfy notification")?;

        if !res.status().is_success() {
            let mut secrets = vec![raw_url];
            if let Some(tok) = token {
                secrets.push(tok);
            }
            return Err(classified_http_error("ntfy", res, &secrets).await.into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::{header, header_regex, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use crate::notifications::NotificationEvent;

    use super::*;

    #[tokio::test]
    async fn ntfy_uses_basic_auth_when_username_and_token_both_set() {
        let srv = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/"))
            .and(header_regex("Authorization", r"^Basic "))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&srv)
            .await;

        let ch = NtfyChannel::new(
            HttpClientFactory::new_default(),
            ChannelPublicConfig {
                url: Some(format!("{}/my-topic", srv.uri())),
                username: Some("ntfy-user".to_string()),
                ..Default::default()
            },
            ChannelSecretConfig::default().with_token("ntfy-pass"),
            false,
        );
        ch.send(&NotificationPayload::new(
            NotificationEvent::Test,
            "Test",
            "Hello",
            None,
        ))
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn ntfy_uses_bearer_auth_when_only_token_set() {
        let srv = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/"))
            .and(header("Authorization", "Bearer tk_secret"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&srv)
            .await;

        let ch = NtfyChannel::new(
            HttpClientFactory::new_default(),
            ChannelPublicConfig {
                url: Some(format!("{}/my-topic", srv.uri())),
                ..Default::default()
            },
            ChannelSecretConfig::default().with_token("tk_secret"),
            false,
        );
        ch.send(&NotificationPayload::new(
            NotificationEvent::Test,
            "Test",
            "Hello",
            None,
        ))
        .await
        .unwrap();
    }
}
