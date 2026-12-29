//! Telegram Bot API notification channel adapter.
//!
//! Owns [`TelegramChannel`] implementing [`NotificationChannel`] via
//! `POST {base}/bot{token}/sendMessage` (`parse_mode: "HTML"`, 4,096-char limit).
//! Does *not* own outbox persistence or channel CRUD (`marquee-core::notifications`).
//! Invariants: requires JSON `{"ok": true}` on 2xx, parses `parameters.retry_after` on 429,
//! rejects `%`/path/control chars in bot tokens, and scrubs tokens from every error string.

use std::time::Duration;

use anyhow::{Context, Result};
use async_trait::async_trait;
use serde_json::{Value, json};
use url::Url;

use crate::http::{HttpClientFactory, read_limited_text, reject_cloud_metadata_url};
use crate::resilience::{ClassifiedHttpError, parse_rate_limit_retry_after};

use super::{
    ChannelPublicConfig, ChannelSecretConfig, NotificationChannel, NotificationPayload,
    extract_detail_fields, scrub_secrets_in_error_text,
};

const DEFAULT_TELEGRAM_API_BASE: &str = "https://api.telegram.org";

#[derive(Debug, Clone)]
pub struct TelegramChannel {
    http: HttpClientFactory,
    public_config: ChannelPublicConfig,
    secret_config: ChannelSecretConfig,
    allow_insecure_tls: bool,
}

impl TelegramChannel {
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
impl NotificationChannel for TelegramChannel {
    async fn send(&self, payload: &NotificationPayload) -> Result<()> {
        let raw_base = self
            .public_config
            .url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_TELEGRAM_API_BASE);
        reject_cloud_metadata_url(raw_base)
            .map_err(|e| anyhow::Error::new(ClassifiedHttpError::permanent(e.to_string())))?;
        let mut parsed_base = Url::parse(raw_base).map_err(|e| {
            anyhow::Error::new(ClassifiedHttpError::permanent(format!(
                "Invalid Telegram API base URL: {e}"
            )))
        })?;
        parsed_base.set_query(None);
        parsed_base.set_fragment(None);

        let token = self
            .secret_config
            .token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                anyhow::Error::new(ClassifiedHttpError::permanent(
                    "Telegram bot token is required",
                ))
            })?;
        if token.contains("..")
            || token.chars().any(|c| {
                c.is_whitespace() || c.is_control() || matches!(c, '?' | '#' | '/' | '\\' | '%')
            })
        {
            return Err(ClassifiedHttpError::permanent(
                "Telegram bot token contains invalid URL characters",
            )
            .into());
        }
        let chat_id = self
            .public_config
            .chat_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                anyhow::Error::new(ClassifiedHttpError::permanent(
                    "Telegram chat ID is required",
                ))
            })?;

        let client = self
            .http
            .get_or_build_no_redirects(self.allow_insecure_tls, None)
            .await?;

        let text = format_telegram_html(&payload.title, &payload.message, payload.details.as_ref());
        let bot_seg = format!("bot{token}");
        parsed_base
            .path_segments_mut()
            .map_err(|_| anyhow::anyhow!("Telegram API base URL must be hierarchical"))?
            .pop_if_empty()
            .push(&bot_seg)
            .push("sendMessage");

        let body = json!({
            "chat_id": chat_id,
            "text": text,
            "parse_mode": "HTML",
        });

        let res = client
            .post(parsed_base.as_str())
            .json(&body)
            .send()
            .await
            .map_err(|e| e.without_url())
            .context("Failed to deliver Telegram notification")?;

        if !res.status().is_success() {
            let status = res.status();
            let header_retry = matches!(
                status,
                reqwest::StatusCode::TOO_MANY_REQUESTS | reqwest::StatusCode::SERVICE_UNAVAILABLE
            )
            .then(|| parse_rate_limit_retry_after(res.headers()))
            .flatten();
            let body_text = read_limited_text(res, 64 * 1024).await.unwrap_or_default();
            let parsed_json = serde_json::from_str::<Value>(body_text.trim()).ok();
            let body_retry = (status == reqwest::StatusCode::TOO_MANY_REQUESTS)
                .then(|| parse_telegram_retry_after(parsed_json.as_ref()))
                .flatten();
            let desc = parsed_json
                .as_ref()
                .and_then(|v| v.get("description"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| sanitize_telegram_desc(s, token))
                .or_else(|| {
                    let trimmed = body_text.trim();
                    (!trimmed.is_empty()).then(|| sanitize_telegram_desc(trimmed, token))
                });
            let msg = match desc {
                Some(d) => format!("Telegram returned HTTP {status}: {d}"),
                None => format!("Telegram returned HTTP {status}"),
            };
            return Err(
                ClassifiedHttpError::from_status_and_retry(status, body_retry.or(header_retry), msg)
                    .into(),
            );
        }

        // Telegram Bot API requires `{"ok": true}` on success; proxies or error payloads may still
        // return HTTP 200 with `{"ok": false}` or non-JSON bodies.
        let raw_body = read_limited_text(res, 64 * 1024)
            .await
            .map_err(|e| ClassifiedHttpError::transient(format!("Failed reading Telegram response: {e}"), None))?;
        let val = serde_json::from_str::<Value>(raw_body.trim()).map_err(|_| {
            ClassifiedHttpError::permanent("Telegram API returned a non-JSON 2xx response")
        })?;
        match val.get("ok").and_then(Value::as_bool) {
            Some(true) => Ok(()),
            Some(false) => {
                let desc = val
                    .get("description")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| sanitize_telegram_desc(s, token))
                    .unwrap_or_else(|| "Telegram API reported ok=false".to_string());
                let code = val.get("error_code").and_then(Value::as_u64);
                let is_transient = matches!(code, Some(429 | 500..=599));
                let retry_after = (code == Some(429))
                    .then(|| parse_telegram_retry_after(Some(&val)))
                    .flatten();
                let err = if is_transient {
                    ClassifiedHttpError::transient(format!("Telegram error: {desc}"), retry_after)
                } else {
                    ClassifiedHttpError::permanent(format!("Telegram error: {desc}"))
                };
                Err(err.into())
            }
            None => Err(ClassifiedHttpError::permanent(
                "Telegram API response missing 'ok' boolean field",
            )
            .into()),
        }
    }
}

fn sanitize_telegram_desc(raw: &str, token: &str) -> String {
    let single_line = raw.replace(['\r', '\n'], " ");
    scrub_secrets_in_error_text(&single_line, &[token])
        .chars()
        .take(180)
        .collect()
}

fn parse_telegram_retry_after(val: Option<&Value>) -> Option<Duration> {
    let secs = val?
        .get("parameters")?
        .get("retry_after")?
        .as_u64()?;
    Some(Duration::from_secs(secs.min(1800)))
}

fn format_telegram_html(title: &str, message: &str, details: Option<&Value>) -> String {
    const TELEGRAM_MAX_CHARS: usize = 4096;
    let esc_title = escape_html(title);
    let esc_msg = escape_html(message);
    let mut text = format!("<b>{esc_title}</b>\n{esc_msg}");
    let detail_fields = extract_detail_fields(details);
    if !detail_fields.is_empty() {
        let mut details_added = false;
        for (k, v) in detail_fields {
            let line = format!("\n<b>{}:</b> {}", escape_html(&k), escape_html(&v));
            let extra = if details_added { 0 } else { 1 } + line.chars().count();
            if text.chars().count() + extra > TELEGRAM_MAX_CHARS {
                break;
            }
            if !details_added {
                text.push('\n');
                details_added = true;
            }
            text.push_str(&line);
        }
    }
    if text.chars().count() <= TELEGRAM_MAX_CHARS {
        return text;
    }

    // Truncate plain title/message before HTML-escaping so entities/tags can never be split.
    let safe_title_raw: String = title.chars().take(200).collect();
    let esc_title = escape_html(&safe_title_raw);
    let overhead = "<b></b>\n".len() + esc_title.chars().count() + 1;
    let budget = TELEGRAM_MAX_CHARS.saturating_sub(overhead);
    let mut msg_limit = budget.min(message.chars().count());
    loop {
        let slice: String = message.chars().take(msg_limit).collect();
        let candidate = if msg_limit < message.chars().count() {
            format!("<b>{esc_title}</b>\n{}…", escape_html(&slice))
        } else {
            format!("<b>{esc_title}</b>\n{}", escape_html(&slice))
        };
        if candidate.chars().count() <= TELEGRAM_MAX_CHARS || msg_limit == 0 {
            return candidate;
        }
        msg_limit = msg_limit.saturating_sub(32);
    }
}

fn escape_html(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use crate::notifications::NotificationEvent;

    use super::*;

    #[tokio::test]
    async fn telegram_rejects_http_200_with_ok_false_and_redacts_token() {
        let srv = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/bot123:supersecret/sendMessage"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "ok": false,
                "error_code": 400,
                "description": "Bad Request: chat not found for 123:supersecret"
            })))
            .mount(&srv)
            .await;

        let ch = TelegramChannel::new(
            HttpClientFactory::new_default(),
            ChannelPublicConfig {
                url: Some(srv.uri()),
                chat_id: Some("-100123".to_string()),
                ..Default::default()
            },
            ChannelSecretConfig::default().with_token("123:supersecret"),
            false,
        );
        let err = ch
            .send(&NotificationPayload::new(
                NotificationEvent::Test,
                "Test",
                "Hello",
                None,
            ))
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("chat not found"));
        assert!(!msg.contains("123:supersecret"));
        assert!(err.downcast_ref::<ClassifiedHttpError>().unwrap().permanent);
    }

    #[tokio::test]
    async fn telegram_rejects_percent_in_token_and_parses_retry_after_on_429() {
        let ch = TelegramChannel::new(
            HttpClientFactory::new_default(),
            ChannelPublicConfig {
                url: Some("https://api.telegram.org".to_string()),
                chat_id: Some("-100".to_string()),
                ..Default::default()
            },
            ChannelSecretConfig::default().with_token("123:bad%2ftok"),
            false,
        );
        let err = ch
            .send(&NotificationPayload::new(NotificationEvent::Test, "T", "M", None))
            .await
            .unwrap_err();
        assert!(err.downcast_ref::<ClassifiedHttpError>().unwrap().permanent);

        let srv = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/bot123:oktok/sendMessage"))
            .respond_with(ResponseTemplate::new(429).set_body_json(json!({
                "ok": false,
                "error_code": 429,
                "description": "Too Many Requests: retry after 17",
                "parameters": { "retry_after": 17 }
            })))
            .mount(&srv)
            .await;

        let ch429 = TelegramChannel::new(
            HttpClientFactory::new_default(),
            ChannelPublicConfig {
                url: Some(srv.uri()),
                chat_id: Some("-100".to_string()),
                ..Default::default()
            },
            ChannelSecretConfig::default().with_token("123:oktok"),
            false,
        );
        let err429 = ch429
            .send(&NotificationPayload::new(NotificationEvent::Test, "T", "M", None))
            .await
            .unwrap_err();
        let classified = err429.downcast_ref::<ClassifiedHttpError>().unwrap();
        assert!(!classified.permanent);
        assert_eq!(classified.retry_after, Some(Duration::from_secs(17)));
    }
}
