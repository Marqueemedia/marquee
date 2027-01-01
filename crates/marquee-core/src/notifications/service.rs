//! Notification channel CRUD, live-DB actor RBAC gates, and target adapter construction.
//!
//! Owns [`NotificationService`] CRUD over `notification_channels` with PostgreSQL row locking
//! (`lock_exclusive_pg`), actor-gated `*_for_actor` mutations, and channel factory wiring.
//! Does *not* own AEAD crypto/view mapping (`crypto.rs`), delivery tests (`testing.rs`),
//! outbox routing (`outbox.rs`), or pure input validation (`validation.rs`).

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;

use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder, Set,
};

use marquee_db::{
    DbPools, PgLockExt,
    entities::{notification_channel_tags, notification_channels, tags},
};
use marquee_domain::{NotificationChannelId, NotificationChannelType, TagId};
use marquee_integrations::http::HttpClientFactory;
use marquee_integrations::notifications::{
    ChannelPublicConfig, ChannelSecretConfig, EmailChannel, NotificationChannel,
    NotificationChannelCapabilities, build_notification_channel_with_data_dir,
    notification_channel_capabilities,
};

use crate::auth::AuthPrincipal;
use crate::error::{CoreError, is_unique_violation};
use crate::iam::resolve_actor_context_tx;
use crate::settings::SettingsService;

use super::types::{NotificationChannelView, SaveNotificationChannelInput};
use super::validation::{
    normalize_email_recipients_in_config, notification_url_origin_changed,
    preserves_any_stored_channel_credentials, preserves_stored_channel_credentials,
    resolve_effective_public_config, url_contains_secrets, validate_channel_input,
    validate_channel_ready_for_delivery, validate_custom_script_path_async,
};

pub(super) const NOTIFICATION_FANOUT_CONCURRENCY: usize = 4;

#[derive(Clone)]
pub struct NotificationService {
    pub(super) db: DbPools,
    pub(super) secret_key: Arc<crate::crypto::SecretKey>,
    pub(super) http: HttpClientFactory,
    pub(super) data_dir: Option<PathBuf>,
    pub(super) settings: Option<SettingsService>,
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

    pub(super) fn ensure_custom_script_allowed(
        channel_type: NotificationChannelType,
    ) -> Result<(), CoreError> {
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

    pub(super) async fn ensure_email_smtp_ready(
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

    pub(super) async fn build_channel_for_type(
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

    pub(super) async fn build_channel(
        &self,
        row: &notification_channels::Model,
    ) -> Result<Box<dyn NotificationChannel>, CoreError> {
        let channel_type = NotificationChannelType::from_str(&row.channel_type)
            .map_err(|e| CoreError::Internal(anyhow::anyhow!(e.to_string())))?;
        Self::ensure_custom_script_allowed(channel_type)?;
        self.ensure_email_smtp_ready(channel_type).await?;
        let mut public_config = self.decrypt_public_config_for_id(row.id, &row.config_json)?;
        if !public_config.include_mobile_deep_links
            && let Some(ref settings) = self.settings
            && let Ok(mobile_cfg) = settings.get_mobile().await
            && mobile_cfg.include_mobile_deep_links
        {
            public_config.include_mobile_deep_links = true;
        }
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
    /// `/api/v1/notifications/*` and `/api/v3/notification/*`.
    pub async fn require_custom_script_admin_gate(
        &self,
        principal: &AuthPrincipal,
        incoming_type: Option<NotificationChannelType>,
        existing_id: Option<NotificationChannelId>,
    ) -> Result<(), CoreError> {
        let mut requires_admin_session =
            incoming_type == Some(NotificationChannelType::CustomScript);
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

    pub(super) async fn require_channel_actor_gate_readonly(
        &self,
        principal: &AuthPrincipal,
        incoming_type: Option<NotificationChannelType>,
        existing_id: Option<NotificationChannelId>,
    ) -> Result<(), CoreError> {
        let existing_type = match existing_id {
            Some(id) => self.get_channel_type(id).await?,
            None => None,
        };
        let touches_email = incoming_type == Some(NotificationChannelType::Email)
            || existing_type == Some(NotificationChannelType::Email);
        if touches_email {
            principal.require_session()?;
        }
        let touches_script = incoming_type == Some(NotificationChannelType::CustomScript)
            || existing_type == Some(NotificationChannelType::CustomScript);
        if touches_script {
            principal.require_admin_session()?;
            let live = self
                .db
                .write_tx(|tx| {
                    let uid = principal.user_id;
                    Box::pin(async move { resolve_actor_context_tx(tx, Some(uid), None, false).await })
                })
                .await?;
            if !live.is_some_and(|a| a.is_effective_admin) {
                return Err(CoreError::Forbidden(
                    "Administrator role required for custom_script notification channels".into(),
                ));
            }
        }
        Ok(())
    }

    async fn enforce_channel_actor_gate_tx(
        tx: &DatabaseTransaction,
        principal: &AuthPrincipal,
        incoming_type: Option<NotificationChannelType>,
        existing_type: Option<NotificationChannelType>,
    ) -> Result<(), CoreError> {
        let touches_email = incoming_type == Some(NotificationChannelType::Email)
            || existing_type == Some(NotificationChannelType::Email);
        if touches_email {
            principal.require_session()?;
        }
        let touches_script = incoming_type == Some(NotificationChannelType::CustomScript)
            || existing_type == Some(NotificationChannelType::CustomScript);
        if touches_script {
            if !principal.auth_method.is_interactive_session() {
                return Err(CoreError::Forbidden(
                    "Interactive session required for custom_script notification channels".into(),
                ));
            }
            let live = resolve_actor_context_tx(tx, Some(principal.user_id), None, false).await?;
            if !live.is_some_and(|a| a.is_effective_admin) {
                return Err(CoreError::Forbidden(
                    "Administrator role required for custom_script notification channels".into(),
                ));
            }
        }
        Ok(())
    }

    /// Resolves effective public config and merged secrets when updating or testing against an
    /// existing channel row, enforcing anti-exfiltration invariants.
    pub(super) fn resolve_existing_channel_update(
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

    pub(super) async fn load_channel_tags_map(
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

    pub async fn get(
        &self,
        id: NotificationChannelId,
    ) -> Result<NotificationChannelView, CoreError> {
        let row = notification_channels::Entity::find_by_id(id.as_i64())
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("Notification channel {id} not found")))?;
        let mut tags_map = self.load_channel_tags_map(&[row.id]).await?;
        let tag_ids = tags_map.remove(&row.id).unwrap_or_default();
        self.model_to_view(row, tag_ids)
    }

    /// Actor-gated channel creation enforcing live-DB `CustomScript` Admin session and `Email`
    /// interactive session boundaries inside `write_tx`.
    pub async fn create_for_actor(
        &self,
        principal: &AuthPrincipal,
        input: SaveNotificationChannelInput,
    ) -> Result<NotificationChannelView, CoreError> {
        self.require_channel_actor_gate_readonly(principal, Some(input.channel_type), None)
            .await?;
        self.create_inner(input, Some(principal.clone())).await
    }

    pub async fn create(
        &self,
        input: SaveNotificationChannelInput,
    ) -> Result<NotificationChannelView, CoreError> {
        self.create_inner(input, None).await
    }

    async fn create_inner(
        &self,
        mut input: SaveNotificationChannelInput,
        actor: Option<AuthPrincipal>,
    ) -> Result<NotificationChannelView, CoreError> {
        Self::ensure_custom_script_allowed(input.channel_type)?;
        if input
            .config
            .url
            .as_deref()
            .is_some_and(|u| u.trim().is_empty())
        {
            input.config.url = None;
        }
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
                let actor = actor.clone();
                Box::pin(async move {
                    if let Some(ref principal) = actor {
                        Self::enforce_channel_actor_gate_tx(
                            tx,
                            principal,
                            Some(input.channel_type),
                            None,
                        )
                        .await?;
                    }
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
                        on_issue_created: Set(input.on_issue_created),
                        on_issue_resolved: Set(input.on_issue_resolved),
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

    /// Actor-gated channel update enforcing live-DB `CustomScript` Admin session and `Email`
    /// interactive session boundaries inside `write_tx` under `lock_exclusive_pg`.
    pub async fn update_for_actor(
        &self,
        principal: &AuthPrincipal,
        id: NotificationChannelId,
        input: SaveNotificationChannelInput,
    ) -> Result<NotificationChannelView, CoreError> {
        self.require_channel_actor_gate_readonly(principal, Some(input.channel_type), Some(id))
            .await?;
        self.update_inner(id, input, Some(principal.clone())).await
    }

    pub async fn update(
        &self,
        id: NotificationChannelId,
        input: SaveNotificationChannelInput,
    ) -> Result<NotificationChannelView, CoreError> {
        self.update_inner(id, input, None).await
    }

    async fn update_inner(
        &self,
        id: NotificationChannelId,
        mut input: SaveNotificationChannelInput,
        actor: Option<AuthPrincipal>,
    ) -> Result<NotificationChannelView, CoreError> {
        Self::ensure_custom_script_allowed(input.channel_type)?;
        if input
            .config
            .url
            .as_deref()
            .is_some_and(|u| u.trim().is_empty())
        {
            input.config.url = None;
        }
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
            .write_tx_retry(|tx| {
                let name = name.clone();
                let incoming_config = incoming_config.clone();
                let incoming_secrets = incoming_secrets.clone();
                let clean_tags = clean_tags.clone();
                let svc = svc.clone();
                let actor = actor.clone();
                Box::pin(async move {
                    let existing = notification_channels::Entity::find_by_id(id.as_i64())
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                        .ok_or_else(|| {
                            CoreError::NotFound(format!("Notification channel {id} not found"))
                        })?;
                    if let Some(ref principal) = actor {
                        let existing_type =
                            NotificationChannelType::from_str(&existing.channel_type).ok();
                        Self::enforce_channel_actor_gate_tx(
                            tx,
                            principal,
                            Some(input.channel_type),
                            existing_type,
                        )
                        .await?;
                    }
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
                    am.on_issue_created = Set(input.on_issue_created);
                    am.on_issue_resolved = Set(input.on_issue_resolved);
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
                    use sea_orm::QuerySelect;
                    let cur_tags: std::collections::BTreeSet<i64> = notification_channel_tags::Entity::find()
                        .select_only().column(notification_channel_tags::Column::TagId)
                        .filter(notification_channel_tags::Column::ChannelId.eq(row.id))
                        .into_tuple::<i64>().all(tx).await?.into_iter().collect();
                    let want_tags: std::collections::BTreeSet<i64> = clean_tags.iter().copied().collect();
                    let rm_tags: Vec<i64> = cur_tags.difference(&want_tags).copied().collect();
                    for chunk in rm_tags.chunks(400) {
                        notification_channel_tags::Entity::delete_many()
                            .filter(notification_channel_tags::Column::ChannelId.eq(row.id))
                            .filter(notification_channel_tags::Column::TagId.is_in(chunk.to_vec()))
                            .exec(tx).await?;
                    }
                    let add_tags: Vec<notification_channel_tags::ActiveModel> = want_tags
                        .difference(&cur_tags).copied()
                        .map(|tid| notification_channel_tags::ActiveModel { channel_id: Set(row.id), tag_id: Set(tid) })
                        .collect();
                    for chunk in add_tags.chunks(400) {
                        match notification_channel_tags::Entity::insert_many(chunk.to_vec())
                            .on_conflict(sea_orm::sea_query::OnConflict::columns([
                                notification_channel_tags::Column::ChannelId,
                                notification_channel_tags::Column::TagId,
                            ]).do_nothing().to_owned())
                            .exec(tx).await
                        {
                            Ok(_) | Err(sea_orm::DbErr::RecordNotInserted) => {}
                            Err(e) => return Err(e.into()),
                        }
                    }
                    Ok::<_, CoreError>(row)
                })
            })
            .await?;

        self.model_to_view(saved, clean_tags.into_iter().map(TagId::new).collect())
    }

    /// Actor-gated channel deletion enforcing live-DB `CustomScript` Admin session and `Email`
    /// interactive session boundaries inside `write_tx` under `lock_exclusive_pg`.
    pub async fn delete_for_actor(
        &self,
        principal: &AuthPrincipal,
        id: NotificationChannelId,
    ) -> Result<(), CoreError> {
        self.require_channel_actor_gate_readonly(principal, None, Some(id))
            .await?;
        self.delete_inner(id, Some(principal.clone())).await
    }

    pub async fn delete(&self, id: NotificationChannelId) -> Result<(), CoreError> {
        self.delete_inner(id, None).await
    }

    async fn delete_inner(
        &self,
        id: NotificationChannelId,
        actor: Option<AuthPrincipal>,
    ) -> Result<(), CoreError> {
        self.db
            .write_tx(|tx| {
                let actor = actor.clone();
                Box::pin(async move {
                    let existing = notification_channels::Entity::find_by_id(id.as_i64())
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                        .ok_or_else(|| {
                            CoreError::NotFound(format!("Notification channel {id} not found"))
                        })?;
                    if let Some(ref principal) = actor {
                        let existing_type =
                            NotificationChannelType::from_str(&existing.channel_type).ok();
                        Self::enforce_channel_actor_gate_tx(tx, principal, None, existing_type)
                            .await?;
                    }
                    notification_channels::Entity::delete_by_id(existing.id)
                        .exec(tx)
                        .await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await
    }
}
