use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sea_orm::{EntityTrait, Set, sea_query::OnConflict};
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use marquee_db::entities::settings;

use crate::error::CoreError;
use crate::jobs::{JobContext, JobHandler};
use crate::settings::{
    AuthSecrets, AuthSettings, AutomationSecrets, AutomationSettings, CONFIG_KEY_AUTH,
    CONFIG_KEY_AUTH_SECRETS, CONFIG_KEY_AUTOMATION, CONFIG_KEY_AUTOMATION_SECRETS,
    CONFIG_KEY_GENERAL, CONFIG_KEY_METADATA, CONFIG_KEY_METADATA_SECRETS, GeneralSettings,
    MetadataSecrets, MetadataSettings,
};

use super::{
    SystemService, read_confined_file_bounded, resolve_confined_regular_file,
    validate_safe_filename,
};

pub const JOB_CONFIG_BACKUP: &str = "config_backup";
const MAX_BACKUP_BYTES: u64 = 16 * 1024 * 1024;
const SUPPORTED_BACKUP_SCHEMA_VERSION: i32 = 1;
const MAX_SETTING_KEY_LEN: usize = 128;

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

fn validate_known_setting_json(key: &str, json_text: &str) -> Result<(), CoreError> {
    let parse_err = |e: serde_json::Error| {
        CoreError::validation(
            format!("Backup contains invalid JSON for setting '{key}': {e}"),
            Some("content"),
        )
    };
    match key {
        CONFIG_KEY_GENERAL => {
            serde_json::from_str::<GeneralSettings>(json_text).map_err(parse_err)?;
        }
        CONFIG_KEY_AUTH => {
            serde_json::from_str::<AuthSettings>(json_text).map_err(parse_err)?;
        }
        CONFIG_KEY_AUTH_SECRETS => {
            serde_json::from_str::<AuthSecrets>(json_text).map_err(parse_err)?;
        }
        CONFIG_KEY_AUTOMATION => {
            serde_json::from_str::<AutomationSettings>(json_text).map_err(parse_err)?;
        }
        CONFIG_KEY_AUTOMATION_SECRETS => {
            serde_json::from_str::<AutomationSecrets>(json_text).map_err(parse_err)?;
        }
        CONFIG_KEY_METADATA => {
            serde_json::from_str::<MetadataSettings>(json_text).map_err(parse_err)?;
        }
        CONFIG_KEY_METADATA_SECRETS => {
            serde_json::from_str::<MetadataSecrets>(json_text).map_err(parse_err)?;
        }
        _ => {}
    }
    Ok(())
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
            let tmp_path = dir.join(format!(".{fname_clone}.{}.tmp", Uuid::new_v4().simple()));
            std::fs::write(&tmp_path, &bytes).map_err(|e| {
                CoreError::Internal(anyhow::anyhow!("Failed writing backup file: {e}"))
            })?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ =
                    std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o600));
            }
            std::fs::rename(&tmp_path, &final_path).map_err(|e| {
                let _ = std::fs::remove_file(&tmp_path);
                CoreError::Internal(anyhow::anyhow!("Failed finalizing backup file: {e}"))
            })?;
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
            let path = resolve_confined_regular_file(&dir, &safe, "Backup")?;
            std::fs::remove_file(&path).map_err(|e| {
                CoreError::Internal(anyhow::anyhow!("Failed deleting backup '{safe}': {e}"))
            })?;
            Ok::<(), CoreError>(())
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
            let path = resolve_confined_regular_file(&dir, &safe, "Backup")?;
            read_confined_file_bounded(&path, MAX_BACKUP_BYTES, "Backup", &safe)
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
        snapshot: BackupSnapshot,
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

        for row in &snapshot.settings {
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
            if row.schema_version < 1 {
                return Err(CoreError::validation(
                    format!("Backup setting '{key}' has invalid schema_version"),
                    Some("content"),
                ));
            }
            if key.ends_with(".secrets") && !row.encrypted {
                return Err(CoreError::validation(
                    format!(
                        "Secret setting '{key}' in backup must be encrypted; refusing plaintext overwrite"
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
        let label = ctx.payload.get("label").and_then(Value::as_str);
        let entry = ctx.runtime.system.create_backup(label).await?;
        Ok(Some(json!({
            "filename": entry.filename,
            "size_bytes": entry.size_bytes,
            "created_at": entry.created_at,
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_known_setting_json_catches_corrupt_settings_payloads() {
        assert!(validate_known_setting_json(CONFIG_KEY_GENERAL, r#"{"instance_name":"Ok"}"#).is_ok());
        assert!(validate_known_setting_json(CONFIG_KEY_GENERAL, "not-json").is_err());
        assert!(validate_known_setting_json(CONFIG_KEY_AUTH, r#"{"local_auth_enabled":"bad"}"#).is_err());
        assert!(validate_known_setting_json("custom.raw_key", "plain-string").is_ok());
    }
}
