//! Apprise API notification channel adapter (stateless `/notify` and stateful `/notify/{key}`).
//!
//! Owns [`AppriseChannel`] implementing [`NotificationChannel`] against an Apprise API server,
//! supporting both stateless URL lists (stored encrypted) and stateful server-side configuration
//! keys with optional tag filtering.
//! Does *not* own outbox persistence or channel CRUD (`marquee-core::notifications`).
//!
//! # Security & Protocol Quirks
//! - Uses `HttpClientFactory::get_or_build_no_redirects` with a 15-second request timeout and
//!   cloud-metadata SSRF rejection.
//! - Apprise URLs (e.g. `slack://TokenA/TokenB`, `mailto://user:pass@host`) and stateful config
//!   keys contain credentials and are scrubbed from every error string via `classified_http_error`.
//! - When both `username` and `token` are set, authenticates with HTTP Basic Auth; when only
//!   `token` is set, sends `Authorization: Bearer <token>`.

use std::time::Duration;

use anyhow::{Context, Result};
use async_trait::async_trait;
use serde_json::json;
use url::Url;

use crate::http::{HttpClientFactory, reject_cloud_metadata_url};
use crate::resilience::ClassifiedHttpError;

use super::{
    ChannelPublicConfig, ChannelSecretConfig, NotificationChannel, NotificationEvent,
    NotificationPayload, classified_http_error, format_plain_message,
};

const APPRISE_TIMEOUT: Duration = Duration::from_secs(15);

/// Maps a [`NotificationEvent`] to the Apprise API `type` enum (`info`, `success`, `warning`, `failure`).
pub const fn apprise_notification_type(event: NotificationEvent) -> &'static str {
    match event {
        NotificationEvent::DownloadFailed | NotificationEvent::HealthIssue => "failure",
        NotificationEvent::Import
        | NotificationEvent::Upgrade
        | NotificationEvent::RequestAvailable => "success",
        NotificationEvent::Delete | NotificationEvent::RequestDeclined => "warning",
        NotificationEvent::Grab
        | NotificationEvent::Rename
        | NotificationEvent::RequestPending
        | NotificationEvent::RequestApproved
        | NotificationEvent::Test => "info",
    }
}

/// Validates an Apprise stateful configuration key so it is safe to place in `/notify/{key}`.
pub fn validate_apprise_config_key(key: &str) -> Result<&str, &'static str> {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return Err("Apprise config key must not be empty");
    }
    if trimmed.chars().count() > 256 {
        return Err("Apprise config key must be at most 256 characters");
    }
    if trimmed.contains("..")
        || trimmed.chars().any(|c| {
            c.is_whitespace() || c.is_control() || matches!(c, '/' | '\\' | '?' | '#' | '%')
        })
    {
        return Err("Apprise config key contains invalid URL path characters");
    }
    Ok(trimmed)
}

/// Splits newline- or comma-separated Apprise service URLs into trimmed non-empty entries.
pub fn parse_apprise_urls(raw: &str) -> Vec<&str> {
    raw.split(['\n', '\r', ','])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

#[derive(Debug, Clone)]
pub struct AppriseChannel {
    http: HttpClientFactory,
    public_config: ChannelPublicConfig,
    secret_config: ChannelSecretConfig,
    allow_insecure_tls: bool,
}

impl AppriseChannel {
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

fn build_apprise_endpoint(base_url: &str, config_key: Option<&str>) -> Result<String, ClassifiedHttpError> {
    let mut parsed = Url::parse(base_url).map_err(|e| {
        ClassifiedHttpError::permanent(format!("Invalid Apprise API server URL: {e}"))
    })?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(ClassifiedHttpError::permanent(
            "Apprise API server URL must use http or https with a valid host",
        ));
    }
    let clean_path = parsed.path().trim_end_matches('/');
    let prefix = clean_path.strip_suffix("/notify").unwrap_or(clean_path);
    let new_path = match config_key {
        Some(key) => format!("{prefix}/notify/{key}"),
        None => format!("{prefix}/notify"),
    };
    parsed.set_path(&new_path);
    parsed.set_query(None);
    parsed.set_fragment(None);
    Ok(parsed.to_string())
}

#[async_trait]
impl NotificationChannel for AppriseChannel {
    async fn send(&self, payload: &NotificationPayload) -> Result<()> {
        let raw_url = self
            .public_config
            .url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                anyhow::Error::new(ClassifiedHttpError::permanent(
                    "Apprise API server URL is required",
                ))
            })?;
        reject_cloud_metadata_url(raw_url)
            .map_err(|e| anyhow::Error::new(ClassifiedHttpError::permanent(e.to_string())))?;

        let config_key = self
            .secret_config
            .apprise_config_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let raw_apprise_urls = self
            .secret_config
            .apprise_urls
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let parsed_urls: Vec<&str> = raw_apprise_urls.map(parse_apprise_urls).unwrap_or_default();

        let (endpoint, is_stateful) = if let Some(key) = config_key {
            let valid_key = validate_apprise_config_key(key)
                .map_err(|msg| anyhow::Error::new(ClassifiedHttpError::permanent(msg)))?;
            (build_apprise_endpoint(raw_url, Some(valid_key))?, true)
        } else if !parsed_urls.is_empty() {
            (build_apprise_endpoint(raw_url, None)?, false)
        } else {
            return Err(ClassifiedHttpError::permanent(
                "Apprise requires either Notification URLs (stateless) or a Config Key (stateful)",
            )
            .into());
        };

        let format = match self
            .public_config
            .apprise_format
            .as_deref()
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("markdown") => "markdown",
            _ => "text",
        };

        let full_body = format_plain_message(&payload.message, payload.details.as_ref());
        let mut body = json!({
            "title": payload.title.replace(['\r', '\n'], " "),
            "body": full_body,
            "type": apprise_notification_type(payload.event),
            "format": format,
        });

        if is_stateful {
            if let Some(tags) = self
                .public_config
                .apprise_tags
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                body["tag"] = json!(tags);
            }
        } else {
            body["urls"] = json!(parsed_urls.join(","));
        }

        let client = self
            .http
            .get_or_build_no_redirects(self.allow_insecure_tls, None)
            .await?;

        let mut req = client.post(&endpoint).timeout(APPRISE_TIMEOUT).json(&body);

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
                req = req.basic_auth(user, Some(pass));
            }
            (None, Some(tok)) => {
                req = req.bearer_auth(tok);
            }
            _ => {}
        }

        let res = req
            .send()
            .await
            .map_err(|e| e.without_url())
            .context("Failed to deliver Apprise notification")?;

        if !res.status().is_success() {
            let mut secrets: Vec<&str> = vec![raw_url];
            if let Some(tok) = token {
                secrets.push(tok);
            }
            if let Some(key) = config_key {
                secrets.push(key);
            }
            if let Some(raw_urls) = raw_apprise_urls {
                secrets.push(raw_urls);
            }
            for u in &parsed_urls {
                secrets.push(u);
            }
            return Err(classified_http_error("Apprise", res, &secrets).await.into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::{body_partial_json, header, header_regex, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    #[test]
    fn apprise_event_type_mapping_covers_all_events() {
        assert_eq!(apprise_notification_type(NotificationEvent::DownloadFailed), "failure");
        assert_eq!(apprise_notification_type(NotificationEvent::HealthIssue), "failure");
        assert_eq!(apprise_notification_type(NotificationEvent::Import), "success");
        assert_eq!(apprise_notification_type(NotificationEvent::Upgrade), "success");
        assert_eq!(apprise_notification_type(NotificationEvent::RequestAvailable), "success");
        assert_eq!(apprise_notification_type(NotificationEvent::Delete), "warning");
        assert_eq!(apprise_notification_type(NotificationEvent::RequestDeclined), "warning");
        assert_eq!(apprise_notification_type(NotificationEvent::Grab), "info");
        assert_eq!(apprise_notification_type(NotificationEvent::Rename), "info");
        assert_eq!(apprise_notification_type(NotificationEvent::RequestPending), "info");
        assert_eq!(apprise_notification_type(NotificationEvent::RequestApproved), "info");
        assert_eq!(apprise_notification_type(NotificationEvent::Test), "info");
    }

    #[test]
    fn apprise_config_key_rejects_percent_encoded_and_path_traversal() {
        assert_eq!(validate_apprise_config_key("homelab-key_1"), Ok("homelab-key_1"));
        assert!(validate_apprise_config_key("%2e%2e%2fother").is_err());
        assert!(validate_apprise_config_key("foo%2fbar").is_err());
        assert!(validate_apprise_config_key("../other").is_err());
        assert!(validate_apprise_config_key("foo/bar").is_err());
        assert!(validate_apprise_config_key("foo\\bar").is_err());
        assert!(validate_apprise_config_key("foo?bar=1").is_err());
        assert!(validate_apprise_config_key("foo#frag").is_err());
        assert!(validate_apprise_config_key("   ").is_err());
    }

    #[tokio::test]
    async fn apprise_stateless_and_basic_auth_and_error_redaction() {
        let srv = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/notify"))
            .and(header_regex("Authorization", r"^Basic "))
            .and(body_partial_json(json!({
                "urls": "slack://TokenA/TokenB,mailto://alice:pass@example.com",
                "type": "success",
                "format": "markdown"
            })))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&srv)
            .await;

        let ch = AppriseChannel::new(
            HttpClientFactory::new_default(),
            ChannelPublicConfig {
                url: Some(srv.uri()),
                username: Some("apprise-user".to_string()),
                apprise_format: Some("markdown".to_string()),
                ..Default::default()
            },
            ChannelSecretConfig {
                token: Some("apprise-pass".to_string()),
                apprise_urls: Some("slack://TokenA/TokenB\nmailto://alice:pass@example.com".to_string()),
                ..Default::default()
            },
            false,
        );
        ch.send(&NotificationPayload::new(
            NotificationEvent::Import,
            "Imported Movie",
            "Dune (2021) imported",
            None,
        ))
        .await
        .expect("stateless apprise delivery");

        // Error response echoing credentials must redact both URLs and config keys.
        let err_srv = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/notify/super-secret-key"))
            .and(header("Authorization", "Bearer apprise-bearer"))
            .respond_with(ResponseTemplate::new(424).set_body_json(json!({
                "error": "Failed key super-secret-key with token apprise-bearer"
            })))
            .expect(1)
            .mount(&err_srv)
            .await;

        let err_ch = AppriseChannel::new(
            HttpClientFactory::new_default(),
            ChannelPublicConfig {
                url: Some(format!("{}/notify", err_srv.uri())),
                apprise_tags: Some("alerts,ops".to_string()),
                ..Default::default()
            },
            ChannelSecretConfig {
                token: Some("apprise-bearer".to_string()),
                apprise_config_key: Some("super-secret-key".to_string()),
                ..Default::default()
            },
            false,
        );
        let err = err_ch
            .send(&NotificationPayload::new(
                NotificationEvent::HealthIssue,
                "Disk Full",
                "Root folder low space",
                None,
            ))
            .await
            .expect_err("424 must error");
        let msg = err.to_string();
        assert!(!msg.contains("super-secret-key"), "config_key leaked: {msg}");
        assert!(!msg.contains("apprise-bearer"), "bearer token leaked: {msg}");
    }
}
