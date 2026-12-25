//! Notification channel CRUD, per-row secret encryption, and bounded-concurrency dispatch.
//!
//! Owns [`NotificationService`]: reads/writes `notification_channels`, builds target adapters via
//! `marquee_integrations::notifications::build_notification_channel`, fans out deliveries with
//! bounded concurrency, and persists delivery statuses in a single batched `write_tx`.
//! Does *not* own outbox topic routing (`outbox.rs`) or pure input validation (`validation.rs`).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;

use chrono::Utc;
use futures::stream::{self, StreamExt};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use secrecy::ExposeSecret;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use marquee_db::{
    DbPools,
    entities::{notification_channel_tags, notification_channels, tags, version_target_tags, version_targets},
};
use marquee_domain::{NotificationChannelId, NotificationChannelType, TagId};
use marquee_integrations::http::{HttpClientFactory, redact_urls_in_text};
use marquee_integrations::notifications::{
    ChannelPublicConfig, ChannelSecretConfig, EmailChannel, NotificationChannel,
    NotificationChannelCapabilities, NotificationEvent, NotificationPayload,
    build_notification_channel_with_data_dir, notification_channel_capabilities,
};

use crate::auth::AuthPrincipal;
use crate::error::{CoreError, is_unique_violation};
use crate::settings::SettingsService;

use super::types::{
    DetailedNotificationOutcome, NotificationChannelView, NotificationDispatchOutcome,
    SaveNotificationChannelInput, classify_notification_error,
};
use super::validation::{
    normalize_email_recipients_in_config, notification_url_origin_changed,
    preserves_any_stored_channel_credentials, preserves_stored_channel_credentials,
    redact_display_url, resolve_effective_public_config, url_contains_secrets,
    validate_channel_input, validate_channel_ready_for_delivery, validate_custom_script_path_async,
};

const NOTIFICATION_SECRET_AAD: &[u8] = b"marquee:notification_channel:secret_config";
const ENC_PREFIX: &str = "enc:";
const NOTIFICATION_FANOUT_CONCURRENCY: usize = 4;

#[derive(Clone)]
pub struct NotificationService {
    pub(super) db: DbPools,
    secret_key: Arc<crate::crypto::SecretKey>,
    http: HttpClientFactory,
    data_dir: Option<PathBuf>,
    settings: Option<SettingsService>,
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
            data_dir: None,
            settings: None,
        }
    }

    pub fn with_data_dir(mut self, data_dir: PathBuf) -> Self {
        self.data_dir = Some(data_dir);
        self
    }

    pub fn with_settings(mut self, settings: SettingsService) -> Self {
        self.settings = Some(settings);
        self
    }

    fn ensure_custom_script_allowed(channel_type: NotificationChannelType) -> Result<(), CoreError> {
        if channel_type == NotificationChannelType::CustomScript
            && crate::media_fs::is_read_only_env_locked()
        {
            return Err(CoreError::Forbidden(
                "Custom Script notifications are disabled while MARQUEE_READ_ONLY is active"
                    .to_string(),
            ));
        }
        Ok(())
    }

    async fn ensure_email_smtp_ready(
        &self,
        channel_type: NotificationChannelType,
    ) -> Result<(), CoreError> {
        if channel_type == NotificationChannelType::Email {
            let ready = match self.settings.as_ref() {
                Some(settings) => settings.build_smtp_client().await?.is_some(),
                None => false,
            };
            if !ready {
                return Err(CoreError::validation(
                    "Outbound SMTP email is not enabled or configured in Settings → Notifications",
                    Some("channel_type"),
                ));
            }
        }
        Ok(())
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
            on_request_pending: row.on_request_pending,
            on_request_approved: row.on_request_approved,
            on_request_declined: row.on_request_declined,
            on_request_available: row.on_request_available,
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

    async fn build_channel_for_type(
        &self,
        channel_type: NotificationChannelType,
        public_config: ChannelPublicConfig,
        secret_config: ChannelSecretConfig,
        allow_insecure_tls: bool,
    ) -> Result<Box<dyn NotificationChannel>, CoreError> {
        if channel_type == NotificationChannelType::Email {
            if let Some(ref settings) = self.settings
                && let Some(smtp) = settings.build_smtp_client().await?
            {
                let general = settings.get_general().await?;
                return Ok(Box::new(EmailChannel::new(
                    smtp,
                    general.instance_name,
                    public_config,
                )));
            }
            return Ok(Box::new(EmailChannel::unconfigured(public_config)));
        }
        Ok(build_notification_channel_with_data_dir(
            self.http.clone(),
            channel_type,
            public_config,
            secret_config,
            allow_insecure_tls,
            self.data_dir.clone(),
        ))
    }

    async fn build_channel(
        &self,
        row: &notification_channels::Model,
    ) -> Result<Box<dyn NotificationChannel>, CoreError> {
        let channel_type = NotificationChannelType::from_str(&row.channel_type)
            .map_err(|e| CoreError::Internal(anyhow::anyhow!(e.to_string())))?;
        Self::ensure_custom_script_allowed(channel_type)?;
        self.ensure_email_smtp_ready(channel_type).await?;
        let public_config = self.decrypt_public_config_for_id(row.id, &row.config_json)?;
        let secret_config = self.decrypt_secrets_for_id(row.id, row.secret_config_enc.as_deref())?;
        self.build_channel_for_type(
            channel_type,
            public_config,
            secret_config,
            row.allow_insecure_tls,
        )
        .await
    }

    /// Lightweight read-only lookup of a channel's [`NotificationChannelType`] for route RBAC checks.
    pub async fn get_channel_type(
        &self,
        id: NotificationChannelId,
    ) -> Result<Option<NotificationChannelType>, CoreError> {
        let row = notification_channels::Entity::find_by_id(id.as_i64())
            .one(self.db.read().conn())
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let ct = NotificationChannelType::from_str(&row.channel_type)
            .map_err(|e| CoreError::Internal(anyhow::anyhow!(e.to_string())))?;
        Ok(Some(ct))
    }

    /// Single-source-of-truth RBAC gate for `custom_script` notification channels across both
    /// `/api/v1/notifications/*` and `/api/v3/notification/*`: requires an interactive
    /// effective-`Admin` session whenever creating, modifying, testing, or deleting a
    /// `custom_script` channel (rejecting API keys and non-Admin `system.settings` delegates).
    pub async fn require_custom_script_admin_gate(
        &self,
        principal: &AuthPrincipal,
        incoming_type: Option<NotificationChannelType>,
        existing_id: Option<NotificationChannelId>,
    ) -> Result<(), CoreError> {
        let mut requires_admin_session = incoming_type == Some(NotificationChannelType::CustomScript);
        if !requires_admin_session
            && let Some(id) = existing_id
            && self.get_channel_type(id).await? == Some(NotificationChannelType::CustomScript)
        {
            requires_admin_session = true;
        }
        if requires_admin_session {
            principal.require_admin_session()?;
        }
        Ok(())
    }

    /// Resolves effective public config and merged secrets when updating or testing against an
    /// existing channel row, enforcing anti-exfiltration invariants (forbidding silent secret/URL
    /// reuse across `channel_type` changes, `allow_insecure_tls` enablement, or URL origin changes).
    fn resolve_existing_channel_update(
        &self,
        existing: &notification_channels::Model,
        incoming_type: NotificationChannelType,
        incoming_allow_insecure_tls: bool,
        incoming_config: &ChannelPublicConfig,
        incoming_secrets: Option<&ChannelSecretConfig>,
    ) -> Result<(ChannelPublicConfig, ChannelSecretConfig), CoreError> {
        let existing_public =
            self.decrypt_public_config_for_id(existing.id, &existing.config_json)?;
        let current_secrets =
            self.decrypt_secrets_for_id(existing.id, existing.secret_config_enc.as_deref())?;
        let (effective_config, preserved_secret_url) =
            resolve_effective_public_config(&existing_public, incoming_config);
        let reusing_any_secret =
            preserves_any_stored_channel_credentials(&current_secrets, incoming_secrets)
                || preserved_secret_url;

        if existing.channel_type != incoming_type.as_str() && reusing_any_secret {
            return Err(CoreError::validation(
                "Changing notification channel type requires re-entering or clearing stored credentials",
                Some("secrets"),
            ));
        }
        if !existing.allow_insecure_tls && incoming_allow_insecure_tls && reusing_any_secret {
            return Err(CoreError::validation(
                "Enabling allow_insecure_tls requires re-entering or clearing stored credentials",
                Some("secrets"),
            ));
        }
        if notification_url_origin_changed(
            existing_public.url.as_deref(),
            effective_config.url.as_deref(),
        ) && preserves_stored_channel_credentials(&current_secrets, incoming_secrets)
        {
            return Err(CoreError::validation(
                "Changing notification channel URL origin requires re-entering or clearing stored credentials",
                Some("secrets"),
            ));
        }

        let mut effective_secrets = current_secrets;
        if let Some(incoming) = incoming_secrets {
            effective_secrets.merge_from(incoming);
        }
        Ok((effective_config, effective_secrets))
    }

    async fn load_channel_tags_map(
        &self,
        channel_ids: &[i64],
    ) -> Result<HashMap<i64, Vec<TagId>>, CoreError> {
        if channel_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows = notification_channel_tags::Entity::find()
            .filter(notification_channel_tags::Column::ChannelId.is_in(channel_ids.to_vec()))
            .all(self.db.read().conn())
            .await?;
        let mut map: HashMap<i64, Vec<TagId>> = HashMap::new();
        for r in rows {
            map.entry(r.channel_id)
                .or_default()
                .push(TagId::new(r.tag_id));
        }
        for ids in map.values_mut() {
            ids.sort_by_key(|t| t.as_i64());
        }
        Ok(map)
    }

    async fn load_event_target_tags(
        &self,
        payload: &NotificationPayload,
    ) -> Result<Option<HashSet<i64>>, CoreError> {
        let Some(data) = payload.details.as_ref() else {
            return Ok(None);
        };
        let conn = self.db.read().conn();
        if let Some(vt_id) = data.get("version_target_id").and_then(serde_json::Value::as_i64) {
            let rows = version_target_tags::Entity::find()
                .filter(version_target_tags::Column::VersionTargetId.eq(vt_id))
                .all(conn)
                .await?;
            return Ok(Some(rows.into_iter().map(|r| r.tag_id).collect()));
        }
        if let Some(mid) = data.get("media_item_id").and_then(serde_json::Value::as_i64) {
            let vt_ids: Vec<i64> = version_targets::Entity::find()
                .filter(version_targets::Column::MediaItemId.eq(mid))
                .all(conn)
                .await?
                .into_iter()
                .map(|t| t.id)
                .collect();
            if vt_ids.is_empty() {
                return Ok(Some(HashSet::new()));
            }
            let rows = version_target_tags::Entity::find()
                .filter(version_target_tags::Column::VersionTargetId.is_in(vt_ids))
                .all(conn)
                .await?;
            return Ok(Some(rows.into_iter().map(|r| r.tag_id).collect()));
        }
        Ok(None)
    }

    pub(super) async fn channel_matches_event_tags(
        &self,
        channel_id: i64,
        payload: &NotificationPayload,
    ) -> Result<bool, CoreError> {
        let event_tags = self.load_event_target_tags(payload).await?;
        let Some(target_tags) = event_tags else {
            return Ok(true);
        };
        let ch_tags = notification_channel_tags::Entity::find()
            .filter(notification_channel_tags::Column::ChannelId.eq(channel_id))
            .all(self.db.read().conn())
            .await?;
        if ch_tags.is_empty() {
            return Ok(true);
        }
        Ok(ch_tags.iter().any(|ct| target_tags.contains(&ct.tag_id)))
    }

    pub async fn list(&self) -> Result<Vec<NotificationChannelView>, CoreError> {
        let rows = notification_channels::Entity::find()
            .order_by_asc(notification_channels::Column::Name)
            .all(self.db.read().conn())
            .await?;
        let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
        let mut tags_map = self.load_channel_tags_map(&ids).await?;
        rows.into_iter()
            .map(|r| {
                let tag_ids = tags_map.remove(&r.id).unwrap_or_default();
                self.model_to_view(r, tag_ids)
            })
            .collect()
    }

    pub async fn get(&self, id: NotificationChannelId) -> Result<NotificationChannelView, CoreError> {
        let row = notification_channels::Entity::find_by_id(id.as_i64())
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("Notification channel {id} not found")))?;
        let mut tags_map = self.load_channel_tags_map(&[row.id]).await?;
        let tag_ids = tags_map.remove(&row.id).unwrap_or_default();
        self.model_to_view(row, tag_ids)
    }

    pub async fn create(
        &self,
        mut input: SaveNotificationChannelInput,
    ) -> Result<NotificationChannelView, CoreError> {
        Self::ensure_custom_script_allowed(input.channel_type)?;
        let name = validate_channel_input(&input)?;
        validate_custom_script_path_async(
            input.channel_type,
            &input.config,
            self.data_dir.clone(),
        )
        .await?;
        normalize_email_recipients_in_config(input.channel_type, &mut input.config)?;
        if input.channel_type == NotificationChannelType::Apprise {
            let empty_secrets = ChannelSecretConfig::default();
            validate_channel_ready_for_delivery(
                input.channel_type,
                &input.config,
                input.secrets.as_ref().unwrap_or(&empty_secrets),
            )?;
        }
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
        let clean_tags: Vec<i64> = input
            .tag_ids
            .iter()
            .map(|t| t.as_i64())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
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
                let clean_tags = clean_tags.clone();
                let svc = svc.clone();
                Box::pin(async move {
                    if !clean_tags.is_empty() {
                        let found = tags::Entity::find()
                            .filter(tags::Column::Id.is_in(clean_tags.clone()))
                            .all(tx)
                            .await?
                            .len();
                        if found != clean_tags.len() {
                            return Err(CoreError::validation(
                                "One or more referenced tag IDs do not exist",
                                Some("tag_ids"),
                            ));
                        }
                    }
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
                        on_request_pending: Set(input.on_request_pending),
                        on_request_approved: Set(input.on_request_approved),
                        on_request_declined: Set(input.on_request_declined),
                        on_request_available: Set(input.on_request_available),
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
                    if !clean_tags.is_empty() {
                        let links: Vec<notification_channel_tags::ActiveModel> = clean_tags
                            .iter()
                            .map(|tid| notification_channel_tags::ActiveModel {
                                channel_id: Set(row.id),
                                tag_id: Set(*tid),
                            })
                            .collect();
                        notification_channel_tags::Entity::insert_many(links)
                            .exec(tx)
                            .await?;
                    }
                    Ok::<_, CoreError>(row)
                })
            })
            .await?;

        self.model_to_view(saved, clean_tags.into_iter().map(TagId::new).collect())
    }

    pub async fn update(
        &self,
        id: NotificationChannelId,
        mut input: SaveNotificationChannelInput,
    ) -> Result<NotificationChannelView, CoreError> {
        Self::ensure_custom_script_allowed(input.channel_type)?;
        let name = validate_channel_input(&input)?;
        validate_custom_script_path_async(
            input.channel_type,
            &input.config,
            self.data_dir.clone(),
        )
        .await?;
        normalize_email_recipients_in_config(input.channel_type, &mut input.config)?;
        let clean_tags: Vec<i64> = input
            .tag_ids
            .iter()
            .map(|t| t.as_i64())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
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
                let clean_tags = clean_tags.clone();
                let svc = svc.clone();
                Box::pin(async move {
                    let existing = notification_channels::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                        .ok_or_else(|| {
                            CoreError::NotFound(format!("Notification channel {id} not found"))
                        })?;
                    if !clean_tags.is_empty() {
                        let found = tags::Entity::find()
                            .filter(tags::Column::Id.is_in(clean_tags.clone()))
                            .all(tx)
                            .await?
                            .len();
                        if found != clean_tags.len() {
                            return Err(CoreError::validation(
                                "One or more referenced tag IDs do not exist",
                                Some("tag_ids"),
                            ));
                        }
                    }

                    let (effective_config, effective_secrets) = svc
                        .resolve_existing_channel_update(
                            &existing,
                            input.channel_type,
                            input.allow_insecure_tls,
                            &incoming_config,
                            incoming_secrets.as_ref(),
                        )?;
                    if input.channel_type == NotificationChannelType::Apprise {
                        validate_channel_ready_for_delivery(
                            input.channel_type,
                            &effective_config,
                            &effective_secrets,
                        )?;
                    }

                    let config_json =
                        svc.serialize_public_config_for_id(existing.id, &effective_config)?;
                    let merged_secret_enc = if incoming_secrets.is_some() {
                        svc.encrypt_secrets_for_id(existing.id, &effective_secrets)?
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
                    am.on_request_pending = Set(input.on_request_pending);
                    am.on_request_approved = Set(input.on_request_approved);
                    am.on_request_declined = Set(input.on_request_declined);
                    am.on_request_available = Set(input.on_request_available);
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
                    notification_channel_tags::Entity::delete_many()
                        .filter(notification_channel_tags::Column::ChannelId.eq(row.id))
                        .exec(tx)
                        .await?;
                    if !clean_tags.is_empty() {
                        let links: Vec<notification_channel_tags::ActiveModel> = clean_tags
                            .iter()
                            .map(|tid| notification_channel_tags::ActiveModel {
                                channel_id: Set(row.id),
                                tag_id: Set(*tid),
                            })
                            .collect();
                        notification_channel_tags::Entity::insert_many(links)
                            .exec(tx)
                            .await?;
                    }
                    Ok::<_, CoreError>(row)
                })
            })
            .await?;

        self.model_to_view(saved, clean_tags.into_iter().map(TagId::new).collect())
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
        Self::ensure_custom_script_allowed(channel_type)?;
        self.ensure_email_smtp_ready(channel_type).await?;
        let public_config = self.decrypt_public_config_for_id(row.id, &row.config_json)?;
        let secret_config = self.decrypt_secrets_for_id(row.id, row.secret_config_enc.as_deref())?;
        validate_channel_ready_for_delivery(channel_type, &public_config, &secret_config)?;
        validate_custom_script_path_async(channel_type, &public_config, self.data_dir.clone())
            .await?;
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
        Self::ensure_custom_script_allowed(input.channel_type)?;
        self.ensure_email_smtp_ready(input.channel_type).await?;
        let _name = validate_channel_input(&input)?;
        let (effective_config, secret_config) = if let Some(id) = existing_id {
            let existing = notification_channels::Entity::find_by_id(id.as_i64())
                .one(self.db.read().conn())
                .await?
                .ok_or_else(|| {
                    CoreError::NotFound(format!("Notification channel {id} not found"))
                })?;
            self.resolve_existing_channel_update(
                &existing,
                input.channel_type,
                input.allow_insecure_tls,
                &input.config,
                input.secrets.as_ref(),
            )?
        } else {
            (input.config, input.secrets.unwrap_or_default())
        };

        validate_channel_ready_for_delivery(
            input.channel_type,
            &effective_config,
            &secret_config,
        )?;
        validate_custom_script_path_async(
            input.channel_type,
            &effective_config,
            self.data_dir.clone(),
        )
        .await?;

        let channel = self
            .build_channel_for_type(
                input.channel_type,
                effective_config,
                secret_config,
                input.allow_insecure_tls,
            )
            .await?;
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

        let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
        let tags_map = self.load_channel_tags_map(&ids).await?;
        let event_tags = self.load_event_target_tags(payload).await?;
        let target_rows: Vec<(usize, notification_channels::Model)> = rows
            .into_iter()
            .filter(|row| Self::is_subscribed(row, payload.event))
            .filter(|row| {
                let Some(ref target_tags) = event_tags else {
                    return true;
                };
                let Some(ch_tags) = tags_map.get(&row.id).filter(|t| !t.is_empty()) else {
                    return true;
                };
                ch_tags.iter().any(|t| target_tags.contains(&t.as_i64()))
            })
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
            NotificationEvent::RequestPending => row.on_request_pending,
            NotificationEvent::RequestApproved => row.on_request_approved,
            NotificationEvent::RequestDeclined => row.on_request_declined,
            NotificationEvent::RequestAvailable => row.on_request_available,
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
        let channel = match self.build_channel(row).await {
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
                on_request_pending: false,
                on_request_approved: false,
                on_request_declined: false,
                on_request_available: false,
                tag_ids: vec![],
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
                on_request_pending: false,
                on_request_approved: false,
                on_request_declined: false,
                on_request_available: false,
                tag_ids: vec![],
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

    #[tokio::test]
    async fn email_channel_crud_and_dedicated_request_event_subscriptions() {
        use tempfile::TempDir;

        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("notif_email.sqlite");
        let url = format!("sqlite://{}?mode=rwc", db_path.display());
        let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
        let key = Arc::new(crate::crypto::SecretKey::ephemeral_for_tests());
        let svc = NotificationService::new(pools.clone(), key, HttpClientFactory::new_default());

        // Missing recipients must fail validation.
        assert!(
            svc.create(SaveNotificationChannelInput {
                name: "Bad Email".to_string(),
                channel_type: NotificationChannelType::Email,
                enabled: true,
                allow_insecure_tls: false,
                on_grab: false,
                on_import: false,
                on_upgrade: false,
                on_rename: false,
                on_delete: false,
                on_download_failed: false,
                on_health_issue: false,
                on_request_pending: true,
                on_request_approved: false,
                on_request_declined: false,
                on_request_available: true,
                tag_ids: vec![],
                config: ChannelPublicConfig::default(),
                secrets: None,
            })
            .await
            .is_err()
        );

        let created = svc
            .create(SaveNotificationChannelInput {
                name: "Admin Email".to_string(),
                channel_type: NotificationChannelType::Email,
                enabled: true,
                allow_insecure_tls: false,
                on_grab: false,
                on_import: false,
                on_upgrade: false,
                on_rename: false,
                on_delete: false,
                on_download_failed: false,
                on_health_issue: false,
                on_request_pending: true,
                on_request_approved: false,
                on_request_declined: false,
                on_request_available: true,
                tag_ids: vec![],
                config: ChannelPublicConfig {
                    recipients: Some(vec![
                        "  Admin@Example.com ".to_string(),
                        "admin@example.com".to_string(),
                        "   ".to_string(),
                    ]),
                    ..Default::default()
                },
                secrets: None,
            })
            .await
            .unwrap();
        assert_eq!(created.channel_type, NotificationChannelType::Email);
        assert_eq!(
            created.config.recipients.as_deref(),
            Some(&["Admin@Example.com".to_string()][..])
        );
        assert!(matches!(
            svc.test_channel(created.id).await,
            Err(CoreError::Validation { .. })
        ));
        assert!(created.on_request_pending);
        assert!(!created.on_request_approved);
        assert!(created.on_request_available);

        let row = notification_channels::Entity::find_by_id(created.id.as_i64())
            .one(pools.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert!(NotificationService::is_subscribed(
            &row,
            NotificationEvent::RequestPending
        ));
        assert!(!NotificationService::is_subscribed(
            &row,
            NotificationEvent::RequestApproved
        ));
        assert!(!NotificationService::is_subscribed(
            &row,
            NotificationEvent::RequestDeclined
        ));
        assert!(NotificationService::is_subscribed(
            &row,
            NotificationEvent::RequestAvailable
        ));
        assert!(!NotificationService::is_subscribed(
            &row,
            NotificationEvent::Import
        ));
    }
}
