use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration as StdDuration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures::stream::{self, StreamExt};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use marquee_db::{DbPools, entities::notification_channels};
use marquee_domain::{NotificationChannelId, NotificationChannelType};
use marquee_integrations::http::{
    HttpClientFactory, is_ssrf_blocked_error, redact_url_secrets, redact_urls_in_text,
    same_url_origin,
};
use marquee_integrations::notifications::{
    ChannelPublicConfig, ChannelSecretConfig, HttpNotificationChannel, NotificationChannel,
    NotificationEvent, NotificationPayload,
};
use marquee_integrations::resilience::ClassifiedHttpError;

use crate::error::{CoreError, is_unique_violation};
use crate::media_fs::OUTBOX_TOPIC_NOTIFICATION_DISPATCH;
use crate::outbox::{OutboxDispatchError, OutboxHandler};

const NOTIFICATION_SECRET_AAD: &[u8] = b"marquee:notification_channel:secret_config";
const ENC_PREFIX: &str = "enc:";
const NOTIFICATION_FANOUT_CONCURRENCY: usize = 4;

fn redact_display_url(raw: &str) -> String {
    let redacted = redact_url_secrets(raw);
    if !raw.trim().ends_with('/') && !redacted.contains('?') && !redacted.contains('#') {
        redacted.trim_end_matches('/').to_string()
    } else {
        redacted
    }
}

fn url_contains_secrets(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Ok(parsed) = url::Url::parse(trimmed) else {
        return true;
    };
    redact_url_secrets(trimmed) != parsed.to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationChannelView {
    pub id: NotificationChannelId,
    pub name: String,
    pub channel_type: NotificationChannelType,
    pub enabled: bool,
    pub allow_insecure_tls: bool,
    pub on_grab: bool,
    pub on_import: bool,
    pub on_upgrade: bool,
    pub on_rename: bool,
    pub on_delete: bool,
    pub on_download_failed: bool,
    pub on_health_issue: bool,
    pub config: ChannelPublicConfig,
    pub has_webhook_url: bool,
    pub has_token: bool,
    pub has_user_key: bool,
    pub has_signing_secret: bool,
    pub last_status: Option<String>,
    pub last_error: Option<String>,
    pub last_sent_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SaveNotificationChannelInput {
    pub name: String,
    pub channel_type: NotificationChannelType,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub allow_insecure_tls: bool,
    #[serde(default)]
    pub on_grab: bool,
    #[serde(default = "default_true")]
    pub on_import: bool,
    #[serde(default = "default_true")]
    pub on_upgrade: bool,
    #[serde(default)]
    pub on_rename: bool,
    #[serde(default)]
    pub on_delete: bool,
    #[serde(default = "default_true")]
    pub on_download_failed: bool,
    #[serde(default = "default_true")]
    pub on_health_issue: bool,
    #[serde(default)]
    pub config: ChannelPublicConfig,
    /// Sensitive fields; `None` preserves existing values on update, `Some("")` on a subfield clears it.
    pub secrets: Option<ChannelSecretConfig>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationDispatchOutcome {
    pub channel_id: NotificationChannelId,
    pub channel_name: String,
    pub ok: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
struct DetailedNotificationOutcome {
    outcome: NotificationDispatchOutcome,
    persist_status: bool,
    permanent: bool,
    retry_after: Option<StdDuration>,
}

fn classify_notification_error(err: &anyhow::Error) -> (bool, Option<StdDuration>) {
    if let Some(http_err) = err.downcast_ref::<ClassifiedHttpError>() {
        return (http_err.permanent, http_err.retry_after);
    }
    if is_ssrf_blocked_error(err.as_ref()) {
        return (true, None);
    }
    (false, None)
}

#[derive(Clone)]
pub struct NotificationService {
    db: DbPools,
    secret_key: Arc<crate::crypto::SecretKey>,
    http: HttpClientFactory,
}

impl NotificationService {
    pub fn new(
        db: DbPools,
        secret_key: Arc<crate::crypto::SecretKey>,
        http: HttpClientFactory,
    ) -> Self {
        Self {
            db,
            secret_key,
            http,
        }
    }

    fn row_aad(id: i64) -> Vec<u8> {
        format!("notification_channels:{id}:secret_config").into_bytes()
    }

    fn config_url_aad(id: i64) -> Vec<u8> {
        format!("notification_channels:{id}:config_url").into_bytes()
    }

    fn serialize_public_config_for_id(
        &self,
        id: i64,
        cfg: &ChannelPublicConfig,
    ) -> Result<String, CoreError> {
        let mut stored = cfg.clone();
        if let Some(ref raw_url) = cfg.url {
            let trimmed = raw_url.trim();
            if trimmed.is_empty() {
                stored.url = None;
            } else if url_contains_secrets(trimmed) {
                let enc = self
                    .secret_key
                    .encrypt_with_aad(trimmed, &Self::config_url_aad(id))?;
                stored.url = Some(format!("{ENC_PREFIX}{enc}"));
            } else {
                stored.url = Some(trimmed.to_string());
            }
        }
        serde_json::to_string(&stored).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!("Failed serializing notification config: {e}"))
        })
    }

    fn decrypt_public_config_for_id(
        &self,
        id: i64,
        config_json: &str,
    ) -> Result<ChannelPublicConfig, CoreError> {
        let mut cfg: ChannelPublicConfig = serde_json::from_str(config_json).unwrap_or_default();
        if let Some(ref stored_url) = cfg.url
            && let Some(ct) = stored_url.strip_prefix(ENC_PREFIX)
        {
            let dec = self
                .secret_key
                .decrypt_with_aad(ct, &Self::config_url_aad(id))?;
            cfg.url = Some(dec.expose_secret().to_string());
        }
        Ok(cfg)
    }

    fn encrypt_secrets_for_id(
        &self,
        id: i64,
        secrets: &ChannelSecretConfig,
    ) -> Result<Option<String>, CoreError> {
        if secrets.is_empty() {
            return Ok(None);
        }
        let raw = Zeroizing::new(serde_json::to_string(secrets).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!("Failed serializing notification secrets: {e}"))
        })?);
        let aad = Self::row_aad(id);
        let enc = self.secret_key.encrypt_with_aad(&raw, &aad)?;
        Ok(Some(enc))
    }

    fn decrypt_secrets_for_id(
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

    fn model_to_view(&self, row: notification_channels::Model) -> Result<NotificationChannelView, CoreError> {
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
        config.url = config.url.as_deref().map(redact_display_url);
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
            last_status: row.last_status,
            last_error: row.last_error,
            last_sent_at: row.last_sent_at.map(|ts| ts.with_timezone(&Utc)),
            created_at: row.created_at.with_timezone(&Utc),
            updated_at: row.updated_at.with_timezone(&Utc),
        })
    }

    fn validate_input(input: &SaveNotificationChannelInput) -> Result<String, CoreError> {
        let name = input.name.trim().to_string();
        let name_chars = name.chars().count();
        if name_chars == 0 || name_chars > 128 {
            return Err(CoreError::validation(
                "Notification channel name must be between 1 and 128 characters",
                Some("name"),
            ));
        }
        if name.chars().any(char::is_control) {
            return Err(CoreError::validation(
                "Notification channel name must not contain control characters",
                Some("name"),
            ));
        }
        if let Some(url) = input
            .config
            .url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            validate_webhook_url(url, "config.url", true)?;
        }
        if let Some(wh) = input
            .secrets
            .as_ref()
            .and_then(|s| s.webhook_url.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            validate_webhook_url(wh, "secrets.webhook_url", false)?;
        }
        Ok(name)
    }

    fn build_channel(
        &self,
        row: &notification_channels::Model,
    ) -> Result<HttpNotificationChannel, CoreError> {
        let channel_type = NotificationChannelType::from_str(&row.channel_type)
            .map_err(|e| CoreError::Internal(anyhow::anyhow!(e.to_string())))?;
        let public_config = self.decrypt_public_config_for_id(row.id, &row.config_json)?;
        let secret_config = self.decrypt_secrets_for_id(row.id, row.secret_config_enc.as_deref())?;
        Ok(HttpNotificationChannel {
            http: self.http.clone(),
            channel_type,
            public_config,
            secret_config,
            allow_insecure_tls: row.allow_insecure_tls,
        })
    }

    pub async fn list(&self) -> Result<Vec<NotificationChannelView>, CoreError> {
        let rows = notification_channels::Entity::find()
            .order_by_asc(notification_channels::Column::Name)
            .all(self.db.read().conn())
            .await?;
        rows.into_iter().map(|r| self.model_to_view(r)).collect()
    }

    pub async fn get(&self, id: NotificationChannelId) -> Result<NotificationChannelView, CoreError> {
        let row = notification_channels::Entity::find_by_id(id.as_i64())
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("Notification channel {id} not found")))?;
        self.model_to_view(row)
    }

    pub async fn create(
        &self,
        input: SaveNotificationChannelInput,
    ) -> Result<NotificationChannelView, CoreError> {
        let name = Self::validate_input(&input)?;
        let url_needs_enc = input
            .config
            .url
            .as_deref()
            .is_some_and(url_contains_secrets);
        let initial_config = if url_needs_enc {
            let mut stripped = input.config.clone();
            stripped.url = None;
            stripped
        } else {
            input.config.clone()
        };
        let initial_config_json = serde_json::to_string(&initial_config).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!("Failed serializing notification config: {e}"))
        })?;
        let full_config = input.config.clone();
        let incoming_secrets = input.secrets.clone();
        let now = Utc::now().fixed_offset();
        let svc = self.clone();

        let saved = self
            .db
            .write_tx(|tx| {
                let name = name.clone();
                let initial_config_json = initial_config_json.clone();
                let full_config = full_config.clone();
                let incoming_secrets = incoming_secrets.clone();
                let svc = svc.clone();
                Box::pin(async move {
                    let row = notification_channels::ActiveModel {
                        name: Set(name),
                        channel_type: Set(input.channel_type.as_str().to_string()),
                        enabled: Set(input.enabled),
                        allow_insecure_tls: Set(input.allow_insecure_tls),
                        on_grab: Set(input.on_grab),
                        on_import: Set(input.on_import),
                        on_upgrade: Set(input.on_upgrade),
                        on_rename: Set(input.on_rename),
                        on_delete: Set(input.on_delete),
                        on_download_failed: Set(input.on_download_failed),
                        on_health_issue: Set(input.on_health_issue),
                        config_json: Set(initial_config_json),
                        secret_config_enc: Set(None),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await
                    .map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict(
                                "A notification channel with this name already exists".into(),
                            )
                        } else {
                            CoreError::from(e)
                        }
                    })?;
                    let row = if incoming_secrets.is_some() || url_needs_enc {
                        let row_id = row.id;
                        let mut am: notification_channels::ActiveModel = row.into();
                        if let Some(ref s) = incoming_secrets {
                            let enc = svc.encrypt_secrets_for_id(row_id, s)?;
                            am.secret_config_enc = Set(enc);
                        }
                        if url_needs_enc {
                            let enc_config_json =
                                svc.serialize_public_config_for_id(row_id, &full_config)?;
                            am.config_json = Set(enc_config_json);
                        }
                        am.update(tx).await?
                    } else {
                        row
                    };
                    Ok::<_, CoreError>(row)
                })
            })
            .await?;

        self.model_to_view(saved)
    }

    pub async fn update(
        &self,
        id: NotificationChannelId,
        input: SaveNotificationChannelInput,
    ) -> Result<NotificationChannelView, CoreError> {
        let name = Self::validate_input(&input)?;
        let now = Utc::now().fixed_offset();
        let incoming_config = input.config.clone();
        let incoming_secrets = input.secrets.clone();
        let svc = self.clone();

        let saved = self
            .db
            .write_tx(|tx| {
                let name = name.clone();
                let incoming_config = incoming_config.clone();
                let incoming_secrets = incoming_secrets.clone();
                let svc = svc.clone();
                Box::pin(async move {
                    let existing = notification_channels::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                        .ok_or_else(|| {
                            CoreError::NotFound(format!("Notification channel {id} not found"))
                        })?;

                    let existing_public =
                        svc.decrypt_public_config_for_id(existing.id, &existing.config_json)?;
                    let current_secrets = svc.decrypt_secrets_for_id(
                        existing.id,
                        existing.secret_config_enc.as_deref(),
                    )?;
                    let (effective_config, preserved_secret_url) =
                        resolve_effective_public_config(&existing_public, &incoming_config);
                    let reusing_any_secret = preserves_any_stored_channel_credentials(
                        &current_secrets,
                        incoming_secrets.as_ref(),
                    ) || preserved_secret_url;

                    if existing.channel_type != input.channel_type.as_str() && reusing_any_secret {
                        return Err(CoreError::validation(
                            "Changing notification channel type requires re-entering or clearing stored credentials",
                            Some("secrets"),
                        ));
                    }
                    if !existing.allow_insecure_tls && input.allow_insecure_tls && reusing_any_secret
                    {
                        return Err(CoreError::validation(
                            "Enabling allow_insecure_tls requires re-entering or clearing stored credentials",
                            Some("secrets"),
                        ));
                    }
                    if notification_url_origin_changed(
                        existing_public.url.as_deref(),
                        effective_config.url.as_deref(),
                    ) && preserves_stored_channel_credentials(
                        &current_secrets,
                        incoming_secrets.as_ref(),
                    ) {
                        return Err(CoreError::validation(
                            "Changing notification channel URL origin requires re-entering or clearing stored credentials",
                            Some("secrets"),
                        ));
                    }

                    let config_json =
                        svc.serialize_public_config_for_id(existing.id, &effective_config)?;
                    let merged_secret_enc = if let Some(ref incoming) = incoming_secrets {
                        let mut current = current_secrets;
                        current.merge_from(incoming);
                        svc.encrypt_secrets_for_id(existing.id, &current)?
                    } else {
                        existing.secret_config_enc.clone()
                    };

                    let mut am: notification_channels::ActiveModel = existing.into();
                    am.name = Set(name);
                    am.channel_type = Set(input.channel_type.as_str().to_string());
                    am.enabled = Set(input.enabled);
                    am.allow_insecure_tls = Set(input.allow_insecure_tls);
                    am.on_grab = Set(input.on_grab);
                    am.on_import = Set(input.on_import);
                    am.on_upgrade = Set(input.on_upgrade);
                    am.on_rename = Set(input.on_rename);
                    am.on_delete = Set(input.on_delete);
                    am.on_download_failed = Set(input.on_download_failed);
                    am.on_health_issue = Set(input.on_health_issue);
                    am.config_json = Set(config_json);
                    am.secret_config_enc = Set(merged_secret_enc);
                    am.updated_at = Set(now);

                    let row = am.update(tx).await.map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict(
                                "A notification channel with this name already exists".into(),
                            )
                        } else {
                            CoreError::from(e)
                        }
                    })?;
                    Ok::<_, CoreError>(row)
                })
            })
            .await?;

        self.model_to_view(saved)
    }

    pub async fn delete(&self, id: NotificationChannelId) -> Result<(), CoreError> {
        let deleted = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let res = notification_channels::Entity::delete_by_id(id.as_i64())
                        .exec(tx)
                        .await?;
                    Ok::<u64, CoreError>(res.rows_affected)
                })
            })
            .await?;
        if deleted == 0 {
            return Err(CoreError::NotFound(format!(
                "Notification channel {id} not found"
            )));
        }
        Ok(())
    }

    pub async fn test_channel(&self, id: NotificationChannelId) -> Result<(), CoreError> {
        let row = notification_channels::Entity::find_by_id(id.as_i64())
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("Notification channel {id} not found")))?;
        let payload = NotificationPayload::new(
            NotificationEvent::Test,
            "Marquee Test Notification",
            "This is a test notification from Marquee.",
            None,
        );
        let detailed = self.send_row_detailed(&row, &payload, None).await;
        self.persist_delivery_statuses(std::slice::from_ref(&detailed)).await;
        let outcome = detailed.outcome;
        if outcome.ok {
            Ok(())
        } else {
            Err(CoreError::External(
                outcome
                    .error
                    .unwrap_or_else(|| "Notification delivery failed".to_string()),
            ))
        }
    }

    pub async fn test_unsaved(
        &self,
        input: SaveNotificationChannelInput,
        existing_id: Option<NotificationChannelId>,
    ) -> Result<(), CoreError> {
        let _name = Self::validate_input(&input)?;
        let (effective_config, secret_config) = if let Some(id) = existing_id {
            let existing = notification_channels::Entity::find_by_id(id.as_i64())
                .one(self.db.read().conn())
                .await?
                .ok_or_else(|| {
                    CoreError::NotFound(format!("Notification channel {id} not found"))
                })?;
            let existing_public =
                self.decrypt_public_config_for_id(existing.id, &existing.config_json)?;
            let mut current_secrets =
                self.decrypt_secrets_for_id(existing.id, existing.secret_config_enc.as_deref())?;
            let (effective_config, preserved_secret_url) =
                resolve_effective_public_config(&existing_public, &input.config);
            let reusing_any_secret = preserves_any_stored_channel_credentials(
                &current_secrets,
                input.secrets.as_ref(),
            ) || preserved_secret_url;

            if existing.channel_type != input.channel_type.as_str() && reusing_any_secret {
                return Err(CoreError::validation(
                    "Changing notification channel type requires re-entering or clearing stored credentials",
                    Some("secrets"),
                ));
            }
            if !existing.allow_insecure_tls && input.allow_insecure_tls && reusing_any_secret {
                return Err(CoreError::validation(
                    "Enabling allow_insecure_tls requires re-entering or clearing stored credentials",
                    Some("secrets"),
                ));
            }
            if notification_url_origin_changed(
                existing_public.url.as_deref(),
                effective_config.url.as_deref(),
            ) && preserves_stored_channel_credentials(&current_secrets, input.secrets.as_ref())
            {
                return Err(CoreError::validation(
                    "Changing notification channel URL origin requires re-entering or clearing stored credentials",
                    Some("secrets"),
                ));
            }
            if let Some(ref incoming) = input.secrets {
                current_secrets.merge_from(incoming);
            }
            (effective_config, current_secrets)
        } else {
            (input.config, input.secrets.unwrap_or_default())
        };

        let channel = HttpNotificationChannel {
            http: self.http.clone(),
            channel_type: input.channel_type,
            public_config: effective_config,
            secret_config,
            allow_insecure_tls: input.allow_insecure_tls,
        };
        let payload = NotificationPayload::new(
            NotificationEvent::Test,
            "Marquee Test Notification",
            "This is a test notification from Marquee.",
            None,
        );
        channel
            .send(&payload)
            .await
            .map_err(|e| CoreError::External(redact_urls_in_text(&e.to_string())))
    }

    pub async fn dispatch_event(
        &self,
        payload: &NotificationPayload,
    ) -> Result<Vec<NotificationDispatchOutcome>, CoreError> {
        let detailed = self.dispatch_event_detailed(payload, None).await?;
        Ok(detailed.into_iter().map(|d| d.outcome).collect())
    }

    async fn dispatch_event_detailed(
        &self,
        payload: &NotificationPayload,
        cancel: Option<&CancellationToken>,
    ) -> Result<Vec<DetailedNotificationOutcome>, CoreError> {
        let rows = notification_channels::Entity::find()
            .filter(notification_channels::Column::Enabled.eq(true))
            .order_by_asc(notification_channels::Column::Id)
            .all(self.db.read().conn())
            .await?;

        let target_rows: Vec<(usize, notification_channels::Model)> = rows
            .into_iter()
            .filter(|row| Self::is_subscribed(row, payload.event))
            .enumerate()
            .collect();

        if target_rows.is_empty() {
            return Ok(Vec::new());
        }

        // Fan out outbound HTTP deliveries with bounded concurrency, then persist all statuses
        // in ONE single batched `write_tx` (avoiding N concurrent writers on SQLite).
        let svc = self.clone();
        let payload_owned = payload.clone();
        let cancel_owned = cancel.cloned();
        let mut indexed: Vec<(usize, DetailedNotificationOutcome)> =
            stream::iter(target_rows.into_iter().map(move |(idx, row)| {
                let svc = svc.clone();
                let payload_ref = payload_owned.clone();
                let cancel_opt = cancel_owned.clone();
                async move {
                    let res = svc
                        .send_row_detailed(&row, &payload_ref, cancel_opt.as_ref())
                        .await;
                    (idx, res)
                }
            }))
            .buffer_unordered(NOTIFICATION_FANOUT_CONCURRENCY)
            .collect()
            .await;

        indexed.sort_by_key(|(idx, _)| *idx);
        let detailed: Vec<DetailedNotificationOutcome> =
            indexed.into_iter().map(|(_, d)| d).collect();
        self.persist_delivery_statuses(&detailed).await;
        Ok(detailed)
    }

    fn is_subscribed(row: &notification_channels::Model, event: NotificationEvent) -> bool {
        match event {
            NotificationEvent::Grab => row.on_grab,
            NotificationEvent::Import => row.on_import,
            NotificationEvent::Upgrade => row.on_upgrade,
            NotificationEvent::Rename => row.on_rename,
            NotificationEvent::Delete => row.on_delete,
            NotificationEvent::DownloadFailed => row.on_download_failed,
            NotificationEvent::HealthIssue => row.on_health_issue,
            NotificationEvent::RequestPending
            | NotificationEvent::RequestApproved
            | NotificationEvent::RequestDeclined => row.on_grab || row.on_import,
            NotificationEvent::RequestAvailable => row.on_import,
            NotificationEvent::Test => true,
        }
    }

    async fn send_row_detailed(
        &self,
        row: &notification_channels::Model,
        payload: &NotificationPayload,
        cancel: Option<&CancellationToken>,
    ) -> DetailedNotificationOutcome {
        let channel_id = NotificationChannelId::new(row.id);
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return DetailedNotificationOutcome {
                outcome: NotificationDispatchOutcome {
                    channel_id,
                    channel_name: row.name.clone(),
                    ok: false,
                    error: Some("Notification delivery cancelled".to_string()),
                },
                persist_status: false,
                permanent: false,
                retry_after: None,
            };
        }
        let channel = match self.build_channel(row) {
            Ok(c) => c,
            Err(err) => {
                let safe_err = redact_urls_in_text(&err.to_string());
                return DetailedNotificationOutcome {
                    outcome: NotificationDispatchOutcome {
                        channel_id,
                        channel_name: row.name.clone(),
                        ok: false,
                        error: Some(safe_err),
                    },
                    persist_status: false,
                    permanent: true,
                    retry_after: None,
                };
            }
        };

        let send_res = if let Some(tok) = cancel {
            tokio::select! {
                _ = tok.cancelled() => {
                    return DetailedNotificationOutcome {
                        outcome: NotificationDispatchOutcome {
                            channel_id,
                            channel_name: row.name.clone(),
                            ok: false,
                            error: Some("Notification delivery cancelled".to_string()),
                        },
                        persist_status: false,
                        permanent: false,
                        retry_after: None,
                    };
                }
                r = channel.send(payload) => r,
            }
        } else {
            channel.send(payload).await
        };

        match send_res {
            Ok(()) => DetailedNotificationOutcome {
                outcome: NotificationDispatchOutcome {
                    channel_id,
                    channel_name: row.name.clone(),
                    ok: true,
                    error: None,
                },
                persist_status: true,
                permanent: false,
                retry_after: None,
            },
            Err(err) => {
                let (permanent, retry_after) = classify_notification_error(&err);
                let safe_err = redact_urls_in_text(&err.to_string());
                DetailedNotificationOutcome {
                    outcome: NotificationDispatchOutcome {
                        channel_id,
                        channel_name: row.name.clone(),
                        ok: false,
                        error: Some(safe_err),
                    },
                    persist_status: true,
                    permanent,
                    retry_after,
                }
            }
        }
    }

    async fn persist_delivery_statuses(&self, outcomes: &[DetailedNotificationOutcome]) {
        let updates: Vec<(i64, bool, Option<String>)> = outcomes
            .iter()
            .filter(|o| o.persist_status)
            .map(|o| {
                (
                    o.outcome.channel_id.as_i64(),
                    o.outcome.ok,
                    o.outcome.error.clone(),
                )
            })
            .collect();
        if updates.is_empty() {
            return;
        }
        let now = Utc::now().fixed_offset();
        if let Err(db_err) = self
            .db
            .write_tx(|tx| {
                let updates = updates.clone();
                Box::pin(async move {
                    for (cid, ok, err_msg) in updates {
                        if let Some(m) = notification_channels::Entity::find_by_id(cid)
                            .one(tx)
                            .await?
                        {
                            let mut am: notification_channels::ActiveModel = m.into();
                            if ok {
                                am.last_status = Set(Some("ok".to_string()));
                                am.last_error = Set(None);
                                am.last_sent_at = Set(Some(now));
                            } else {
                                am.last_status = Set(Some("error".to_string()));
                                am.last_error = Set(err_msg);
                            }
                            am.updated_at = Set(now);
                            am.update(tx).await?;
                        }
                    }
                    Ok::<(), CoreError>(())
                })
            })
            .await
        {
            tracing::warn!(
                count = outcomes.len(),
                error = %db_err,
                "Failed to persist batched notification delivery statuses"
            );
        }
    }
}

/// Outbox consumer for `OUTBOX_TOPIC_NOTIFICATION_DISPATCH`.
pub struct NotificationOutboxHandler {
    service: NotificationService,
}

impl NotificationOutboxHandler {
    pub fn new(service: NotificationService) -> Self {
        Self { service }
    }

    fn parse_event(raw: &str) -> NotificationEvent {
        match raw.trim().to_ascii_lowercase().as_str() {
            "grab" | "on_grab" => NotificationEvent::Grab,
            "import" | "on_import" => NotificationEvent::Import,
            "upgrade" | "on_upgrade" => NotificationEvent::Upgrade,
            "rename" | "on_rename" => NotificationEvent::Rename,
            "delete" | "on_delete" => NotificationEvent::Delete,
            "download_failed" | "on_download_failed" | "failed" => {
                NotificationEvent::DownloadFailed
            }
            "health_issue" | "on_health_issue" => NotificationEvent::HealthIssue,
            "request_pending" => NotificationEvent::RequestPending,
            "request_approved" => NotificationEvent::RequestApproved,
            "request_declined" => NotificationEvent::RequestDeclined,
            "request_available" => NotificationEvent::RequestAvailable,
            "test" => NotificationEvent::Test,
            _ => NotificationEvent::Import,
        }
    }
}

#[async_trait]
impl OutboxHandler for NotificationOutboxHandler {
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
        if topic != OUTBOX_TOPIC_NOTIFICATION_DISPATCH {
            return Ok(());
        }
        if cancel.is_cancelled() {
            return Err(OutboxDispatchError::transient("Notification dispatch cancelled", None).into());
        }
        let event_str = payload
            .get("event")
            .and_then(Value::as_str)
            .unwrap_or("import");
        let event = Self::parse_event(event_str);
        let title = payload
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("Marquee: {}", event.as_str()));
        let message = payload
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| {
                let release = payload
                    .get("release_title")
                    .or_else(|| payload.get("source_title"))
                    .and_then(Value::as_str);
                let quality = payload.get("quality").and_then(Value::as_str);
                match (release, quality) {
                    (Some(r), Some(q)) => format!("{title} ({q}) — {r}"),
                    (Some(r), None) => format!("{title} — {r}"),
                    (None, Some(q)) => format!("{title} ({q})"),
                    (None, None) => format!("Event '{}' for {title}", event.as_str()),
                }
            });

        let notif = NotificationPayload::new(event, title, message, Some(payload.clone()));

        if let Some(cid) = payload.get("channel_id").and_then(Value::as_i64) {
            let row = notification_channels::Entity::find_by_id(cid)
                .one(self.service.db.read().conn())
                .await?;
            if let Some(row) = row
                && row.enabled
                && NotificationService::is_subscribed(&row, event)
            {
                let detailed = self
                    .service
                    .send_row_detailed(&row, &notif, Some(cancel))
                    .await;
                self.service
                    .persist_delivery_statuses(std::slice::from_ref(&detailed))
                    .await;
                if !detailed.outcome.ok {
                    let msg = format!(
                        "Notification delivery failed: {}: {}",
                        detailed.outcome.channel_name,
                        detailed.outcome.error.as_deref().unwrap_or("unknown error")
                    );
                    if detailed.permanent {
                        return Err(OutboxDispatchError::permanent(msg).into());
                    }
                    return Err(OutboxDispatchError::transient(msg, detailed.retry_after).into());
                }
            }
            return Ok(());
        }

        let detailed = self
            .service
            .dispatch_event_detailed(&notif, Some(cancel))
            .await?;
        let succeeded = detailed.iter().filter(|d| d.outcome.ok).count();
        let failed: Vec<&DetailedNotificationOutcome> =
            detailed.iter().filter(|d| !d.outcome.ok).collect();
        if failed.is_empty() {
            return Ok(());
        }

        if succeeded > 0 {
            let transient_failed_ids: Vec<i64> = failed
                .iter()
                .filter(|d| !d.permanent)
                .map(|d| d.outcome.channel_id.as_i64())
                .collect();
            let permanent_failed: Vec<(i64, String)> = failed
                .iter()
                .filter(|d| d.permanent)
                .map(|d| {
                    (
                        d.outcome.channel_id.as_i64(),
                        marquee_integrations::http::redact_secrets_in_text(&format!(
                            "{}: {}",
                            d.outcome.channel_name,
                            d.outcome.error.as_deref().unwrap_or("delivery failed")
                        )),
                    )
                })
                .collect();
            if !transient_failed_ids.is_empty() || !permanent_failed.is_empty() {
                let base_payload = payload.clone();
                let now = Utc::now().fixed_offset();
                self.service
                    .db
                    .write_tx(|tx| {
                        let failed_ids = transient_failed_ids.clone();
                        let perm_failed = permanent_failed.clone();
                        let base_payload = base_payload.clone();
                        Box::pin(async move {
                            for cid in failed_ids {
                                let mut targeted = base_payload.clone();
                                if let Some(obj) = targeted.as_object_mut() {
                                    obj.insert("channel_id".to_string(), Value::from(cid));
                                }
                                crate::outbox::OutboxDispatcher::enqueue_in_tx(
                                    tx,
                                    crate::outbox::OutboxEventInput {
                                        topic: OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string(),
                                        dedup_key: None,
                                        payload: targeted,
                                    },
                                )
                                .await?;
                            }
                            for (cid, err_msg) in perm_failed {
                                let mut targeted = base_payload.clone();
                                if let Some(obj) = targeted.as_object_mut() {
                                    obj.insert("channel_id".to_string(), Value::from(cid));
                                }
                                let payload_json = serde_json::to_string(&targeted)
                                    .unwrap_or_else(|_| "{}".to_string());
                                marquee_db::entities::outbox_events::ActiveModel {
                                    topic: Set(OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string()),
                                    dedup_key: Set(None),
                                    payload_json: Set(payload_json),
                                    state: Set(marquee_domain::OutboxState::Dead
                                        .as_str()
                                        .to_string()),
                                    attempts: Set(1),
                                    next_attempt_at: Set(now),
                                    leased_until: Set(None),
                                    last_error: Set(Some(err_msg)),
                                    created_at: Set(now),
                                    ..Default::default()
                                }
                                .insert(tx)
                                .await?;
                            }
                            Ok::<(), CoreError>(())
                        })
                    })
                    .await?;
            }
            return Ok(());
        }

        let failures: Vec<String> = failed
            .iter()
            .map(|d| {
                format!(
                    "{}: {}",
                    d.outcome.channel_name,
                    d.outcome.error.as_deref().unwrap_or("unknown error")
                )
            })
            .collect();
        let msg = format!("Notification delivery failed: {}", failures.join("; "));
        if failed.iter().all(|d| d.permanent) {
            return Err(OutboxDispatchError::permanent(msg).into());
        }
        let max_retry_after = failed.iter().filter_map(|d| d.retry_after).max();
        Err(OutboxDispatchError::transient(msg, max_retry_after).into())
    }
}

fn notification_url_origin_changed(old_url: Option<&str>, new_url: Option<&str>) -> bool {
    let old_clean = old_url.map(str::trim).filter(|s| !s.is_empty());
    let new_clean = new_url.map(str::trim).filter(|s| !s.is_empty());
    match (old_clean, new_clean) {
        (None, None) => false,
        (Some(a), Some(b)) => !same_url_origin(a, b),
        (None, Some(_)) | (Some(_), None) => true,
    }
}

fn resolve_effective_public_config(
    existing: &ChannelPublicConfig,
    incoming: &ChannelPublicConfig,
) -> (ChannelPublicConfig, bool) {
    let mut effective = incoming.clone();
    let preserved = match (
        existing.url.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        incoming.url.as_deref().map(str::trim).filter(|s| !s.is_empty()),
    ) {
        (Some(existing_raw), Some(submitted))
            if url_contains_secrets(existing_raw)
                && same_url_origin(existing_raw, submitted)
                && (submitted == redact_url_secrets(existing_raw)
                    || submitted == redact_display_url(existing_raw)) =>
        {
            effective.url = Some(existing_raw.to_string());
            true
        }
        _ => false,
    };
    (effective, preserved)
}

fn preserves_stored_channel_credentials(
    existing: &ChannelSecretConfig,
    incoming: Option<&ChannelSecretConfig>,
) -> bool {
    let has_str = |opt: &Option<String>| opt.as_deref().is_some_and(|s| !s.trim().is_empty());
    let preserved = |existing_field: &Option<String>,
                     incoming_field: Option<&Option<String>>| {
        has_str(existing_field) && incoming_field.is_none_or(Option::is_none)
    };
    preserved(&existing.token, incoming.map(|i| &i.token))
        || preserved(&existing.user_key, incoming.map(|i| &i.user_key))
        || preserved(&existing.signing_secret, incoming.map(|i| &i.signing_secret))
}

fn preserves_any_stored_channel_credentials(
    existing: &ChannelSecretConfig,
    incoming: Option<&ChannelSecretConfig>,
) -> bool {
    let has_str = |opt: &Option<String>| opt.as_deref().is_some_and(|s| !s.trim().is_empty());
    let preserved = |existing_field: &Option<String>,
                     incoming_field: Option<&Option<String>>| {
        has_str(existing_field) && incoming_field.is_none_or(Option::is_none)
    };
    preserved(&existing.webhook_url, incoming.map(|i| &i.webhook_url))
        || preserves_stored_channel_credentials(existing, incoming)
}

fn validate_webhook_url(raw: &str, field: &str, reject_embedded_creds: bool) -> Result<(), CoreError> {
    if raw.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "Webhook URL must not contain control characters",
            Some(field),
        ));
    }
    let parsed = url::Url::parse(raw)
        .map_err(|e| CoreError::validation(format!("Invalid URL: {e}"), Some(field)))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(CoreError::validation(
            "Webhook URL must use http or https",
            Some(field),
        ));
    }
    if parsed.host_str().is_none() {
        return Err(CoreError::validation(
            "Webhook URL must include a host",
            Some(field),
        ));
    }
    if reject_embedded_creds && (!parsed.username().is_empty() || parsed.password().is_some()) {
        return Err(CoreError::validation(
            "Public config URL must not contain embedded username or password credentials",
            Some(field),
        ));
    }
    marquee_integrations::http::reject_cloud_metadata_url(raw)
        .map_err(|e| CoreError::validation(e.to_string(), Some(field)))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_change_and_credential_preservation_checks() {
        assert!(!notification_url_origin_changed(None, None));
        assert!(!notification_url_origin_changed(
            Some("https://hooks.example.com/a"),
            Some("https://hooks.example.com/b")
        ));
        assert!(notification_url_origin_changed(
            Some("https://hooks.example.com/a"),
            Some("https://evil.example.com/a")
        ));
        assert!(notification_url_origin_changed(
            None,
            Some("https://evil.example.com/a")
        ));

        let existing = ChannelSecretConfig {
            signing_secret: Some("hmac-1".to_string()),
            ..Default::default()
        };
        assert!(preserves_stored_channel_credentials(&existing, None));
        assert!(preserves_stored_channel_credentials(
            &existing,
            Some(&ChannelSecretConfig::default())
        ));
        // Explicitly clearing signing_secret via Some("") does NOT preserve it.
        assert!(!preserves_stored_channel_credentials(
            &existing,
            Some(&ChannelSecretConfig {
                signing_secret: Some(String::new()),
                ..Default::default()
            })
        ));
        // Explicitly supplying a new signing_secret does NOT preserve the old one.
        assert!(!preserves_stored_channel_credentials(
            &existing,
            Some(&ChannelSecretConfig {
                signing_secret: Some("new-secret".to_string()),
                ..Default::default()
            })
        ));
    }

    #[tokio::test]
    async fn persist_delivery_statuses_batches_updates_in_single_tx_and_classifies_errors() {
        use tempfile::TempDir;

        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("notif_batch.sqlite");
        let url = format!("sqlite://{}?mode=rwc", db_path.display());
        let pools = DbPools::connect_and_migrate(&url).await.unwrap();
        let key = Arc::new(crate::crypto::SecretKey::ephemeral_for_tests());
        let svc = NotificationService::new(pools, key, HttpClientFactory::new_default());

        let c1 = svc
            .create(SaveNotificationChannelInput {
                name: "Webhook 1".to_string(),
                channel_type: NotificationChannelType::Webhook,
                enabled: true,
                allow_insecure_tls: false,
                on_grab: true,
                on_import: true,
                on_upgrade: true,
                on_rename: true,
                on_delete: true,
                on_download_failed: true,
                on_health_issue: true,
                config: ChannelPublicConfig {
                    url: Some("https://hooks.example.test/1".to_string()),
                    ..Default::default()
                },
                secrets: None,
            })
            .await
            .unwrap();
        let c2 = svc
            .create(SaveNotificationChannelInput {
                name: "Webhook 2".to_string(),
                channel_type: NotificationChannelType::Webhook,
                enabled: true,
                allow_insecure_tls: false,
                on_grab: true,
                on_import: true,
                on_upgrade: true,
                on_rename: true,
                on_delete: true,
                on_download_failed: true,
                on_health_issue: true,
                config: ChannelPublicConfig {
                    url: Some("https://hooks.example.test/2".to_string()),
                    ..Default::default()
                },
                secrets: None,
            })
            .await
            .unwrap();

        svc.persist_delivery_statuses(&[
            DetailedNotificationOutcome {
                outcome: NotificationDispatchOutcome {
                    channel_id: c1.id,
                    channel_name: c1.name.clone(),
                    ok: true,
                    error: None,
                },
                persist_status: true,
                permanent: false,
                retry_after: None,
            },
            DetailedNotificationOutcome {
                outcome: NotificationDispatchOutcome {
                    channel_id: c2.id,
                    channel_name: c2.name.clone(),
                    ok: false,
                    error: Some("HTTP 404 Not Found".to_string()),
                },
                persist_status: true,
                permanent: true,
                retry_after: None,
            },
        ])
        .await;

        let v1 = svc.get(c1.id).await.unwrap();
        let v2 = svc.get(c2.id).await.unwrap();
        assert_eq!(v1.last_status.as_deref(), Some("ok"));
        assert!(v1.last_sent_at.is_some());
        assert_eq!(v2.last_status.as_deref(), Some("error"));
        assert_eq!(v2.last_error.as_deref(), Some("HTTP 404 Not Found"));

        let perm: anyhow::Error = ClassifiedHttpError::permanent("HTTP 403").into();
        assert_eq!(classify_notification_error(&perm), (true, None));
        let trans: anyhow::Error =
            ClassifiedHttpError::transient("HTTP 429", Some(StdDuration::from_secs(12))).into();
        assert_eq!(
            classify_notification_error(&trans),
            (false, Some(StdDuration::from_secs(12)))
        );
    }
}
