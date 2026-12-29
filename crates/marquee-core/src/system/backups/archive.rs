//! Backup archive listing, JSON export, SQLite `VACUUM INTO` snapshot creation, streaming open,
//! deletion, and retention pruning on [`SystemService`].
//!
//! Does *not* own JSON restore semantics (`backups/config_restore.rs`) or staged DB swaps
//! (`backups/db_restore/`).
//! Invariants: checks `backup_dir` is not a symlink via `open_confined_dir`; writes files `0600`
//! with `sync_all` + `rename_noreplace` + `sync_parent_dir`; isolates `marquee-db-pre-restore-*`
//! snapshots in their own retention bucket.

use std::io::Write;
use std::path::Path;

use chrono::{DateTime, Utc};
use sea_orm::EntityTrait;
use uuid::Uuid;

use marquee_db::entities::settings;

use crate::error::CoreError;

use super::super::{
    SystemService, open_confined_dir, open_confined_regular_file, read_confined_file_bounded,
    remove_confined_regular_file, validate_safe_filename,
};
use super::settings_registry::{BackupPolicy, find_setting_descriptor};
use super::{
    BackupEntryView, BackupKind, BackupPruneScope, BackupSettingRow, BackupSnapshot,
    MAX_BACKUP_BYTES, SUPPORTED_BACKUP_SCHEMA_VERSION, backup_kind_from_filename,
    compute_snapshot_integrity_mac,
};

fn ensure_non_symlink_backup_dir(dir: &Path) -> Result<(), CoreError> {
    if let Ok(meta) = std::fs::symlink_metadata(dir)
        && meta.file_type().is_symlink()
    {
        return Err(CoreError::validation(
            "Backup directory must not be a symbolic link",
            Some("path"),
        ));
    }
    std::fs::create_dir_all(dir)
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("Failed creating backup dir: {e}")))?;
    let _ = open_confined_dir(dir, "Backup")?;
    Ok(())
}

impl SystemService {
    pub async fn list_backups(&self) -> Result<Vec<BackupEntryView>, CoreError> {
        let dir = self.backup_dir.clone();
        tokio::task::spawn_blocking(move || {
            let cap_dir = match open_confined_dir(&dir, "Backup") {
                Ok(d) => d,
                Err(CoreError::NotFound(_)) => {
                    return Ok::<Vec<BackupEntryView>, CoreError>(Vec::new());
                }
                Err(err) => return Err(err),
            };
            let mut out = Vec::new();
            for entry in cap_dir
                .entries()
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
                let fname_os = entry.file_name();
                let Some(fname) = fname_os.to_str() else {
                    continue;
                };
                if fname.starts_with('.') {
                    continue;
                }
                let Some(kind) = backup_kind_from_filename(fname) else {
                    continue;
                };
                if let Ok(meta) = entry.metadata() {
                    let created_at = meta
                        .modified()
                        .ok()
                        .map(|t| DateTime::<Utc>::from(t.into_std()))
                        .unwrap_or_else(Utc::now);
                    out.push(BackupEntryView {
                        filename: fname.to_string(),
                        kind,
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

    pub async fn create_backup(&self, label: Option<&str>) -> Result<BackupEntryView, CoreError> {
        let setting_rows = settings::Entity::find().all(self.db.read().conn()).await?;
        let now = Utc::now();
        let mut snapshot = BackupSnapshot {
            schema_version: SUPPORTED_BACKUP_SCHEMA_VERSION,
            created_at: now,
            marquee_version: env!("CARGO_PKG_VERSION").to_string(),
            settings: setting_rows
                .into_iter()
                .filter(|r| {
                    find_setting_descriptor(&r.key)
                        .is_some_and(|d| d.backup_policy == BackupPolicy::Include)
                })
                .map(|r| BackupSettingRow {
                    key: r.key,
                    schema_version: r.schema_version,
                    value_text: r.value_text,
                    encrypted: r.encrypted,
                })
                .collect(),
            integrity_mac: None,
        };
        snapshot.integrity_mac = Some(compute_snapshot_integrity_mac(
            self.config.secret_key(),
            &snapshot,
        ));
        let bytes = serde_json::to_vec_pretty(&snapshot)
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Failed serializing backup: {e}")))?;

        let suffix = sanitize_backup_label(label);
        let unique_tag = &Uuid::new_v4().simple().to_string()[..6];
        let filename = format!(
            "marquee-backup-{}{suffix}-{unique_tag}.json",
            now.format("%Y%m%d-%H%M%S")
        );
        let dir = self.backup_dir.clone();
        let fname_clone = filename.clone();

        let size_bytes = tokio::task::spawn_blocking(move || {
            ensure_non_symlink_backup_dir(&dir)?;
            let final_path = dir.join(&fname_clone);
            let mut tmp = tempfile::Builder::new()
                .prefix(&format!(".{fname_clone}."))
                .suffix(".tmp")
                .tempfile_in(&dir)
                .map_err(|e| {
                    CoreError::Internal(anyhow::anyhow!("Failed creating backup file: {e}"))
                })?;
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
            kind: BackupKind::ConfigJson,
            size_bytes,
            created_at: now,
        })
    }

    /// Creates an online, crash-safe full SQLite database snapshot in `backup_dir` using
    /// `VACUUM INTO` on a dedicated WAL-snapshot connection, tightened to `0600`, synced,
    /// atomically renamed (`RENAME_NOREPLACE`), and parent-directory `fsync`'d.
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
        let suffix = sanitize_backup_label(label);
        let unique_tag = &Uuid::new_v4().simple().to_string()[..6];
        let filename = format!(
            "marquee-db-{}{suffix}-{unique_tag}.sqlite",
            now.format("%Y%m%d-%H%M%S")
        );
        let dir = self.backup_dir.clone();
        let dir_for_mkdir = dir.clone();
        tokio::task::spawn_blocking(move || {
            ensure_non_symlink_backup_dir(&dir_for_mkdir)?;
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
        .map_err(|e| {
            CoreError::Internal(anyhow::anyhow!("create_database_backup join failed: {e}"))
        })??;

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
            kind: BackupKind::SqliteDatabase,
            size_bytes,
            created_at: now,
        })
    }

    /// Deletes a `.json` config backup or `.sqlite` database snapshot from `backup_dir`
    /// using capability-confined file removal (`cap-std`).
    pub async fn delete_backup(&self, filename: &str) -> Result<(), CoreError> {
        let safe = validate_safe_filename(filename)?;
        if backup_kind_from_filename(&safe).is_none() {
            return Err(CoreError::validation(
                "Backup filename must end with .json or .sqlite",
                Some("filename"),
            ));
        }
        let dir = self.backup_dir.clone();
        let safe_for_log = safe.clone();
        tokio::task::spawn_blocking(move || remove_confined_regular_file(&dir, &safe, "Backup"))
            .await
            .map_err(|e| {
                CoreError::Internal(anyhow::anyhow!("delete_backup join failed: {e}"))
            })??;
        tracing::info!(filename = %safe_for_log, "deleted backup file");
        Ok(())
    }

    /// Opens a `.json` or `.sqlite` backup file inside `backup_dir` for streaming downloads.
    pub async fn open_backup_file(
        &self,
        filename: &str,
    ) -> Result<(tokio::fs::File, u64, BackupKind), CoreError> {
        let safe = validate_safe_filename(filename)?;
        let kind = backup_kind_from_filename(&safe).ok_or_else(|| {
            CoreError::validation(
                "Backup filename must end with .json or .sqlite",
                Some("filename"),
            )
        })?;
        let dir = self.backup_dir.clone();
        let (std_file, len) = tokio::task::spawn_blocking(move || {
            let file = open_confined_regular_file(&dir, &safe, "Backup")?;
            let len = file
                .metadata()
                .map_err(|e| {
                    CoreError::Internal(anyhow::anyhow!("Failed stating Backup '{safe}': {e}"))
                })?
                .len();
            Ok::<(std::fs::File, u64), CoreError>((file, len))
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("open_backup_file join failed: {e}")))??;

        Ok((tokio::fs::File::from_std(std_file), len, kind))
    }

    /// Prunes the oldest backup files beyond `max_per_kind` for each backup kind.
    /// Pre-restore safety snapshots (`marquee-db-pre-restore-*.sqlite`) use their own bucket.
    pub async fn prune_old_backups(&self, max_per_kind: usize) -> Result<usize, CoreError> {
        self.prune_old_backups_with_scope(max_per_kind, BackupPruneScope::All)
            .await
    }

    /// Prunes the oldest backup files beyond `max_per_kind` restricted to `scope`.
    pub async fn prune_old_backups_with_scope(
        &self,
        max_per_kind: usize,
        scope: BackupPruneScope,
    ) -> Result<usize, CoreError> {
        let backups = self.list_backups().await?;
        let mut config_json = Vec::new();
        let mut sqlite_regular = Vec::new();
        let mut sqlite_pre_restore = Vec::new();

        for entry in backups {
            match entry.kind {
                BackupKind::ConfigJson => config_json.push(entry.filename),
                BackupKind::SqliteDatabase => {
                    if entry.filename.starts_with("marquee-db-pre-restore-") {
                        sqlite_pre_restore.push(entry.filename);
                    } else {
                        sqlite_regular.push(entry.filename);
                    }
                }
            }
        }

        let buckets: Vec<Vec<String>> = match scope {
            BackupPruneScope::ConfigJson => vec![config_json],
            BackupPruneScope::SqliteRegular => vec![sqlite_regular],
            BackupPruneScope::All => vec![config_json, sqlite_regular, sqlite_pre_restore],
        };
        let mut to_delete = Vec::new();
        for bucket in buckets {
            if bucket.len() > max_per_kind {
                to_delete.extend(bucket.into_iter().skip(max_per_kind));
            }
        }

        if to_delete.is_empty() {
            return Ok(0);
        }

        let dir = self.backup_dir.clone();
        let deleted = tokio::task::spawn_blocking(move || {
            let mut count = 0usize;
            for name in to_delete {
                match remove_confined_regular_file(&dir, &name, "Backup") {
                    Ok(()) => count += 1,
                    Err(CoreError::NotFound(_)) => {}
                    Err(err) => {
                        tracing::warn!(filename = %name, error = %err, "failed pruning old backup");
                    }
                }
            }
            count
        })
        .await
        .map_err(|e| {
            CoreError::Internal(anyhow::anyhow!("prune_old_backups join failed: {e}"))
        })?;

        if deleted > 0 {
            tracing::info!(
                deleted,
                max_per_kind,
                "pruned old backup files beyond retention limit"
            );
        }

        Ok(deleted)
    }

    pub async fn read_backup_bytes(&self, filename: &str) -> Result<Vec<u8>, CoreError> {
        let safe = validate_safe_filename(filename)?;
        if !safe.to_ascii_lowercase().ends_with(".json") {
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
}

fn sanitize_backup_label(label: Option<&str>) -> String {
    label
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
        .unwrap_or_default()
}
