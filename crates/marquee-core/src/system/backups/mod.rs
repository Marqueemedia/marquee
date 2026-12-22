//! Configuration backup/restore, SQLite `VACUUM INTO` snapshots, and `ConfigBackupJobHandler`.
//!
//! Owns `SystemService::{list_backups, create_backup, create_database_backup, delete_backup,
//! read_backup_bytes, restore_backup, restore_backup_bytes}` and re-exports the declarative
//! settings registry (`settings_registry`) and offline key rotation (`key_rotation`).
//! Does *not* own individual settings domain services (`settings/`, `requests/`, `watchlist/`).

mod key_rotation;
mod settings_registry;
mod validation;

use std::collections::HashSet;
use std::path::Path;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, Set, sea_query::OnConflict};
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use marquee_db::entities::{roles, root_folders, settings};
use marquee_domain::naming::MediaManagementConfig;

use crate::error::CoreError;
use crate::jobs::{JobContext, JobEngine, JobHandler};
use crate::media_fs::{
    CONFIG_KEY_MEDIA_MANAGEMENT, ensure_recycle_bin_disjoint_from_root_async,
    is_read_only_env_locked, validate_non_root_non_system_path, validate_recycle_bin_path_async,
};
use crate::requests::CONFIG_KEY_REQUESTS_SETTINGS;
use crate::settings::{AuthSettings, CONFIG_KEY_AUTH, CONFIG_KEY_AUTOMATION};
use crate::watchlist::{CONFIG_KEY_WATCHLIST_SETTINGS, JOB_PLEX_WATCHLIST_SYNC, WatchlistSettings};

use super::{
    SystemService, read_confined_file_bounded, remove_confined_regular_file,
    validate_safe_filename,
};

pub use self::key_rotation::{KeyRotationSummary, rotate_database_secret_key};
pub use self::settings_registry::{
    BackupPolicy, SettingDescriptor, find_setting_descriptor, setting_descriptors,
};
use self::settings_registry::{is_allowed_setting_key, is_secret_setting_key};
use self::validation::{validate_auth_settings_backup, validate_known_setting_json};

pub const JOB_CONFIG_BACKUP: &str = "config_backup";
const MAX_BACKUP_BYTES: u64 = 16 * 1024 * 1024;
const SUPPORTED_BACKUP_SCHEMA_VERSION: i32 = 1;
const MAX_SETTING_KEY_LEN: usize = 128;
const MAX_BACKUP_SETTINGS: usize = 64;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupEntryView {
    pub filename: String,
    pub size_bytes: u64,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BackupSnapshot {
    schema_version: i32,
    created_at: DateTime<Utc>,
    marquee_version: String,
    settings: Vec<BackupSettingRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BackupSettingRow {
    key: String,
    schema_version: i32,
    value_text: String,
    encrypted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupRestoreSummary {
    pub filename: String,
    pub settings_restored: usize,
}


impl SystemService {
    pub async fn list_backups(&self) -> Result<Vec<BackupEntryView>, CoreError> {
        let dir = self.backup_dir.clone();
        tokio::task::spawn_blocking(move || {
            if !dir.exists() {
                return Ok::<Vec<BackupEntryView>, CoreError>(Vec::new());
            }
            let mut out = Vec::new();
            for entry in std::fs::read_dir(&dir)
                .map_err(|e| {
                    CoreError::Internal(anyhow::anyhow!("Failed reading backup dir: {e}"))
                })?
                .flatten()
            {
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                if !ft.is_file() || ft.is_symlink() {
                    continue;
                }
                let path = entry.path();
                let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if !fname.ends_with(".json") || fname.starts_with('.') {
                    continue;
                }
                if let Ok(meta) = entry.metadata() {
                    let created_at = meta
                        .modified()
                        .ok()
                        .map(DateTime::<Utc>::from)
                        .unwrap_or_else(Utc::now);
                    out.push(BackupEntryView {
                        filename: fname.to_string(),
                        size_bytes: meta.len(),
                        created_at,
                    });
                }
            }
            out.sort_by(|a, b| {
                b.created_at
                    .cmp(&a.created_at)
                    .then_with(|| b.filename.cmp(&a.filename))
            });
            Ok(out)
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("list_backups join failed: {e}")))?
    }

    pub async fn create_backup(
        &self,
        label: Option<&str>,
    ) -> Result<BackupEntryView, CoreError> {
        let setting_rows = settings::Entity::find()
            .all(self.db.read().conn())
            .await?;
        let now = Utc::now();
        let snapshot = BackupSnapshot {
            schema_version: SUPPORTED_BACKUP_SCHEMA_VERSION,
            created_at: now,
            marquee_version: env!("CARGO_PKG_VERSION").to_string(),
            settings: setting_rows
                .into_iter()
                .filter(|r| {
                    find_setting_descriptor(&r.key)
                        .is_none_or(|d| d.backup_policy == BackupPolicy::Include)
                })
                .map(|r| BackupSettingRow {
                    key: r.key,
                    schema_version: r.schema_version,
                    value_text: r.value_text,
                    encrypted: r.encrypted,
                })
                .collect(),
        };
        let bytes = serde_json::to_vec_pretty(&snapshot)
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Failed serializing backup: {e}")))?;

        let suffix = label
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| {
                s.chars()
                    .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                    .take(40)
                    .collect::<String>()
            })
            .filter(|s| !s.is_empty())
            .map(|s| format!("-{s}"))
            .unwrap_or_default();
        let unique_tag = &Uuid::new_v4().simple().to_string()[..6];
        let filename = format!(
            "marquee-backup-{}{suffix}-{unique_tag}.json",
            now.format("%Y%m%d-%H%M%S")
        );
        let dir = self.backup_dir.clone();
        let fname_clone = filename.clone();

        let size_bytes = tokio::task::spawn_blocking(move || {
            std::fs::create_dir_all(&dir).map_err(|e| {
                CoreError::Internal(anyhow::anyhow!("Failed creating backup dir: {e}"))
            })?;
            let final_path = dir.join(&fname_clone);
            // `tempfile::Builder` creates the staging file with `0600` permissions on Unix and
            // unlinks it automatically on drop if writing, syncing, or renaming fails.
            let mut tmp = tempfile::Builder::new()
                .prefix(&format!(".{fname_clone}."))
                .suffix(".tmp")
                .tempfile_in(&dir)
                .map_err(|e| {
                    CoreError::Internal(anyhow::anyhow!("Failed creating backup file: {e}"))
                })?;
            use std::io::Write;
            tmp.as_file_mut()
                .write_all(&bytes)
                .and_then(|()| tmp.as_file_mut().sync_all())
                .map_err(|e| {
                    CoreError::Internal(anyhow::anyhow!("Failed writing backup file: {e}"))
                })?;
            let tmp_path = tmp.into_temp_path();
            crate::media_fs::rename_noreplace(tmp_path.as_ref(), &final_path).map_err(|e| {
                CoreError::Internal(anyhow::anyhow!("Failed finalizing backup file: {e}"))
            })?;
            // Rename succeeded; disarm TempPath so drop does not attempt to unlink the moved path.
            let _ = tmp_path.keep();
            let _ = crate::media_fs::sync_parent_dir(&final_path);
            Ok::<u64, CoreError>(bytes.len() as u64)
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("create_backup join failed: {e}")))??;

        tracing::info!(
            filename = %filename,
            size_bytes,
            "created configuration backup"
        );

        Ok(BackupEntryView {
            filename,
            size_bytes,
            created_at: now,
        })
    }

    /// Creates an online, crash-safe full SQLite database snapshot in `backup_dir` using
    /// `VACUUM INTO`, tightened to `0600`, synced, atomically renamed (`RENAME_NOREPLACE`),
    /// and parent-directory `fsync`'d.
    pub async fn create_database_backup(
        &self,
        label: Option<&str>,
    ) -> Result<BackupEntryView, CoreError> {
        if self.db.engine() != marquee_db::DbEngine::Sqlite {
            return Err(CoreError::validation(
                "Online SQLite database snapshots are only available on SQLite backends; use pg_dump for PostgreSQL",
                None::<&str>,
            ));
        }

        let now = Utc::now();
        let suffix = label
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| {
                s.chars()
                    .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                    .take(40)
                    .collect::<String>()
            })
            .filter(|s| !s.is_empty())
            .map(|s| format!("-{s}"))
            .unwrap_or_default();
        let unique_tag = &Uuid::new_v4().simple().to_string()[..6];
        let filename = format!(
            "marquee-db-{}{suffix}-{unique_tag}.sqlite",
            now.format("%Y%m%d-%H%M%S")
        );
        let dir = self.backup_dir.clone();
        let dir_for_mkdir = dir.clone();
        tokio::task::spawn_blocking(move || {
            std::fs::create_dir_all(&dir_for_mkdir).map_err(|e| {
                CoreError::Internal(anyhow::anyhow!("Failed creating backup dir: {e}"))
            })?;
            // Tighten backup_dir to 0700 before SQLite writes the snapshot so no other local
            // user can read the temporary database file during VACUUM INTO.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(
                    &dir_for_mkdir,
                    std::fs::Permissions::from_mode(0o700),
                );
            }
            Ok::<(), CoreError>(())
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("create_database_backup join failed: {e}")))??;

        let tmp_path = dir.join(format!(".{filename}.{}.tmp", Uuid::new_v4().simple()));
        let final_path = dir.join(&filename);

        if let Err(err) = self.db.vacuum_into_sqlite(&tmp_path).await {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err(CoreError::Internal(err));
        }

        let tmp_for_finalize = tmp_path.clone();
        let final_for_finalize = final_path.clone();
        let size_bytes = tokio::task::spawn_blocking(move || {
            let finalize = (|| -> Result<u64, CoreError> {
                let file = crate::media_fs::open_regular_file_nofollow(&tmp_for_finalize).map_err(
                    |e| {
                        CoreError::Internal(anyhow::anyhow!(
                            "Failed opening SQLite snapshot temp file: {e}"
                        ))
                    },
                )?;
                #[cfg(unix)]
                {
                    let _ = rustix::fs::fchmod(
                        &file,
                        rustix::fs::Mode::from_bits_truncate(0o600),
                    );
                }
                let len = file
                    .metadata()
                    .map_err(|e| {
                        CoreError::Internal(anyhow::anyhow!(
                            "Failed reading SQLite snapshot metadata: {e}"
                        ))
                    })?
                    .len();
                file.sync_all().map_err(|e| {
                    CoreError::Internal(anyhow::anyhow!(
                        "Failed syncing SQLite snapshot file: {e}"
                    ))
                })?;
                drop(file);
                crate::media_fs::rename_noreplace(&tmp_for_finalize, &final_for_finalize)
                    .map_err(|e| {
                        CoreError::Internal(anyhow::anyhow!(
                            "Failed finalizing SQLite snapshot file: {e}"
                        ))
                    })?;
                let _ = crate::media_fs::sync_parent_dir(&final_for_finalize);
                Ok(len)
            })();
            if finalize.is_err() {
                let _ = std::fs::remove_file(&tmp_for_finalize);
            }
            finalize
        })
        .await
        .map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "create_database_backup finalize join failed: {e}"
            ))
        })??;

        tracing::info!(
            filename = %filename,
            size_bytes,
            "created online SQLite database snapshot"
        );

        Ok(BackupEntryView {
            filename,
            size_bytes,
            created_at: now,
        })
    }

    pub async fn delete_backup(&self, filename: &str) -> Result<(), CoreError> {
        let safe = validate_safe_filename(filename)?;
        if !safe.ends_with(".json") {
            return Err(CoreError::validation(
                "Backup filename must end with .json",
                Some("filename"),
            ));
        }
        let dir = self.backup_dir.clone();
        let safe_for_log = safe.clone();
        tokio::task::spawn_blocking(move || {
            remove_confined_regular_file(&dir, &safe, "Backup")
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("delete_backup join failed: {e}")))??;
        tracing::info!(filename = %safe_for_log, "deleted configuration backup");
        Ok(())
    }

    pub async fn read_backup_bytes(&self, filename: &str) -> Result<Vec<u8>, CoreError> {
        let safe = validate_safe_filename(filename)?;
        if !safe.ends_with(".json") {
            return Err(CoreError::validation(
                "Backup filename must end with .json",
                Some("filename"),
            ));
        }
        let dir = self.backup_dir.clone();
        tokio::task::spawn_blocking(move || {
            read_confined_file_bounded(&dir, &safe, MAX_BACKUP_BYTES, "Backup")
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("read_backup_bytes join failed: {e}")))?
    }

    pub async fn restore_backup_bytes(
        &self,
        filename: &str,
        raw: &[u8],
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
        self.apply_backup_snapshot(safe, snapshot).await
    }

    async fn apply_backup_snapshot(
        &self,
        filename: String,
        mut snapshot: BackupSnapshot,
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
                    format!(
                        "Non-secret setting '{key}' in backup must not be marked encrypted"
                    ),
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
                validate_known_setting_json(key, decrypted.expose_secret())?;
            } else {
                validate_known_setting_json(key, &row.value_text)?;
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
                let auth_cfg: AuthSettings =
                    serde_json::from_str(&row.value_text).map_err(|e| {
                        CoreError::validation(
                            format!("Backup contains invalid JSON for setting '{key}': {e}"),
                            Some("content"),
                        )
                    })?;
                auth_role_names = validate_auth_settings_backup(&auth_cfg)?;
            }
        }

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
                .all(self.db.read().conn())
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

        let now = Utc::now().fixed_offset();
        let count = snapshot.settings.len();
        self.db
            .write_tx(|tx| {
                let rows = snapshot.settings.clone();
                Box::pin(async move {
                    for row in rows {
                        let model = settings::ActiveModel {
                            key: Set(row.key),
                            schema_version: Set(row.schema_version),
                            value_text: Set(row.value_text),
                            encrypted: Set(row.encrypted),
                            updated_at: Set(now),
                        };
                        settings::Entity::insert(model)
                            .on_conflict(
                                OnConflict::column(settings::Column::Key)
                                    .update_columns([
                                        settings::Column::SchemaVersion,
                                        settings::Column::ValueText,
                                        settings::Column::Encrypted,
                                        settings::Column::UpdatedAt,
                                    ])
                                    .to_owned(),
                            )
                            .exec_without_returning(tx)
                            .await?;
                    }
                    Ok::<(), CoreError>(())
                })
            })
            .await?;

        self.config.invalidate_all();

        if seen_keys.contains(CONFIG_KEY_AUTOMATION) {
            let restored_automation = self.settings.get_automation().await?;
            self.settings
                .sync_automation_schedules(&restored_automation)
                .await?;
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
            // Backwards-compatible migration for pre-m0019 backup snapshots.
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

    pub async fn restore_backup(&self, filename: &str) -> Result<BackupRestoreSummary, CoreError> {
        let raw = self.read_backup_bytes(filename).await?;
        self.restore_backup_bytes(filename, &raw).await
    }
}

/// Scheduled/on-demand job handler for `config_backup`.
pub struct ConfigBackupJobHandler;

#[async_trait]
impl JobHandler for ConfigBackupJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        if ctx.cancel.is_cancelled() {
            anyhow::bail!("Config backup cancelled");
        }
        let label = ctx.payload.get("label").and_then(Value::as_str);
        let entry = ctx.runtime.system.create_backup(label).await?;
        if ctx.cancel.is_cancelled() {
            anyhow::bail!("Config backup cancelled");
        }
        Ok(Some(json!({
            "filename": entry.filename,
            "size_bytes": entry.size_bytes,
            "created_at": entry.created_at,
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::settings_registry::{
        KEY_BUILTIN_QUALITY_SEEDED, KEY_PLEX_CLIENT_ID, KEY_PROWLARR_API_KEY,
    };
    use super::*;
    use crate::auth::CONFIG_KEY_CALENDAR_FEED_TOKEN;
    use crate::media_fs::CONFIG_KEY_HYGIENE_POLICY;
    use crate::routing::{CONFIG_KEY_VERSIONS_SETTINGS, VersionsSettings};
    use crate::settings::{CONFIG_KEY_AUTH_SECRETS, CONFIG_KEY_GENERAL};
    use marquee_domain::hygiene::HygienePolicy;

    #[test]
    fn validate_known_setting_json_enforces_allowlist_and_semantic_validation() {
        // Valid known settings
        assert!(validate_known_setting_json(CONFIG_KEY_GENERAL, r#"{"instance_name":"Ok"}"#).is_ok());
        assert!(
            validate_known_setting_json(
                CONFIG_KEY_MEDIA_MANAGEMENT,
                &serde_json::to_string(&MediaManagementConfig::default()).unwrap()
            )
            .is_ok()
        );
        assert!(
            validate_known_setting_json(
                CONFIG_KEY_HYGIENE_POLICY,
                &serde_json::to_string(&HygienePolicy::default()).unwrap()
            )
            .is_ok()
        );
        assert!(
            validate_known_setting_json(
                CONFIG_KEY_VERSIONS_SETTINGS,
                &serde_json::to_string(&VersionsSettings::default()).unwrap()
            )
            .is_ok()
        );
        assert!(validate_known_setting_json(KEY_BUILTIN_QUALITY_SEEDED, "true").is_ok());
        assert!(validate_known_setting_json(KEY_PROWLARR_API_KEY, "api-key-value-123").is_ok());

        // Unknown / disallowed keys rejected
        assert!(validate_known_setting_json("custom.raw_key", "plain-string").is_err());
        assert!(validate_known_setting_json("evil.injected", "{}").is_err());

        // Corrupt JSON rejected
        assert!(validate_known_setting_json(CONFIG_KEY_GENERAL, "not-json").is_err());
        assert!(
            validate_known_setting_json(CONFIG_KEY_AUTH, r#"{"local_auth_enabled":"bad"}"#).is_err()
        );

        // Semantic validation for general (wildcard CIDR, bad CSP, bad log level)
        assert!(
            validate_known_setting_json(
                CONFIG_KEY_GENERAL,
                r#"{"instance_name":"Ok","trusted_proxies":["0.0.0.0/0"]}"#
            )
            .is_err()
        );
        assert!(
            validate_known_setting_json(
                CONFIG_KEY_GENERAL,
                r#"{"instance_name":"Ok","frame_ancestors":"*"}"#
            )
            .is_err()
        );
        assert!(
            validate_known_setting_json(
                CONFIG_KEY_GENERAL,
                r#"{"instance_name":"Ok","log_level":"bogus"}"#
            )
            .is_err()
        );

        // Semantic validation for auth (lockout prevention & invalid header)
        assert!(
            validate_known_setting_json(
                CONFIG_KEY_AUTH,
                r#"{"local_auth_enabled":false,"session_lifetime_days":30}"#
            )
            .is_err()
        );
        assert!(
            validate_known_setting_json(
                CONFIG_KEY_AUTH,
                r#"{"local_auth_enabled":true,"session_lifetime_days":30,"forward_auth":{"enabled":true,"preset":"custom","user_header":"X-Forwarded-For"}}"#
            )
            .is_err()
        );

        // Semantic validation for media_management (bad chmod & forbidden recycle bin)
        assert!(
            validate_known_setting_json(
                CONFIG_KEY_MEDIA_MANAGEMENT,
                r#"{"set_permissions":true,"chmod_folder":"4777","chmod_file":"644"}"#
            )
            .is_err()
        );
        assert!(
            validate_known_setting_json(
                CONFIG_KEY_MEDIA_MANAGEMENT,
                r#"{"recycle_bin_path":"/etc"}"#
            )
            .is_err()
        );

        // Secret key classifier catches prowlarr.api_key and auth.calendar_feed_token in addition to *.secrets
        assert!(is_secret_setting_key(KEY_PROWLARR_API_KEY));
        assert!(is_secret_setting_key(CONFIG_KEY_CALENDAR_FEED_TOKEN));
        assert!(is_secret_setting_key(CONFIG_KEY_AUTH_SECRETS));
        assert!(!is_secret_setting_key(CONFIG_KEY_GENERAL));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn create_backup_creates_file_with_0600_mode() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::Arc;
        use marquee_integrations::http::HttpClientFactory;
        use tempfile::TempDir;
        use crate::config_store::ConfigStore;
        use crate::crypto::{SecretKey, SecretKeySource};
        use crate::settings::SettingsService;

        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("backup_perm.sqlite");
        let url = format!("sqlite://{}?mode=rwc", db_path.display());
        let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
        let key = Arc::new(SecretKey::ephemeral_for_tests());
        let cfg = ConfigStore::new(pools.clone(), key);
        let settings = SettingsService::new(cfg.clone(), HttpClientFactory::new_default());
        let sys = SystemService::new(
            pools,
            cfg,
            settings,
            Utc::now(),
            SecretKeySource::Ephemeral,
            dir.path().to_path_buf(),
        );

        let entry = sys.create_backup(Some("permcheck")).await.unwrap();
        let meta = std::fs::symlink_metadata(sys.backup_dir().join(&entry.filename)).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);

        let db_entry = sys.create_database_backup(Some("snap")).await.unwrap();
        assert!(db_entry.filename.ends_with(".sqlite"));
        assert!(db_entry.size_bytes > 0);
        let db_snap_path = sys.backup_dir().join(&db_entry.filename);
        let db_meta = std::fs::symlink_metadata(&db_snap_path).unwrap();
        assert_eq!(db_meta.permissions().mode() & 0o777, 0o600);
        // Verify the snapshot opens cleanly as a standalone SQLite database.
        let snap_url = marquee_db::pools::sqlite_url_for_path(&db_snap_path);
        let snap_pools = marquee_db::DbPools::connect_and_migrate(&snap_url).await.unwrap();
        snap_pools.close_gracefully().await;
    }

    #[test]
    fn setting_descriptors_have_unique_keys_and_consistent_encryption_flags() {
        let mut seen = HashSet::new();
        for desc in setting_descriptors() {
            assert!(
                seen.insert(desc.key),
                "duplicate SettingDescriptor key '{}'",
                desc.key
            );
            if desc.key.ends_with(".secrets") {
                assert!(
                    desc.encrypted,
                    "secret key '{}' must be marked encrypted",
                    desc.key
                );
            }
        }
        assert!(find_setting_descriptor(CONFIG_KEY_GENERAL).is_some());
        assert!(find_setting_descriptor(KEY_PLEX_CLIENT_ID).is_some());
    }

    #[tokio::test]
    async fn backup_download_delete_and_restore_reject_traversal_symlinks_and_oversized_payloads() {
        use std::sync::Arc;
        use tempfile::TempDir;
        use crate::{ConfigStore, SecretKeySource, SettingsService};

        let dir = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let outside_secret = outside.path().join("secret.json");
        std::fs::write(
            &outside_secret,
            r#"{"schema_version":1,"marquee_version":"2.0.0","created_at":"2026-01-01T00:00:00Z","settings":[]}"#,
        )
        .unwrap();

        let db_path = dir.path().join("backup_sec.sqlite");
        let url = format!("sqlite://{}?mode=rwc", db_path.display());
        let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
        let key = Arc::new(crate::crypto::SecretKey::ephemeral_for_tests());
        let cfg = ConfigStore::new(pools.clone(), key);
        let settings = SettingsService::new(
            cfg.clone(),
            marquee_integrations::http::HttpClientFactory::new_default(),
        );
        let sys = SystemService::new(
            pools,
            cfg,
            settings,
            Utc::now(),
            SecretKeySource::Ephemeral,
            dir.path().to_path_buf(),
        );
        std::fs::create_dir_all(sys.backup_dir()).unwrap();

        // 1. Traversal, backslash, absolute path, hidden file, and NUL byte filenames rejected
        for bad in [
            "../secret.json",
            "..\\secret.json",
            "/etc/passwd.json",
            ".hidden.json",
            "foo\0bar.json",
            "nested/backup.json",
            "not-json.txt",
        ] {
            assert!(
                matches!(sys.read_backup_bytes(bad).await, Err(CoreError::Validation { .. })),
                "read_backup_bytes should reject '{bad}'"
            );
            assert!(
                matches!(sys.delete_backup(bad).await, Err(CoreError::Validation { .. })),
                "delete_backup should reject '{bad}'"
            );
        }

        // 2. Symlink inside backups/ pointing outside backup_dir is rejected on read and delete
        #[cfg(unix)]
        {
            let link_path = sys.backup_dir().join("escape.json");
            std::os::unix::fs::symlink(&outside_secret, &link_path).unwrap();
            assert!(
                matches!(
                    sys.read_backup_bytes("escape.json").await,
                    Err(CoreError::Validation { .. })
                ),
                "read_backup_bytes must reject symlink escaping backup_dir"
            );
            assert!(
                matches!(
                    sys.delete_backup("escape.json").await,
                    Err(CoreError::Validation { .. })
                ),
                "delete_backup must reject symlink escaping backup_dir"
            );
            assert!(outside_secret.exists(), "outside target must remain untouched");
        }

        // 3. Oversized backup upload payload exceeding MAX_BACKUP_BYTES is rejected
        let oversized = vec![b' '; (MAX_BACKUP_BYTES as usize) + 1];
        assert!(
            matches!(
                sys.restore_backup_bytes("upload.json", &oversized).await,
                Err(CoreError::Validation { .. })
            ),
            "restore_backup_bytes must reject payloads exceeding MAX_BACKUP_BYTES"
        );
    }
}
