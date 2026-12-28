//! Configuration JSON backup validation and atomic transactional restore on [`SystemService`].
//!
//! Owns `restore_backup`, `restore_backup_bytes`, `restore_backup_for_actor`,
//! `restore_backup_bytes_for_actor`, and `apply_backup_snapshot`.
//! Does *not* own archive file listing/creation (`backups/archive.rs`) or staged SQLite DB swaps
//! (`backups/db_restore/`).
//! Invariants: enforces origin/TLS binding on partial backups omitting paired `*.secrets`; checks
//! canonical PG locks, live actor permissions, role existence, active-Admin usability, and
//! `forward_auth` session revocation inside `write_tx`; awaits `ConfigStore::invalidate_all()`.

use std::collections::HashSet;
use std::path::Path;

use marquee_db::entities::{roles, root_folders, sessions, settings};
use marquee_domain::UserId;
use marquee_domain::naming::MediaManagementConfig;
use secrecy::ExposeSecret;
use serde_json::Value;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

use crate::acquisition::check_prowlarr_secret_origin_binding;
use crate::config_store::ConfigStore;
use crate::error::CoreError;
use crate::jobs::JobEngine;
use crate::media_fs::{
    CONFIG_KEY_MEDIA_MANAGEMENT, ensure_recycle_bin_disjoint_from_root_async,
    is_read_only_env_locked, validate_non_root_non_system_path, validate_recycle_bin_path_async,
};
use crate::requests::CONFIG_KEY_REQUESTS_SETTINGS;
use crate::settings::{
    AuthSecrets, AuthSettings, AutomationSecrets, AutomationSettings, CONFIG_KEY_AUTH,
    CONFIG_KEY_AUTH_SECRETS, CONFIG_KEY_AUTOMATION, CONFIG_KEY_AUTOMATION_SECRETS,
    CONFIG_KEY_EMAIL, CONFIG_KEY_EMAIL_SECRETS, CONFIG_KEY_METADATA, CONFIG_KEY_METADATA_SECRETS,
    EmailSecrets, EmailSettings, IncomingMetadataSecrets, MetadataSecrets, MetadataSettings,
    check_auth_secret_origin_binding, check_automation_secret_origin_binding,
    check_email_secret_origin_binding, check_metadata_secret_origin_binding,
    ensure_active_admin_has_usable_login_tx, forward_auth_change_revokes_sessions,
    sync_automation_schedules_tx,
};
use crate::watchlist::{CONFIG_KEY_WATCHLIST_SETTINGS, JOB_PLEX_WATCHLIST_SYNC, WatchlistSettings};

use super::super::{SystemService, validate_safe_filename};
use super::settings_registry::{is_allowed_setting_key, is_secret_setting_key};
use super::validation::{validate_auth_settings_backup, validate_known_setting_json};
use super::{
    BackupRestoreSummary, BackupSnapshot, MAX_BACKUP_BYTES, MAX_BACKUP_SETTINGS,
    MAX_SETTING_KEY_LEN, SUPPORTED_BACKUP_SCHEMA_VERSION,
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
        self.apply_backup_snapshot(safe, snapshot, actor_user_id)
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
        let raw = self.read_backup_bytes(filename).await?;
        self.restore_backup_bytes_for_actor(filename, &raw, actor_user_id)
            .await
    }

    async fn apply_backup_snapshot(
        &self,
        filename: String,
        mut snapshot: BackupSnapshot,
        actor_user_id: Option<UserId>,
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

        let mut seen_keys: HashSet<String> = HashSet::with_capacity(snapshot.settings.len());
        let mut auth_role_names: Vec<String> = Vec::new();
        let mut recycle_bin_to_check: Option<String> = None;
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
                let normalized = validate_known_setting_json(key, decrypted.expose_secret())?;
                let plain_to_encrypt = normalized.as_deref().unwrap_or(decrypted.expose_secret());
                row.value_text = self.config.encrypt_setting_value(key, plain_to_encrypt)?;
            } else if let Some(normalized) = validate_known_setting_json(key, &row.value_text)? {
                row.value_text = normalized;
            }

            if key == CONFIG_KEY_MEDIA_MANAGEMENT {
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
        let rows_cell = std::sync::Arc::new(std::sync::Mutex::new(Some(snapshot.settings)));
        let config_store = self.config.clone();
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

        let forward_auth_revoked = self
            .db
            .write_tx(|tx| {
                let rows_cell = rows_cell.clone();
                let config_store = config_store.clone();
                let auth_role_names = auth_role_names.clone();
                let restored_auth_cfg = restored_auth_cfg.clone();
                let restored_email_cfg = restored_email_cfg.clone();
                let restored_meta_cfg = restored_meta_cfg.clone();
                let restored_auto_cfg = restored_auto_cfg.clone();
                let restored_prowlarr_base_url = restored_prowlarr_base_url.clone();
                let prechecked_roots = prechecked_roots.clone();
                Box::pin(async move {
                    let rows = rows_cell
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take()
                        .unwrap_or_default();

                    let mut fa_revoked = false;
                    if seen_auth {
                        let admin_role = crate::iam::anti_escalation::lock_admin_role_tx(tx).await?;
                        let _ = crate::iam::anti_escalation::lock_settings_auth_tx(tx).await?;

                        if let Some(uid) = actor_user_id {
                            let actor = crate::iam::resolve_actor_context_tx(
                                tx,
                                Some(uid),
                                None,
                                false,
                            )
                            .await?
                            .ok_or_else(|| {
                                CoreError::Forbidden("Actor account is disabled or missing".into())
                            })?;
                            if !actor.is_effective_admin
                                || !actor.permissions.contains("system.settings")
                                || !actor.permissions.contains("system.users")
                            {
                                return Err(CoreError::Forbidden(
                                    "Restoring settings.auth requires an active Admin with system.settings and system.users"
                                        .into(),
                                ));
                            }
                        }

                        if !auth_role_names.is_empty() {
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

                        if let Some(ref next_auth) = restored_auth_cfg {
                            if let Some(ref ar) = admin_role {
                                // Backup restore does not observe server env `TRUSTED_PROXIES`, so
                                // treat Forward-Auth as usable if enabled in the restored snapshot.
                                ensure_active_admin_has_usable_login_tx(tx, ar, next_auth, true)
                                    .await?;
                            }
                            let prev_auth: AuthSettings = config_store
                                .get_json_tx(tx, CONFIG_KEY_AUTH)
                                .await?
                                .unwrap_or_default();
                            if !seen_auth_secrets {
                                let mut auth_secrets: AuthSecrets = config_store
                                    .get_secret_json_tx(tx, CONFIG_KEY_AUTH_SECRETS)
                                    .await?
                                    .unwrap_or_default();
                                if check_auth_secret_origin_binding(
                                    &prev_auth,
                                    next_auth,
                                    &auth_secrets,
                                    false,
                                )? {
                                    auth_secrets.oidc_client_secret = None;
                                    config_store
                                        .upsert_secret_json_tx(
                                            tx,
                                            CONFIG_KEY_AUTH_SECRETS,
                                            &auth_secrets,
                                            1,
                                        )
                                        .await?;
                                }
                            }
                            fa_revoked =
                                forward_auth_change_revokes_sessions(&prev_auth, next_auth);
                            if fa_revoked {
                                sessions::Entity::delete_many()
                                    .filter(sessions::Column::AuthProvider.eq("forward_auth"))
                                    .exec(tx)
                                    .await?;
                            }
                        }
                    }

                    // Enforce origin/TLS-binding invariants on partial backups that update a
                    // public endpoint setting without including its paired `.secrets` entry.
                    if seen_email
                        && !seen_email_secrets
                        && let Some(ref next_email) = restored_email_cfg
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
                        if clear_all || clear_user {
                            if clear_all {
                                email_secrets.password = None;
                            }
                            email_secrets.username = None;
                            config_store
                                .upsert_secret_json_tx(
                                    tx,
                                    CONFIG_KEY_EMAIL_SECRETS,
                                    &email_secrets,
                                    1,
                                )
                                .await?;
                        }
                    }
                    if seen_meta
                        && !seen_meta_secrets
                        && let Some(ref next_meta) = restored_meta_cfg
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
                    if seen_auto
                        && !seen_auto_secrets
                        && let Some(ref next_auto) = restored_auto_cfg
                    {
                        let prev_auto: AutomationSettings = config_store
                            .get_json_tx(tx, CONFIG_KEY_AUTOMATION)
                            .await?
                            .unwrap_or_default();
                        let mut auto_secrets: AutomationSecrets = config_store
                            .get_secret_json_tx(tx, CONFIG_KEY_AUTOMATION_SECRETS)
                            .await?
                            .unwrap_or_default();
                        if check_automation_secret_origin_binding(
                            &prev_auto,
                            next_auto,
                            &auto_secrets,
                            false,
                        )? {
                            auto_secrets.cross_seed_api_key = None;
                            config_store
                                .upsert_secret_json_tx(
                                    tx,
                                    CONFIG_KEY_AUTOMATION_SECRETS,
                                    &auto_secrets,
                                    1,
                                )
                                .await?;
                        }
                    }
                    if seen_prowlarr_config
                        && !seen_prowlarr_api_key
                        && let Some(ref next_base_url) = restored_prowlarr_base_url
                    {
                        let prev_base_url = config_store
                            .get_json_tx::<Value>(tx, "prowlarr.config")
                            .await?
                            .and_then(|v| {
                                v.get("base_url").and_then(Value::as_str).map(str::to_string)
                            })
                            .unwrap_or_default();
                        let has_stored_key = config_store
                            .get_secret_tx(tx, "prowlarr.api_key")
                            .await?
                            .is_some_and(|s| !s.expose_secret().trim().is_empty());
                        if check_prowlarr_secret_origin_binding(
                            &prev_base_url,
                            next_base_url,
                            has_stored_key,
                            false,
                        )? {
                            settings::Entity::delete_by_id("prowlarr.api_key".to_string())
                                .exec(tx)
                                .await?;
                        }
                    }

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

                    for row in rows {
                        ConfigStore::upsert_raw_tx(
                            tx,
                            &row.key,
                            row.value_text,
                            row.encrypted,
                            row.schema_version,
                        )
                        .await?;
                    }

                    if let Some(ref auto_cfg) = restored_auto_cfg {
                        sync_automation_schedules_tx(tx, auto_cfg).await?;
                    }

                    Ok::<bool, CoreError>(fa_revoked)
                })
            })
            .await?;

        self.config.invalidate_all().await;
        if forward_auth_revoked && let Some(ref sessions) = self.sessions {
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
