//! Notification channel CRUD, per-row secret encryption, and bounded-concurrency dispatch.
//!
//! Owns [`NotificationService`]: reads/writes `notification_channels`, builds target adapters via
//! `marquee_integrations::notifications::build_notification_channel`, fans out deliveries with
//! bounded concurrency, and persists delivery statuses in a single batched `write_tx`.
//! Does *not* own outbox topic routing (`outbox.rs`) or pure input validation (`validation.rs`).

use std::str::FromStr;
use std::sync::Arc;

use chrono::Utc;
use futures::stream::{self, StreamExt};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use secrecy::ExposeSecret;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use marquee_db::{DbPools, entities::notification_channels};
use marquee_domain::{NotificationChannelId, NotificationChannelType};
use marquee_integrations::http::{HttpClientFactory, redact_urls_in_text};
use marquee_integrations::notifications::{
    ChannelPublicConfig, ChannelSecretConfig, NotificationChannel, NotificationChannelCapabilities,
    NotificationEvent, NotificationPayload, build_notification_channel,
    notification_channel_capabilities,
};

use crate::error::{CoreError, is_unique_violation};

use super::types::{
    DetailedNotificationOutcome, NotificationChannelView, NotificationDispatchOutcome,
    SaveNotificationChannelInput, classify_notification_error,
};
use super::validation::{
    notification_url_origin_changed, preserves_any_stored_channel_credentials,
    preserves_stored_channel_credentials, redact_display_url, resolve_effective_public_config,
    url_contains_secrets, validate_channel_input, validate_channel_ready_for_delivery,
};

const NOTIFICATION_SECRET_AAD: &[u8] = b"marquee:notification_channel:secret_config";
const ENC_PREFIX: &str = "enc:";
const NOTIFICATION_FANOUT_CONCURRENCY: usize = 4;

#[derive(Clone)]
pub struct NotificationService {
    pub(super) db: DbPools,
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

    /// Returns static declarative capabilities for a notification channel type.
    pub const fn capabilities(
        channel_type: NotificationChannelType,
    ) -> NotificationChannelCapabilities {
        notification_channel_capabilities(channel_type)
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
            CoreError::Internal(anyhow::anyhow!(
                "Failed serializing notification config: {e}"
            ))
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
            CoreError::Internal(anyhow::anyhow!(
                "Failed serializing notification secrets: {e}"
            ))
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

    fn model_to_view(
        &self,
        row: notification_channels::Model,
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

    fn build_channel(
        &self,
        row: &notification_channels::Model,
    ) -> Result<Box<dyn NotificationChannel>, CoreError> {
        let channel_type = NotificationChannelType::from_str(&row.channel_type)
            .map_err(|e| CoreError::Internal(anyhow::anyhow!(e.to_string())))?;
        let public_config = self.decrypt_public_config_for_id(row.id, &row.config_json)?;
        let secret_config = self.decrypt_secrets_for_id(row.id, row.secret_config_enc.as_deref())?;
        Ok(build_notification_channel(
            self.http.clone(),
            channel_type,
            public_config,
            secret_config,
            row.allow_insecure_tls,
        ))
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
        let name = validate_channel_input(&input)?;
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
            CoreError::Internal(anyhow::anyhow!(
                "Failed serializing notification config: {e}"
            ))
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
        let name = validate_channel_input(&input)?;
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
                    if !existing.allow_insecure_tls
                        && input.allow_insecure_tls
                        && reusing_any_secret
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
        let channel_type = NotificationChannelType::from_str(&row.channel_type)
            .map_err(|e| CoreError::Internal(anyhow::anyhow!(e.to_string())))?;
        let public_config = self.decrypt_public_config_for_id(row.id, &row.config_json)?;
        let secret_config = self.decrypt_secrets_for_id(row.id, row.secret_config_enc.as_deref())?;
        validate_channel_ready_for_delivery(channel_type, &public_config, &secret_config)?;
        let payload = NotificationPayload::new(
            NotificationEvent::Test,
            "Marquee Test Notification",
            "This is a test notification from Marquee.",
            None,
        );
        let detailed = self.send_row_detailed(&row, &payload, None).await;
        self.persist_delivery_statuses(std::slice::from_ref(&detailed))
            .await;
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
        let _name = validate_channel_input(&input)?;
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

        validate_channel_ready_for_delivery(input.channel_type, &effective_config, &secret_config)?;

        let channel = build_notification_channel(
            self.http.clone(),
            input.channel_type,
            effective_config,
            secret_config,
            input.allow_insecure_tls,
        );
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

    pub(super) async fn dispatch_event_detailed(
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

    pub(super) fn is_subscribed(
        row: &notification_channels::Model,
        event: NotificationEvent,
    ) -> bool {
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

    pub(super) async fn send_row_detailed(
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

    pub(super) async fn persist_delivery_statuses(&self, outcomes: &[DetailedNotificationOutcome]) {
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

#[cfg(test)]
mod tests {
    use std::time::Duration as StdDuration;

    use marquee_integrations::resilience::ClassifiedHttpError;

    use super::*;

    #[tokio::test]
    async fn persist_delivery_statuses_batches_updates_in_single_tx_and_classifies_errors() {
        use tempfile::TempDir;

        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("notif_batch.sqlite");
        let url = format!("sqlite://{}?mode=rwc", db_path.display());
        let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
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
