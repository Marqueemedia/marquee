//! Backup-restore secret-origin & TLS-downgrade enforcement (anti-ciphertext-replay guard).
//!
//! Owns [`BackupOriginCheckInput`] and [`enforce_backup_secret_origin_bindings_tx`] so partial or
//! unsigned JSON backups that modify public endpoints or weaken TLS without an authenticated
//! paired secret row cannot reuse live AEAD-encrypted credentials against a new destination.
//! Does *not* own snapshot MAC verification (`backups/mod.rs`) or transaction orchestration
//! (`backups/config_restore.rs`).

use std::collections::BTreeMap;

use sea_orm::DatabaseTransaction;
use secrecy::ExposeSecret;
use serde_json::Value;

use crate::acquisition::check_prowlarr_secret_origin_binding;
use crate::config_store::ConfigStore;
use crate::error::CoreError;
use crate::settings::{
    AuthSecrets, AuthSettings, AutomationSecrets, AutomationSettings, CONFIG_KEY_AUTH_SECRETS,
    CONFIG_KEY_AUTOMATION, CONFIG_KEY_AUTOMATION_SECRETS, CONFIG_KEY_EMAIL,
    CONFIG_KEY_EMAIL_SECRETS, CONFIG_KEY_METADATA, CONFIG_KEY_METADATA_SECRETS, EmailSecrets,
    EmailSettings, IncomingMetadataSecrets, MetadataSecrets, MetadataSettings,
    check_auth_secret_origin_binding, check_automation_secret_origin_binding,
    check_email_secret_origin_binding, check_metadata_secret_origin_binding,
};

pub(super) struct BackupOriginCheckInput<'a> {
    pub(super) mac_verified: bool,
    pub(super) seen_auth_secrets: bool,
    pub(super) seen_email: bool,
    pub(super) seen_email_secrets: bool,
    pub(super) seen_meta: bool,
    pub(super) seen_meta_secrets: bool,
    pub(super) seen_auto: bool,
    pub(super) seen_auto_secrets: bool,
    pub(super) seen_prowlarr_config: bool,
    pub(super) seen_prowlarr_api_key: bool,
    pub(super) prev_auth: Option<&'a AuthSettings>,
    pub(super) next_auth: Option<&'a AuthSettings>,
    pub(super) next_email: Option<&'a EmailSettings>,
    pub(super) next_meta: Option<&'a MetadataSettings>,
    pub(super) next_auto: Option<&'a AutomationSettings>,
    pub(super) next_prowlarr_base_url: Option<&'a str>,
}

/// Verifies all 5 paired public+secret origin/TLS-binding invariants inside `tx` (under already-held
/// `setting:*` advisory locks) and records any required secret clears into `pending_writes`.
///
/// Encrypted secret rows in unsigned snapshots are rejected earlier in `apply_backup_snapshot`, so
/// whenever `(!mac_verified || !seen_*_secrets)` holds, no newly supplied plaintext secret is
/// present and every domain check runs with `incoming_*_present = false`.
pub(super) async fn enforce_backup_secret_origin_bindings_tx(
    tx: &DatabaseTransaction,
    config_store: &ConfigStore,
    input: BackupOriginCheckInput<'_>,
    pending_writes: &mut BTreeMap<String, Option<(String, bool, i32)>>,
) -> Result<(), CoreError> {
    if let (Some(prev_auth), Some(next_auth)) = (input.prev_auth, input.next_auth)
        && (!input.mac_verified || !input.seen_auth_secrets)
    {
        let mut auth_secrets: AuthSecrets = config_store
            .get_secret_json_tx(tx, CONFIG_KEY_AUTH_SECRETS)
            .await?
            .unwrap_or_default();
        if check_auth_secret_origin_binding(prev_auth, next_auth, &auth_secrets, false)?
            && !input.seen_auth_secrets
        {
            auth_secrets.oidc_client_secret = None;
            let json = serde_json::to_string(&auth_secrets).map_err(|e| {
                CoreError::Internal(anyhow::anyhow!(
                    "Failed serializing cleared auth secrets: {e}"
                ))
            })?;
            let enc = config_store.encrypt_setting_value(CONFIG_KEY_AUTH_SECRETS, &json)?;
            pending_writes.insert(CONFIG_KEY_AUTH_SECRETS.to_string(), Some((enc, true, 1)));
        }
    }

    if input.seen_email
        && (!input.mac_verified || !input.seen_email_secrets)
        && let Some(next_email) = input.next_email
    {
        let prev_email: EmailSettings = config_store
            .get_json_tx(tx, CONFIG_KEY_EMAIL)
            .await?
            .unwrap_or_default();
        let mut email_secrets: EmailSecrets = config_store
            .get_secret_json_tx(tx, CONFIG_KEY_EMAIL_SECRETS)
            .await?
            .unwrap_or_default();
        let (clear_all, clear_user) = check_email_secret_origin_binding(
            &prev_email,
            next_email,
            &email_secrets,
            false,
            false,
        )?;
        if (clear_all || clear_user) && !input.seen_email_secrets {
            if clear_all {
                email_secrets.password = None;
            }
            email_secrets.username = None;
            let json = serde_json::to_string(&email_secrets).map_err(|e| {
                CoreError::Internal(anyhow::anyhow!(
                    "Failed serializing cleared email secrets: {e}"
                ))
            })?;
            let enc = config_store.encrypt_setting_value(CONFIG_KEY_EMAIL_SECRETS, &json)?;
            pending_writes.insert(CONFIG_KEY_EMAIL_SECRETS.to_string(), Some((enc, true, 1)));
        }
    }

    if input.seen_meta
        && (!input.mac_verified || !input.seen_meta_secrets)
        && let Some(next_meta) = input.next_meta
    {
        let prev_meta: MetadataSettings = config_store
            .get_json_tx(tx, CONFIG_KEY_METADATA)
            .await?
            .unwrap_or_default();
        let meta_secrets: MetadataSecrets = config_store
            .get_secret_json_tx(tx, CONFIG_KEY_METADATA_SECRETS)
            .await?
            .unwrap_or_default();
        check_metadata_secret_origin_binding(
            &prev_meta,
            next_meta,
            &meta_secrets,
            IncomingMetadataSecrets::default(),
        )?;
    }

    if input.seen_auto
        && (!input.mac_verified || !input.seen_auto_secrets)
        && let Some(next_auto) = input.next_auto
    {
        let prev_auto: AutomationSettings = config_store
            .get_json_tx(tx, CONFIG_KEY_AUTOMATION)
            .await?
            .unwrap_or_default();
        let mut auto_secrets: AutomationSecrets = config_store
            .get_secret_json_tx(tx, CONFIG_KEY_AUTOMATION_SECRETS)
            .await?
            .unwrap_or_default();
        if check_automation_secret_origin_binding(&prev_auto, next_auto, &auto_secrets, false)?
            && !input.seen_auto_secrets
        {
            auto_secrets.cross_seed_api_key = None;
            let json = serde_json::to_string(&auto_secrets).map_err(|e| {
                CoreError::Internal(anyhow::anyhow!(
                    "Failed serializing cleared automation secrets: {e}"
                ))
            })?;
            let enc = config_store.encrypt_setting_value(CONFIG_KEY_AUTOMATION_SECRETS, &json)?;
            pending_writes.insert(
                CONFIG_KEY_AUTOMATION_SECRETS.to_string(),
                Some((enc, true, 1)),
            );
        }
    }

    if input.seen_prowlarr_config
        && (!input.mac_verified || !input.seen_prowlarr_api_key)
        && let Some(next_base_url) = input.next_prowlarr_base_url
    {
        let prev_base_url = config_store
            .get_json_tx::<Value>(tx, "prowlarr.config")
            .await?
            .and_then(|v| {
                v.get("base_url")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_default();
        let live_key = config_store.get_secret_tx(tx, "prowlarr.api_key").await?;
        let has_stored_key = live_key
            .as_ref()
            .is_some_and(|s| !s.expose_secret().trim().is_empty());
        if check_prowlarr_secret_origin_binding(&prev_base_url, next_base_url, has_stored_key, false)?
            && !input.seen_prowlarr_api_key
        {
            pending_writes.insert("prowlarr.api_key".to_string(), None);
        }
    }

    Ok(())
}
