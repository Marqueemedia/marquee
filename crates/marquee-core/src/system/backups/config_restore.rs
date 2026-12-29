//! Configuration JSON backup validation and atomic transactional restore on [`SystemService`].
//!
//! Owns `restore_backup`, `restore_backup_bytes`, `restore_backup_for_actor`,
//! `restore_backup_bytes_for_actor`, and `apply_backup_snapshot`.
//! Does *not* own archive file listing/creation (`backups/archive.rs`) or staged SQLite DB swaps
//! (`backups/db_restore/`).
//! Invariants: enforces origin/TLS binding on partial backups omitting paired `*.secrets`; checks
//! canonical PG locks, live actor permissions, role existence, active-Admin usability, and
//! `forward_auth` session revocation inside `write_tx`; awaits `ConfigStore::invalidate_all()`.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use marquee_db::entities::{roles, root_folders, settings};
use marquee_domain::UserId;
use marquee_domain::naming::MediaManagementConfig;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use secrecy::ExposeSecret;
use serde_json::Value;

use crate::config_store::ConfigStore;
use crate::error::CoreError;
use crate::jobs::JobEngine;
use crate::media_fs::{
    CONFIG_KEY_MEDIA_MANAGEMENT, ensure_recycle_bin_disjoint_from_root_async,
    is_read_only_env_locked, validate_non_root_non_system_path, validate_recycle_bin_path_async,
};
use crate::requests::CONFIG_KEY_REQUESTS_SETTINGS;
use crate::settings::{
    AuthSettings, AutomationSettings, CONFIG_KEY_AUTH, CONFIG_KEY_AUTH_SECRETS,
    CONFIG_KEY_AUTOMATION, CONFIG_KEY_AUTOMATION_SECRETS, CONFIG_KEY_EMAIL,
    CONFIG_KEY_EMAIL_SECRETS, CONFIG_KEY_GENERAL, CONFIG_KEY_METADATA, CONFIG_KEY_METADATA_SECRETS,
    EmailSettings, GeneralSettings, MetadataSettings, ensure_active_admin_has_usable_login_tx,
    reconcile_auth_settings_change_tx, sync_automation_schedules_tx,
};
use crate::watchlist::{CONFIG_KEY_WATCHLIST_SETTINGS, JOB_PLEX_WATCHLIST_SYNC, WatchlistSettings};

use super::super::{SystemService, validate_safe_filename};
use super::secret_binding::{BackupOriginCheckInput, enforce_backup_secret_origin_bindings_tx};
use super::settings_registry::{is_allowed_setting_key, is_secret_setting_key};
use super::validation::{validate_auth_settings_backup, validate_known_setting_json};
use super::{
    BackupRestoreSummary, BackupSnapshot, MAX_BACKUP_BYTES, MAX_BACKUP_SETTINGS,
    MAX_SETTING_KEY_LEN, SUPPORTED_BACKUP_SCHEMA_VERSION, verify_snapshot_integrity_mac,
};

impl SystemService {
    pub async fn restore_backup_bytes(
        &self,
        filename: &str,
        raw: &[u8],
    ) -> Result<BackupRestoreSummary, CoreError> {
        self.restore_backup_bytes_for_actor(filename, raw, None).await
    }

    pub async fn restore_backup_bytes_for_actor(
        &self,
        filename: &str,
        raw: &[u8],
        actor_user_id: Option<UserId>,
    ) -> Result<BackupRestoreSummary, CoreError> {
        self.restore_backup_bytes_for_actor_with_proxy(filename, raw, actor_user_id, false)
            .await
    }

    pub async fn restore_backup_bytes_for_actor_with_proxy(
        &self,
        filename: &str,
        raw: &[u8],
        actor_user_id: Option<UserId>,
        env_trusted_proxies_configured: bool,
    ) -> Result<BackupRestoreSummary, CoreError> {
        let safe = validate_safe_filename(filename)?;
        if raw.len() as u64 > MAX_BACKUP_BYTES {
            return Err(CoreError::validation(
                format!("Backup exceeds maximum allowed size ({MAX_BACKUP_BYTES} bytes)"),
                Some("content"),
            ));
        }
        let snapshot: BackupSnapshot = serde_json::from_slice(raw).map_err(|e| {
            CoreError::validation(format!("Invalid backup JSON: {e}"), Some("content"))
        })?;
        self.apply_backup_snapshot(
            safe,
            snapshot,
            actor_user_id,
            env_trusted_proxies_configured,
        )
        .await
    }

    pub async fn restore_backup(&self, filename: &str) -> Result<BackupRestoreSummary, CoreError> {
        self.restore_backup_for_actor(filename, None).await
    }

    pub async fn restore_backup_for_actor(
        &self,
        filename: &str,
        actor_user_id: Option<UserId>,
    ) -> Result<BackupRestoreSummary, CoreError> {
        self.restore_backup_for_actor_with_proxy(filename, actor_user_id, false)
            .await
    }

    pub async fn restore_backup_for_actor_with_proxy(
        &self,
        filename: &str,
        actor_user_id: Option<UserId>,
        env_trusted_proxies_configured: bool,
    ) -> Result<BackupRestoreSummary, CoreError> {
        let raw = self.read_backup_bytes(filename).await?;
        self.restore_backup_bytes_for_actor_with_proxy(
            filename,
            &raw,
            actor_user_id,
            env_trusted_proxies_configured,
        )
        .await
    }

    async fn apply_backup_snapshot(
        &self,
        filename: String,
        mut snapshot: BackupSnapshot,
        actor_user_id: Option<UserId>,
        env_trusted_proxies_configured: bool,
    ) -> Result<BackupRestoreSummary, CoreError> {
        if snapshot.schema_version != SUPPORTED_BACKUP_SCHEMA_VERSION {
            return Err(CoreError::validation(
                format!(
                    "Unsupported backup schema_version {} (expected {SUPPORTED_BACKUP_SCHEMA_VERSION})",
                    snapshot.schema_version
                ),
                Some("content"),
            ));
        }
        if snapshot.settings.len() > MAX_BACKUP_SETTINGS {
            return Err(CoreError::validation(
                format!(
                    "Backup contains {} settings, exceeding the maximum allowed ({MAX_BACKUP_SETTINGS})",
                    snapshot.settings.len()
                ),
                Some("content"),
            ));
        }

        // Verify snapshot integrity MAC BEFORE normalizing/re-encrypting rows so tampered or
        // unsigned backups cannot bypass origin/TLS binding by replaying live AEAD ciphertexts.
        let mac_verified = verify_snapshot_integrity_mac(self.config.secret_key(), &snapshot);
        if snapshot.integrity_mac.is_some() && !mac_verified {
            return Err(CoreError::validation(
                "Backup snapshot integrity MAC is invalid",
                Some("content"),
            ));
        }

        let mut seen_keys: HashSet<String> = HashSet::with_capacity(snapshot.settings.len());
        let mut auth_role_names: Vec<String> = Vec::new();
        let mut recycle_bin_to_check: Option<String> = None;
        let mut restored_general_cfg: Option<GeneralSettings> = None;
        let mut restored_auth_cfg: Option<AuthSettings> = None;
        let mut restored_email_cfg: Option<EmailSettings> = None;
        let mut restored_meta_cfg: Option<MetadataSettings> = None;
        let mut restored_auto_cfg: Option<AutomationSettings> = None;
        let mut restored_prowlarr_base_url: Option<String> = None;

        for row in &mut snapshot.settings {
            let key = row.key.trim();
            if key.is_empty()
                || key.len() > MAX_SETTING_KEY_LEN
                || key != row.key
                || key.chars().any(char::is_control)
            {
                return Err(CoreError::validation(
                    format!("Backup contains an invalid setting key '{}'", row.key),
                    Some("content"),
                ));
            }
            if !is_allowed_setting_key(key) {
                return Err(CoreError::validation(
                    format!("Backup contains unsupported setting key '{key}'"),
                    Some("content"),
                ));
            }
            if !seen_keys.insert(key.to_string()) {
                return Err(CoreError::validation(
                    format!("Backup contains duplicate setting key '{key}'"),
                    Some("content"),
                ));
            }
            if row.schema_version < 1 {
                return Err(CoreError::validation(
                    format!("Backup setting '{key}' has invalid schema_version"),
                    Some("content"),
                ));
            }
            let requires_encryption = is_secret_setting_key(key);
            if requires_encryption && !row.encrypted {
                return Err(CoreError::validation(
                    format!(
                        "Secret setting '{key}' in backup must be encrypted; refusing plaintext overwrite"
                    ),
                    Some("content"),
                ));
            }
            if requires_encryption && !mac_verified {
                return Err(CoreError::validation(
                    format!(
                        "Encrypted setting '{key}' requires a valid backup integrity MAC; restore a signed backup or omit encrypted secret rows and re-enter credentials"
                    ),
                    Some("content"),
                ));
            }
            if !requires_encryption && row.encrypted {
                return Err(CoreError::validation(
                    format!("Non-secret setting '{key}' in backup must not be marked encrypted"),
                    Some("content"),
                ));
            }
            if row.encrypted {
                let decrypted = self
                    .config
                    .decrypt_setting_value(key, &row.value_text)
                    .map_err(|_| {
                        CoreError::validation(
                            format!(
                                "Encrypted setting '{key}' in backup cannot be decrypted with the current SECRET_KEY"
                            ),
                            Some("filename"),
                        )
                    })?;
                let decrypted_val = decrypted.expose_secret().to_string();
                let key_owned = key.to_string();
                let normalized = tokio::task::spawn_blocking(move || {
                    validate_known_setting_json(&key_owned, &decrypted_val)
                })
                .await
                .map_err(|e| {
                    CoreError::Internal(anyhow::anyhow!("setting validation panicked: {e}"))
                })??;
                let plain_to_encrypt = normalized.as_deref().unwrap_or(decrypted.expose_secret());
                row.value_text = self.config.encrypt_setting_value(key, plain_to_encrypt)?;
            } else {
                let key_owned = key.to_string();
                let val_owned = row.value_text.clone();
                let normalized = tokio::task::spawn_blocking(move || {
                    validate_known_setting_json(&key_owned, &val_owned)
                })
                .await
                .map_err(|e| {
                    CoreError::Internal(anyhow::anyhow!("setting validation panicked: {e}"))
                })??;
                if let Some(normalized) = normalized {
                    row.value_text = normalized;
                }
            }

            if key == CONFIG_KEY_GENERAL {
                restored_general_cfg = serde_json::from_str(&row.value_text).ok();
            } else if key == CONFIG_KEY_MEDIA_MANAGEMENT {
                let mut mm: MediaManagementConfig =
                    serde_json::from_str(&row.value_text).map_err(|e| {
                        CoreError::validation(
                            format!("Backup contains invalid JSON for setting '{key}': {e}"),
                            Some("content"),
                        )
                    })?;
                if let Some(ref bin) = mm.recycle_bin_path
                    && !bin.trim().is_empty()
                {
                    recycle_bin_to_check = Some(bin.trim().to_string());
                }
                if is_read_only_env_locked() && !mm.read_only_mode {
                    mm.read_only_mode = true;
                    row.value_text = serde_json::to_string(&mm).map_err(|e| {
                        CoreError::Internal(anyhow::anyhow!(
                            "Failed re-serializing env-locked media_management setting: {e}"
                        ))
                    })?;
                }
            } else if key == CONFIG_KEY_AUTH {
                let mut auth_cfg: AuthSettings =
                    serde_json::from_str(&row.value_text).map_err(|e| {
                        CoreError::validation(
                            format!("Backup contains invalid JSON for setting '{key}': {e}"),
                            Some("content"),
                        )
                    })?;
                auth_role_names = validate_auth_settings_backup(&mut auth_cfg)?;
                restored_auth_cfg = Some(auth_cfg);
            } else if key == CONFIG_KEY_EMAIL {
                restored_email_cfg = serde_json::from_str(&row.value_text).ok();
            } else if key == CONFIG_KEY_METADATA {
                restored_meta_cfg = serde_json::from_str(&row.value_text).ok();
            } else if key == CONFIG_KEY_AUTOMATION {
                restored_auto_cfg = serde_json::from_str(&row.value_text).ok();
            } else if key == "prowlarr.config" {
                restored_prowlarr_base_url = serde_json::from_str::<Value>(&row.value_text)
                    .ok()
                    .and_then(|v| v.get("base_url").and_then(Value::as_str).map(str::to_string));
            }
        }

        let mut prechecked_roots: Vec<String> = Vec::new();
        if let Some(ref bin) = recycle_bin_to_check {
            let bin_path = Path::new(bin);
            validate_recycle_bin_path_async(bin_path).await?;
            let bin_for_check = bin.clone();
            let dd = self.data_dir.clone();
            tokio::task::spawn_blocking(move || {
                validate_non_root_non_system_path(&bin_for_check, Some(&dd), "recycle_bin_path")
            })
            .await
            .map_err(|e| {
                CoreError::Internal(anyhow::anyhow!("recycle_bin data_dir check panicked: {e}"))
            })??;
            let all_roots = root_folders::Entity::find()
                .all(self.db.read().conn())
                .await?;
            for rf in &all_roots {
                ensure_recycle_bin_disjoint_from_root_async(
                    bin_path,
                    Path::new(&rf.path),
                    "recycle_bin_path",
                )
                .await?;
                prechecked_roots.push(rf.path.clone());
            }
            prechecked_roots.sort();
        }

        let count = snapshot.settings.len();
        let snapshot_rows = snapshot.settings;
        let config_store = self.config.clone();
        let seen_general = seen_keys.contains(CONFIG_KEY_GENERAL);
        let seen_auth = seen_keys.contains(CONFIG_KEY_AUTH);
        let seen_auth_secrets = seen_keys.contains(CONFIG_KEY_AUTH_SECRETS);
        let seen_email = seen_keys.contains(CONFIG_KEY_EMAIL);
        let seen_email_secrets = seen_keys.contains(CONFIG_KEY_EMAIL_SECRETS);
        let seen_meta = seen_keys.contains(CONFIG_KEY_METADATA);
        let seen_meta_secrets = seen_keys.contains(CONFIG_KEY_METADATA_SECRETS);
        let seen_auto = seen_keys.contains(CONFIG_KEY_AUTOMATION);
        let seen_auto_secrets = seen_keys.contains(CONFIG_KEY_AUTOMATION_SECRETS);
        let seen_prowlarr_config = seen_keys.contains("prowlarr.config");
        let seen_prowlarr_api_key = seen_keys.contains("prowlarr.api_key");
        let has_recycle_bin = recycle_bin_to_check.is_some();

        // Collect every `setting:<key>` advisory lock key up front (all snapshot rows + paired
        // secret keys + auth/general for lockout checks) so one sorted `acquire_tx_advisory_locks`
        // call serializes cleanly against all domain settings writers and concurrent restores.
        let mut lock_keys_set: HashSet<String> = HashSet::with_capacity(seen_keys.len() + 8);
        for key in &seen_keys {
            lock_keys_set.insert(format!("setting:{key}"));
        }
        if seen_auth || seen_general {
            lock_keys_set.insert(format!("setting:{CONFIG_KEY_AUTH}"));
            lock_keys_set.insert(format!("setting:{CONFIG_KEY_GENERAL}"));
        }
        if seen_auth {
            lock_keys_set.insert(format!("setting:{CONFIG_KEY_AUTH_SECRETS}"));
        }
        if seen_email {
            lock_keys_set.insert(format!("setting:{CONFIG_KEY_EMAIL_SECRETS}"));
        }
        if seen_meta {
            lock_keys_set.insert(format!("setting:{CONFIG_KEY_METADATA_SECRETS}"));
        }
        if seen_auto {
            lock_keys_set.insert(format!("setting:{CONFIG_KEY_AUTOMATION_SECRETS}"));
        }
        if seen_prowlarr_config {
            lock_keys_set.insert("setting:prowlarr.api_key".to_string());
        }
        let all_lock_keys: Vec<String> = lock_keys_set.into_iter().collect();

        let iam_hooks = self.iam_lifecycle_hooks.clone();
        let sessions_revoked = self
            .db
            .write_tx_retry(|tx| {
                let rows = snapshot_rows.clone();
                let all_lock_keys = all_lock_keys.clone();
                let config_store = config_store.clone();
                let auth_role_names = auth_role_names.clone();
                let restored_general_cfg = restored_general_cfg.clone();
                let restored_auth_cfg = restored_auth_cfg.clone();
                let restored_email_cfg = restored_email_cfg.clone();
                let restored_meta_cfg = restored_meta_cfg.clone();
                let restored_auto_cfg = restored_auto_cfg.clone();
                let restored_prowlarr_base_url = restored_prowlarr_base_url.clone();
                let prechecked_roots = prechecked_roots.clone();
                let iam_hooks = iam_hooks.clone();
                Box::pin(async move {
                    // Canonical PG lock order: Admin role -> settings(auth) -> single sorted batch
                    // of all `setting:*` advisory locks BEFORE any settings reads or writes.
                    let admin_role = if actor_user_id.is_some() || seen_auth || seen_general {
                        crate::iam::anti_escalation::lock_admin_role_tx(tx).await?
                    } else {
                        None
                    };
                    if seen_auth || seen_general {
                        let _ = crate::iam::anti_escalation::lock_settings_auth_tx(tx).await?;
                    }
                    let lock_refs: Vec<&str> = all_lock_keys.iter().map(String::as_str).collect();
                    marquee_db::acquire_tx_advisory_locks(tx, &lock_refs).await?;

                    // Always enforce live-DB Admin authorization inside `write_tx` whenever an
                    // actor is provided — even when `settings.auth` is omitted from the backup.
                    if let Some(uid) = actor_user_id {
                        let actor =
                            crate::iam::resolve_actor_context_tx(tx, Some(uid), None, false)
                                .await?
                                .ok_or_else(|| {
                                    CoreError::Forbidden(
                                        "Actor account is disabled or missing".into(),
                                    )
                                })?;
                        if !actor.is_effective_admin
                            || !actor.permissions.contains("system.settings")
                            || !actor.permissions.contains("system.users")
                        {
                            return Err(CoreError::Forbidden(
                                "Restoring configuration backups requires an active Admin with system.settings and system.users"
                                    .into(),
                            ));
                        }
                    }

                    // Coalesce all pending row upserts/deletes by `settings.key` ASC (matching
                    // `key_rotation.rs`) so writes never invert row locks.
                    let mut pending_writes: BTreeMap<String, Option<(String, bool, i32)>> =
                        BTreeMap::new();
                    for row in rows {
                        pending_writes.insert(
                            row.key,
                            Some((row.value_text, row.encrypted, row.schema_version)),
                        );
                    }

                    let mut fa_revoked = false;
                    if seen_auth && !auth_role_names.is_empty() {
                        let unique_roles: Vec<String> = auth_role_names
                            .iter()
                            .cloned()
                            .collect::<HashSet<_>>()
                            .into_iter()
                            .collect();
                        let found_roles: HashSet<String> = roles::Entity::find()
                            .filter(roles::Column::Name.is_in(unique_roles))
                            .all(tx)
                            .await?
                            .into_iter()
                            .map(|r| r.name)
                            .collect();
                        for role_name in &auth_role_names {
                            if !found_roles.contains(role_name) {
                                return Err(CoreError::validation(
                                    format!(
                                        "Backup settings.auth references unknown role '{role_name}'"
                                    ),
                                    Some("content"),
                                ));
                            }
                        }
                    }

                    let mut effective_tpc = env_trusted_proxies_configured;
                    // Enforce active-Admin usability (including Forward-Auth + trusted_proxies)
                    // whenever either `settings.auth` OR `settings.general` is restored.
                    if seen_auth || seen_general {
                        let effective_general = match restored_general_cfg {
                            Some(ref next) => next.clone(),
                            None => config_store
                                .get_json_tx(tx, CONFIG_KEY_GENERAL)
                                .await?
                                .unwrap_or_default(),
                        };
                        effective_tpc = env_trusted_proxies_configured
                            || effective_general
                                .trusted_proxies
                                .iter()
                                .any(|s| !s.trim().is_empty());
                        if let Some(ref ar) = admin_role {
                            let effective_auth = match restored_auth_cfg {
                                Some(ref next) => next.clone(),
                                None => config_store
                                    .get_json_tx(tx, CONFIG_KEY_AUTH)
                                    .await?
                                    .unwrap_or_default(),
                            };
                            ensure_active_admin_has_usable_login_tx(
                                tx,
                                ar,
                                &effective_auth,
                                effective_tpc,
                            )
                            .await?;
                        }
                    }

                    let prev_auth_for_check = if restored_auth_cfg.is_some() {
                        Some(
                            config_store
                                .get_json_tx::<AuthSettings>(tx, CONFIG_KEY_AUTH)
                                .await?
                                .unwrap_or_default(),
                        )
                    } else {
                        None
                    };
                    if let (Some(prev_auth), Some(next_auth)) =
                        (prev_auth_for_check.as_ref(), restored_auth_cfg.as_ref())
                    {
                        fa_revoked = reconcile_auth_settings_change_tx(
                            tx,
                            admin_role.as_ref(),
                            prev_auth,
                            next_auth,
                            effective_tpc,
                            &iam_hooks,
                        )
                        .await?;
                    }

                    enforce_backup_secret_origin_bindings_tx(
                        tx,
                        &config_store,
                        BackupOriginCheckInput {
                            mac_verified,
                            seen_auth_secrets,
                            seen_email,
                            seen_email_secrets,
                            seen_meta,
                            seen_meta_secrets,
                            seen_auto,
                            seen_auto_secrets,
                            seen_prowlarr_config,
                            seen_prowlarr_api_key,
                            prev_auth: prev_auth_for_check.as_ref(),
                            next_auth: restored_auth_cfg.as_ref(),
                            next_email: restored_email_cfg.as_ref(),
                            next_meta: restored_meta_cfg.as_ref(),
                            next_auto: restored_auto_cfg.as_ref(),
                            next_prowlarr_base_url: restored_prowlarr_base_url.as_deref(),
                        },
                        &mut pending_writes,
                    )
                    .await?;

                    if has_recycle_bin {
                        let mut live_roots: Vec<String> = root_folders::Entity::find()
                            .all(tx)
                            .await?
                            .into_iter()
                            .map(|rf| rf.path)
                            .collect();
                        live_roots.sort();
                        if live_roots != prechecked_roots {
                            return Err(CoreError::Conflict(
                                "Library root folders changed during backup restore; retry restore".into(),
                            ));
                        }
                    }

                    for (key, op) in pending_writes {
                        match op {
                            Some((value_text, encrypted, schema_version)) => {
                                ConfigStore::upsert_raw_unlocked_tx(
                                    tx,
                                    &key,
                                    value_text,
                                    encrypted,
                                    schema_version,
                                )
                                .await?;
                            }
                            None => {
                                settings::Entity::delete_by_id(key).exec(tx).await?;
                            }
                        }
                    }

                    if let Some(ref auto_cfg) = restored_auto_cfg {
                        sync_automation_schedules_tx(tx, auto_cfg).await?;
                    }

                    Ok::<bool, CoreError>(fa_revoked)
                })
            })
            .await?;

        self.config.invalidate_all().await;
        if sessions_revoked && let Some(ref sessions) = self.sessions {
            sessions.invalidate_all().await;
        }

        if seen_keys.contains(CONFIG_KEY_WATCHLIST_SETTINGS) {
            let restored_wl: WatchlistSettings = self
                .config
                .get_json(CONFIG_KEY_WATCHLIST_SETTINGS)
                .await?
                .map(|(_, v)| v)
                .unwrap_or_default();
            JobEngine::sync_schedule_db(
                &self.db,
                JOB_PLEX_WATCHLIST_SYNC,
                restored_wl.plex_watchlist_sync_enabled,
                restored_wl.plex_watchlist_sync_interval_secs,
            )
            .await?;
        } else if seen_keys.contains(CONFIG_KEY_REQUESTS_SETTINGS)
            && let Some(raw_req) = self.config.get_raw(CONFIG_KEY_REQUESTS_SETTINGS).await?
            && let Ok(val) = serde_json::from_str::<Value>(&raw_req)
            && (val.get("plex_watchlist_sync_enabled").is_some()
                || val.get("plex_watchlist_sync_interval_secs").is_some())
        {
            let migrated = WatchlistSettings {
                plex_watchlist_sync_enabled: val
                    .get("plex_watchlist_sync_enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                plex_watchlist_sync_interval_secs: val
                    .get("plex_watchlist_sync_interval_secs")
                    .and_then(Value::as_i64)
                    .unwrap_or(1800)
                    .clamp(300, 86_400) as i32,
            };
            self.config
                .set_json(CONFIG_KEY_WATCHLIST_SETTINGS, &migrated, 1)
                .await?;
            JobEngine::sync_schedule_db(
                &self.db,
                JOB_PLEX_WATCHLIST_SYNC,
                migrated.plex_watchlist_sync_enabled,
                migrated.plex_watchlist_sync_interval_secs,
            )
            .await?;
        }

        tracing::info!(
            filename = %filename,
            settings_restored = count,
            "restored configuration backup"
        );

        Ok(BackupRestoreSummary {
            filename,
            settings_restored: count,
        })
    }
}
