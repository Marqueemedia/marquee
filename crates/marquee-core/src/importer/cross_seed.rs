//! Post-import Cross-Seed outbox consumer.
//!
//! Owns [`CrossSeedOutboxHandler`] for `OUTBOX_TOPIC_CROSS_SEED_WEBHOOK`, translating
//! committed import events into SSRF-validated webhook calls via
//! [`marquee_integrations::send_cross_seed_webhook`]. Does *not* own automation settings
//! persistence (`crate::settings`) or HTTP wire transport (`marquee-integrations`).

use async_trait::async_trait;
use marquee_integrations::http::{HttpClientFactory, validate_base_url};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::media_fs::OUTBOX_TOPIC_CROSS_SEED_WEBHOOK;
use crate::outbox::{OutboxDispatchError, OutboxHandler};
use crate::settings::SettingsService;

/// Outbox consumer for `OUTBOX_TOPIC_CROSS_SEED_WEBHOOK`.
///
/// Reads the configured `cross_seed_webhook_url` and encrypted `cross_seed_api_key`
/// from [`SettingsService`], validates SSRF rules, and POSTs `{ "path": ... }` to Cross-Seed.
pub struct CrossSeedOutboxHandler {
    settings: SettingsService,
    http: HttpClientFactory,
}

impl CrossSeedOutboxHandler {
    pub fn new(settings: SettingsService, http: HttpClientFactory) -> Self {
        Self { settings, http }
    }
}

fn build_cross_seed_payload(payload: &Value) -> Value {
    let path = payload
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut body = serde_json::Map::new();
    body.insert("path".to_string(), json!(path));
    if let Some(info_hash) = payload
        .get("info_hash")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        body.insert("infoHash".to_string(), json!(info_hash));
    }
    Value::Object(body)
}

#[async_trait]
impl OutboxHandler for CrossSeedOutboxHandler {
    async fn dispatch(&self, topic: &str, payload: &Value) -> Result<(), anyhow::Error> {
        let cancel = CancellationToken::new();
        self.dispatch_with_cancel(topic, payload, &cancel).await
    }

    async fn dispatch_with_cancel(
        &self,
        topic: &str,
        payload: &Value,
        cancel: &CancellationToken,
    ) -> Result<(), anyhow::Error> {
        if topic != OUTBOX_TOPIC_CROSS_SEED_WEBHOOK {
            return Ok(());
        }
        if cancel.is_cancelled() {
            return Err(OutboxDispatchError::transient("Cross-Seed dispatch cancelled", None).into());
        }
        let automation = self.settings.get_automation().await?;
        let Some(webhook_url) = automation
            .cross_seed_webhook_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(());
        };
        let validated_url = validate_base_url(webhook_url, "").map_err(|e| {
            anyhow::Error::new(OutboxDispatchError::permanent(format!(
                "Cross-Seed webhook URL blocked by SSRF policy: {e}"
            )))
        })?;
        let secrets = self.settings.get_automation_secrets().await?;
        let path = payload
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let body = build_cross_seed_payload(payload);
        let api_key = secrets
            .cross_seed_api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        marquee_integrations::send_cross_seed_webhook(
            &self.http,
            &validated_url,
            api_key,
            false,
            &body,
            cancel,
        )
        .await
        .map_err(|err| {
            if err.permanent {
                anyhow::Error::new(OutboxDispatchError::permanent(err.message))
            } else {
                anyhow::Error::new(OutboxDispatchError::transient(err.message, err.retry_after))
            }
        })?;
        tracing::info!(path, "dispatched Cross-Seed webhook");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cross_seed_payload_omits_empty_info_hash() {
        let without_hash = build_cross_seed_payload(&json!({
            "path": "/media/Movies/Dune (2024)/Dune.mkv",
            "info_hash": "",
        }));
        assert_eq!(
            without_hash,
            json!({ "path": "/media/Movies/Dune (2024)/Dune.mkv" })
        );
        assert!(without_hash.get("infoHash").is_none());

        let with_whitespace_hash = build_cross_seed_payload(&json!({
            "path": "/media/Movies/Dune (2024)/Dune.mkv",
            "info_hash": "   ",
        }));
        assert!(with_whitespace_hash.get("infoHash").is_none());

        let with_hash = build_cross_seed_payload(&json!({
            "path": "/media/Movies/Dune (2024)/Dune.mkv",
            "info_hash": "abcdef123456",
        }));
        assert_eq!(
            with_hash,
            json!({
                "path": "/media/Movies/Dune (2024)/Dune.mkv",
                "infoHash": "abcdef123456",
            })
        );
    }
}
