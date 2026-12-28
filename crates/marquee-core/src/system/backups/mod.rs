//! Configuration backup/restore facade, shared types, and `ConfigBackupJobHandler`.
//!
//! Owns [`BackupKind`], [`BackupEntryView`], [`BackupRestoreSummary`], [`ConfigBackupJobHandler`],
//! and re-exports `archive`, `config_restore`, `db_restore`, `key_rotation`, and `settings_registry`.
//! Does *not* own individual settings domain services (`settings/`, `requests/`, `watchlist/`).

mod archive;
mod config_restore;
mod db_restore;
mod key_rotation;
mod secret_binding;
mod settings_registry;
#[cfg(test)]
mod tests;
mod validation;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::crypto::SecretKey;
use crate::error::CoreError;
use crate::jobs::{JobContext, JobHandler};

pub use self::db_restore::{
    AppliedDbRestoreSummary, PENDING_DB_RESTORE_FILENAME, PENDING_DB_RESTORE_META_FILENAME,
    StagedDbRestoreView, apply_staged_database_restore_if_pending, restore_sqlite_database_offline,
    validate_sqlite_snapshot_file,
};
pub use self::key_rotation::{KeyRotationSummary, rotate_database_secret_key};
pub use self::settings_registry::{
    BackupPolicy, SettingDescriptor, find_setting_descriptor, setting_descriptors,
};

pub const JOB_CONFIG_BACKUP: &str = "config_backup";
pub const DEFAULT_BACKUP_RETENTION_PER_KIND: usize = 10;
pub(super) const MAX_BACKUP_BYTES: u64 = 16 * 1024 * 1024;
pub(super) const SUPPORTED_BACKUP_SCHEMA_VERSION: i32 = 1;
pub(super) const MAX_SETTING_KEY_LEN: usize = 128;
pub(super) const MAX_BACKUP_SETTINGS: usize = 64;
const BACKUP_SNAPSHOT_MAC_DOMAIN: &[u8] = b"marquee:backup_snapshot:v1";

/// Retention pruning scope so JSON-only backups never evict Admin `.sqlite` snapshots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupPruneScope {
    ConfigJson,
    SqliteRegular,
    All,
}

/// Artifact type stored inside `backup_dir`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupKind {
    ConfigJson,
    SqliteDatabase,
}

pub(super) fn backup_kind_from_filename(filename: &str) -> Option<BackupKind> {
    let lower = filename.to_ascii_lowercase();
    if lower.ends_with(".json") {
        Some(BackupKind::ConfigJson)
    } else if lower.ends_with(".sqlite") {
        Some(BackupKind::SqliteDatabase)
    } else {
        None
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupEntryView {
    pub filename: String,
    pub kind: BackupKind,
    pub size_bytes: u64,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct BackupSnapshot {
    pub(super) schema_version: i32,
    pub(super) created_at: DateTime<Utc>,
    pub(super) marquee_version: String,
    pub(super) settings: Vec<BackupSettingRow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) integrity_mac: Option<String>,
}

fn canonical_snapshot_mac_payload(snapshot: &BackupSnapshot) -> Vec<u8> {
    let mut rows: Vec<&BackupSettingRow> = snapshot.settings.iter().collect();
    rows.sort_by(|a, b| a.key.cmp(&b.key));
    let mut buf = Vec::new();
    buf.extend_from_slice(&snapshot.schema_version.to_le_bytes());
    buf.push(0);
    buf.extend_from_slice(snapshot.created_at.to_rfc3339().as_bytes());
    buf.push(0);
    buf.extend_from_slice(snapshot.marquee_version.as_bytes());
    buf.push(0);
    buf.extend_from_slice(&(rows.len() as u64).to_le_bytes());
    for row in rows {
        buf.extend_from_slice(&(row.key.len() as u64).to_le_bytes());
        buf.extend_from_slice(row.key.as_bytes());
        buf.extend_from_slice(&row.schema_version.to_le_bytes());
        buf.push(u8::from(row.encrypted));
        buf.extend_from_slice(&(row.value_text.len() as u64).to_le_bytes());
        buf.extend_from_slice(row.value_text.as_bytes());
    }
    buf
}

pub(super) fn compute_snapshot_integrity_mac(
    secret_key: &SecretKey,
    snapshot: &BackupSnapshot,
) -> String {
    let payload = canonical_snapshot_mac_payload(snapshot);
    secret_key.derive_domain_hmac_hex(BACKUP_SNAPSHOT_MAC_DOMAIN, &payload)
}

pub(super) fn verify_snapshot_integrity_mac(
    secret_key: &SecretKey,
    snapshot: &BackupSnapshot,
) -> bool {
    let Some(ref mac) = snapshot.integrity_mac else {
        return false;
    };
    let payload = canonical_snapshot_mac_payload(snapshot);
    secret_key.verify_domain_hmac_hex(BACKUP_SNAPSHOT_MAC_DOMAIN, &payload, mac, 64)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct BackupSettingRow {
    pub(super) key: String,
    pub(super) schema_version: i32,
    pub(super) value_text: String,
    pub(super) encrypted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupRestoreSummary {
    pub filename: String,
    pub settings_restored: usize,
}

/// Scheduled/on-demand job handler for `config_backup`.
///
/// Accepts optional `payload.kind` (`"config_json"`, `"sqlite_database"`, or `"both"` / omitted).
/// Scheduled runs (omitted/`"both"`) create both an online SQLite database snapshot and a JSON
/// configuration export on SQLite backends (JSON-only on PostgreSQL), then prune old backups
/// beyond [`DEFAULT_BACKUP_RETENTION_PER_KIND`].
pub struct ConfigBackupJobHandler;

#[async_trait]
impl JobHandler for ConfigBackupJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        if ctx.cancel.is_cancelled() {
            anyhow::bail!("Config backup cancelled");
        }
        let label = ctx.payload.get("label").and_then(Value::as_str);
        let kind_raw = ctx
            .payload
            .get("kind")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let (result, prune_scope) = match kind_raw {
            Some("config_json") => {
                let entry = ctx.runtime.system.create_backup(label).await?;
                (
                    json!({
                        "filename": entry.filename,
                        "kind": entry.kind,
                        "size_bytes": entry.size_bytes,
                        "created_at": entry.created_at,
                    }),
                    BackupPruneScope::ConfigJson,
                )
            }
            Some("sqlite_database") => {
                let entry = ctx.runtime.system.create_database_backup(label).await?;
                (
                    json!({
                        "filename": entry.filename,
                        "kind": entry.kind,
                        "size_bytes": entry.size_bytes,
                        "created_at": entry.created_at,
                    }),
                    BackupPruneScope::SqliteRegular,
                )
            }
            Some("both") | None => {
                let db_entry = if ctx.runtime.db.engine() == marquee_db::DbEngine::Sqlite {
                    Some(ctx.runtime.system.create_database_backup(label).await?)
                } else {
                    None
                };
                if ctx.cancel.is_cancelled() {
                    anyhow::bail!("Config backup cancelled");
                }
                let json_entry = ctx.runtime.system.create_backup(label).await?;
                let res = if let Some(db) = db_entry {
                    json!({
                        "filename": json_entry.filename,
                        "kind": json_entry.kind,
                        "size_bytes": json_entry.size_bytes,
                        "created_at": json_entry.created_at,
                        "database_filename": db.filename,
                        "database_size_bytes": db.size_bytes,
                        "backups": [db, json_entry],
                    })
                } else {
                    json!({
                        "filename": json_entry.filename,
                        "kind": json_entry.kind,
                        "size_bytes": json_entry.size_bytes,
                        "created_at": json_entry.created_at,
                    })
                };
                (res, BackupPruneScope::All)
            }
            Some(other) => {
                return Err(CoreError::validation(
                    format!("Unsupported backup kind '{other}'"),
                    Some("kind"),
                )
                .into());
            }
        };

        if let Err(err) = ctx
            .runtime
            .system
            .prune_old_backups_with_scope(DEFAULT_BACKUP_RETENTION_PER_KIND, prune_scope)
            .await
        {
            tracing::warn!(error = %err, "failed pruning old backups after backup job");
        }

        if ctx.cancel.is_cancelled() {
            anyhow::bail!("Config backup cancelled");
        }
        Ok(Some(result))
    }
}
