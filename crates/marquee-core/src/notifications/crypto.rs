//! Notification channel AEAD encryption, public URL redaction, and view projection.
//!
//! Owns `NOTIFICATION_SECRET_AAD`, per-row `config.url` / `secret_config` encryption & decryption,
//! and `model_to_view` projection on [`NotificationService`].
//! Does *not* own channel CRUD (`service.rs`), delivery tests (`testing.rs`), or outbox fan-out (`dispatch.rs`).
//! Invariants: blank `config.url` is always normalized to `None`; credential-bearing URLs use per-row AAD.

use std::str::FromStr;

use chrono::Utc;
use secrecy::ExposeSecret;
use zeroize::Zeroizing;

use marquee_db::entities::notification_channels;
use marquee_domain::{NotificationChannelId, NotificationChannelType, TagId};
use marquee_integrations::notifications::{ChannelPublicConfig, ChannelSecretConfig};

use crate::error::CoreError;

use super::service::NotificationService;
use super::types::NotificationChannelView;
use super::validation::{redact_display_url, url_contains_secrets};

pub(crate) const NOTIFICATION_SECRET_AAD: &[u8] = b"marquee:notification_channel:secret_config";
const ENC_PREFIX: &str = "enc:";

fn notification_row_aad(id: i64) -> Vec<u8> {
    format!("notification_channels:{id}:secret_config").into_bytes()
}

fn notification_config_url_aad(id: i64) -> Vec<u8> {
    format!("notification_channels:{id}:config_url").into_bytes()
}

pub(crate) fn serialize_notification_public_config_for_id(
    secret_key: &crate::crypto::SecretKey,
    id: i64,
    cfg: &ChannelPublicConfig,
) -> Result<String, CoreError> {
    let mut stored = cfg.clone();
    if let Some(ref raw_url) = cfg.url {
        let trimmed = raw_url.trim();
        if trimmed.is_empty() {
            stored.url = None;
        } else if url_contains_secrets(trimmed) {
            let enc = secret_key.encrypt_with_aad(trimmed, &notification_config_url_aad(id))?;
            stored.url = Some(format!("{ENC_PREFIX}{enc}"));
        } else {
            stored.url = Some(trimmed.to_string());
        }
    }
    serde_json::to_string(&stored).map_err(|e| {
        CoreError::Internal(anyhow::anyhow!(
            "Failed serializing notification config: {e}"
        ))
    })
}

pub(crate) fn decrypt_notification_public_config_for_id(
    secret_key: &crate::crypto::SecretKey,
    id: i64,
    config_json: &str,
) -> Result<ChannelPublicConfig, CoreError> {
    let mut cfg: ChannelPublicConfig = serde_json::from_str(config_json).unwrap_or_default();
    if let Some(ref stored_url) = cfg.url
        && let Some(ct) = stored_url.strip_prefix(ENC_PREFIX)
    {
        let dec = secret_key.decrypt_with_aad(ct, &notification_config_url_aad(id))?;
        cfg.url = Some(dec.expose_secret().to_string());
    } else if cfg.url.as_deref().is_some_and(|u| u.trim().is_empty()) {
        cfg.url = None;
    }
    Ok(cfg)
}

pub(crate) fn encrypt_notification_secrets_for_id(
    secret_key: &crate::crypto::SecretKey,
    id: i64,
    secrets: &ChannelSecretConfig,
) -> Result<Option<String>, CoreError> {
    if secrets.is_empty() {
        return Ok(None);
    }
    let raw = Zeroizing::new(serde_json::to_string(secrets).map_err(|e| {
        CoreError::Internal(anyhow::anyhow!(
            "Failed serializing notification secrets: {e}"
        ))
    })?);
    let aad = notification_row_aad(id);
    let enc = secret_key.encrypt_with_aad(&raw, &aad)?;
    Ok(Some(enc))
}

impl NotificationService {
    fn row_aad(id: i64) -> Vec<u8> {
        notification_row_aad(id)
    }

    pub(super) fn serialize_public_config_for_id(
        &self,
        id: i64,
        cfg: &ChannelPublicConfig,
    ) -> Result<String, CoreError> {
        serialize_notification_public_config_for_id(&self.secret_key, id, cfg)
    }

    pub(super) fn decrypt_public_config_for_id(
        &self,
        id: i64,
        config_json: &str,
    ) -> Result<ChannelPublicConfig, CoreError> {
        decrypt_notification_public_config_for_id(&self.secret_key, id, config_json)
    }

    pub(super) fn encrypt_secrets_for_id(
        &self,
        id: i64,
        secrets: &ChannelSecretConfig,
    ) -> Result<Option<String>, CoreError> {
        encrypt_notification_secrets_for_id(&self.secret_key, id, secrets)
    }

    pub(super) fn decrypt_secrets_for_id(
        &self,
        id: i64,
        enc: Option<&str>,
    ) -> Result<ChannelSecretConfig, CoreError> {
        let Some(cipher) = enc.filter(|s| !s.is_empty()) else {
            return Ok(ChannelSecretConfig::default());
        };
        let aad = Self::row_aad(id);
        let dec = match self.secret_key.decrypt_with_aad(cipher, &aad) {
            Ok(d) => d,
            Err(_) => self
                .secret_key
                .decrypt_with_aad(cipher, NOTIFICATION_SECRET_AAD)?,
        };
        let parsed: ChannelSecretConfig =
            serde_json::from_str(dec.expose_secret()).map_err(|e| {
                CoreError::Internal(anyhow::anyhow!(
                    "Invalid decrypted notification secret config: {e}"
                ))
            })?;
        Ok(parsed)
    }

    pub(super) fn model_to_view(
        &self,
        row: notification_channels::Model,
        tag_ids: Vec<TagId>,
    ) -> Result<NotificationChannelView, CoreError> {
        let channel_type = NotificationChannelType::from_str(&row.channel_type)
            .unwrap_or(NotificationChannelType::Webhook);
        let mut config = match self.decrypt_public_config_for_id(row.id, &row.config_json) {
            Ok(c) => c,
            Err(err) => {
                tracing::warn!(
                    notification_channel_id = row.id,
                    error = %err,
                    "Failed to decrypt notification channel config.url when building view"
                );
                let mut fallback: ChannelPublicConfig =
                    serde_json::from_str(&row.config_json).unwrap_or_default();
                fallback.url = None;
                fallback
            }
        };
        config.url = config
            .url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(redact_display_url);
        let secrets = match self.decrypt_secrets_for_id(row.id, row.secret_config_enc.as_deref()) {
            Ok(s) => s,
            Err(err) => {
                tracing::warn!(
                    notification_channel_id = row.id,
                    error = %err,
                    "Failed to decrypt notification channel secrets when building view"
                );
                ChannelSecretConfig::default()
            }
        };
        Ok(NotificationChannelView {
            id: NotificationChannelId::new(row.id),
            name: row.name,
            channel_type,
            enabled: row.enabled,
            allow_insecure_tls: row.allow_insecure_tls,
            on_grab: row.on_grab,
            on_import: row.on_import,
            on_upgrade: row.on_upgrade,
            on_rename: row.on_rename,
            on_delete: row.on_delete,
            on_download_failed: row.on_download_failed,
            on_health_issue: row.on_health_issue,
            on_request_pending: row.on_request_pending,
            on_request_approved: row.on_request_approved,
            on_request_declined: row.on_request_declined,
            on_request_available: row.on_request_available,
            on_issue_created: row.on_issue_created,
            on_issue_resolved: row.on_issue_resolved,
            tag_ids,
            config,
            has_webhook_url: secrets
                .webhook_url
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
            has_token: secrets
                .token
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
            has_user_key: secrets
                .user_key
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
            has_signing_secret: secrets
                .signing_secret
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
            has_apprise_urls: secrets
                .apprise_urls
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
            has_apprise_config_key: secrets
                .apprise_config_key
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
            last_status: row.last_status,
            last_error: row.last_error,
            last_sent_at: row.last_sent_at.map(|ts| ts.with_timezone(&Utc)),
            created_at: row.created_at.with_timezone(&Utc),
            updated_at: row.updated_at.with_timezone(&Utc),
        })
    }
}
