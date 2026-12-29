//! Post-import Cross-Seed outbox consumer.
//!
//! Owns [`CrossSeedOutboxHandler`] for `OUTBOX_TOPIC_CROSS_SEED_WEBHOOK`, translating
//! committed import events into SSRF-validated webhook calls via
//! [`marquee_integrations::send_cross_seed_webhook`]. Does *not* own automation settings
//! persistence (`crate::settings`) or HTTP wire transport (`marquee-integrations`).

use async_trait::async_trait;
use marquee_integrations::downloads::normalize_infohash;
use marquee_integrations::http::HttpClientFactory;
use secrecy::SecretString;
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

fn build_cross_seed_payload(payload: &Value) -> Result<(String, Value), OutboxDispatchError> {
    // Cross-Seed v6 `/api/webhook` treats `infoHash` and `path` as mutually exclusive (sending both returns 400).
    if let Some(info_hash) = payload
        .get("info_hash")
        .and_then(Value::as_str)
        .and_then(normalize_infohash)
    {
        return Ok((
            format!("infoHash:{info_hash}"),
            json!({ "infoHash": info_hash }),
        ));
    }
    let raw_path = payload
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if raw_path.is_empty() || raw_path.chars().any(char::is_control) {
        return Err(OutboxDispatchError::permanent(
            "Cross-Seed outbox event is missing both a valid info_hash and a valid non-empty path",
        ));
    }
    Ok((raw_path.to_string(), json!({ "path": raw_path })))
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
        let (target_label, body) = build_cross_seed_payload(payload).map_err(anyhow::Error::new)?;
        let secrets = self.settings.get_automation_secrets().await?;
        let api_key = secrets
            .cross_seed_api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| SecretString::from(s.to_string()));

        marquee_integrations::send_cross_seed_webhook(
            &self.http,
            webhook_url,
            api_key.as_ref(),
            automation.cross_seed_allow_insecure_tls,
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
        tracing::info!(target = %target_label, "dispatched Cross-Seed webhook");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cross_seed_payload_validates_path_and_normalizes_info_hash() {
        assert!(build_cross_seed_payload(&json!({ "path": "" })).is_err());
        assert!(build_cross_seed_payload(&json!({ "path": "/media/bad\npath" })).is_err());
        assert!(
            build_cross_seed_payload(&json!({ "path": "", "info_hash": "not-a-valid-infohash" }))
                .is_err()
        );

        let without_hash = build_cross_seed_payload(&json!({
            "path": "/media/Movies/Dune (2024)/Dune.mkv",
            "info_hash": "",
        }))
        .unwrap()
        .1;
        assert_eq!(
            without_hash,
            json!({ "path": "/media/Movies/Dune (2024)/Dune.mkv" })
        );
        assert!(without_hash.get("infoHash").is_none());

        // Non-hex / invalid-length info_hash falls back to path-only payload.
        let invalid_hash = build_cross_seed_payload(&json!({
            "path": "/media/Movies/Dune (2024)/Dune.mkv",
            "info_hash": "not-a-valid-infohash",
        }))
        .unwrap()
        .1;
        assert_eq!(
            invalid_hash,
            json!({ "path": "/media/Movies/Dune (2024)/Dune.mkv" })
        );
        assert!(invalid_hash.get("infoHash").is_none());

        // Valid info_hash emits ONLY infoHash (mutually exclusive with path in Cross-Seed v6).
        let valid_v1 = "ABCDEF0123456789ABCDEF0123456789ABCDEF01";
        let with_hash = build_cross_seed_payload(&json!({
            "path": "/media/Movies/Dune (2024)/Dune.mkv",
            "info_hash": valid_v1,
        }))
        .unwrap()
        .1;
        assert_eq!(
            with_hash,
            json!({
                "infoHash": valid_v1.to_ascii_lowercase(),
            })
        );
        assert!(with_hash.get("path").is_none());
    }
}
