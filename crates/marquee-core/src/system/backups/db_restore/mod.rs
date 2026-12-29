//! Safe staged SQLite database restore lifecycle on [`SystemService`].
//!
//! Owns [`PENDING_DB_RESTORE_FILENAME`], [`PENDING_DB_RESTORE_META_FILENAME`],
//! [`StagedDbRestoreView`], [`AppliedDbRestoreSummary`],
//! `SystemService::{stage_database_restore, staged_database_restore, cancel_staged_database_restore}`,
//! and re-exports `validate` and `swap`. Does *not* own online snapshot creation (`backups/archive.rs`).
//! Invariants: serializes stage/cancel mutations via `self.staged_restore_lock`; rejects in-memory
//! SQLite databases; copies through a confined FD before validating to prevent TOCTOU.

mod swap;
#[cfg(test)]
mod tests;
mod validate;

use std::io::{Seek, SeekFrom, Write};
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::media_fs::sync_parent_dir;

use super::super::{
    SystemService, open_confined_dir, open_confined_regular_file, validate_safe_filename,
};

pub use self::swap::{apply_staged_database_restore_if_pending, restore_sqlite_database_offline};
pub use self::validate::validate_sqlite_snapshot_file;

use self::swap::{read_staged_meta_from_dir, remove_dotfile_confined_if_exists, tighten_fd_0600};
use self::validate::verify_sqlite_magic_header;

pub const PENDING_DB_RESTORE_FILENAME: &str = ".marquee-db-restore.pending";
pub const PENDING_DB_RESTORE_META_FILENAME: &str = ".marquee-db-restore.meta.json";

/// Metadata describing a staged SQLite database restore awaiting the next restart.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StagedDbRestoreView {
    pub source_filename: String,
    pub staged_at: DateTime<Utc>,
}

/// Summary returned when a staged or offline SQLite database restore swap completes.
#[derive(Debug, Clone)]
pub struct AppliedDbRestoreSummary {
    pub source_filename: Option<String>,
    pub staged_at: Option<DateTime<Utc>>,
    pub live_db_path: PathBuf,
    pub pre_restore_backup_path: Option<PathBuf>,
}

impl SystemService {
    /// Validates a `.sqlite` snapshot inside `backup_dir` and stages it atomically to
    /// `<data_dir>/.marquee-db-restore.pending` (plus `.marquee-db-restore.meta.json`) to be
    /// swapped into place safely on the next restart before `DbPools` opens.
    pub async fn stage_database_restore(
        &self,
        filename: &str,
    ) -> Result<StagedDbRestoreView, CoreError> {
        if self.db.engine() != marquee_db::DbEngine::Sqlite || self.db.is_in_memory_sqlite() {
            return Err(CoreError::validation(
                "Staged SQLite database restore is only available on file-backed SQLite backends; use pg_restore for PostgreSQL",
                None::<&str>,
            ));
        }
        let safe = validate_safe_filename(filename)?;
        if !safe.to_ascii_lowercase().ends_with(".sqlite") {
            return Err(CoreError::validation(
                "Database restore snapshot filename must end with .sqlite",
                Some("filename"),
            ));
        }

        let _lock = self.staged_restore_lock.lock().await;

        let backup_dir = self.backup_dir.clone();
        let data_dir = self.data_dir.clone();
        let safe_for_copy = safe.clone();

        let tmp_path = tokio::task::spawn_blocking(move || {
            let mut src = open_confined_regular_file(&backup_dir, &safe_for_copy, "Backup")?;
            verify_sqlite_magic_header(&mut src)?;
            src.seek(SeekFrom::Start(0)).map_err(|e| {
                CoreError::Internal(anyhow::anyhow!(
                    "Failed rewinding backup file '{safe_for_copy}': {e}"
                ))
            })?;

            if let Ok(meta) = std::fs::symlink_metadata(&data_dir)
                && meta.file_type().is_symlink()
            {
                return Err(CoreError::validation(
                    "Data directory must not be a symbolic link",
                    Some("path"),
                ));
            }
            std::fs::create_dir_all(&data_dir).map_err(|e| {
                CoreError::Internal(anyhow::anyhow!("Failed creating data directory: {e}"))
            })?;

            let mut tmp = tempfile::Builder::new()
                .prefix(".marquee-db-restore.")
                .suffix(".tmp")
                .tempfile_in(&data_dir)
                .map_err(|e| {
                    CoreError::Internal(anyhow::anyhow!(
                        "Failed creating staged database restore temp file: {e}"
                    ))
                })?;
            tighten_fd_0600(tmp.as_file());
            std::io::copy(&mut src, tmp.as_file_mut()).map_err(|e| {
                CoreError::Internal(anyhow::anyhow!(
                    "Failed copying SQLite snapshot to staging file: {e}"
                ))
            })?;
            tmp.as_file_mut().sync_all().map_err(|e| {
                CoreError::Internal(anyhow::anyhow!(
                    "Failed syncing staged SQLite snapshot file: {e}"
                ))
            })?;
            Ok::<tempfile::TempPath, CoreError>(tmp.into_temp_path())
        })
        .await
        .map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "stage_database_restore copy join failed: {e}"
            ))
        })??;

        validate_sqlite_snapshot_file(tmp_path.as_ref()).await?;

        let view = StagedDbRestoreView {
            source_filename: safe,
            staged_at: Utc::now(),
        };
        let meta_bytes = serde_json::to_vec_pretty(&view).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "Failed serializing staged restore metadata: {e}"
            ))
        })?;
        let data_dir = self.data_dir.clone();
        tokio::task::spawn_blocking(move || {
            let pending_path = data_dir.join(PENDING_DB_RESTORE_FILENAME);
            let meta_path = data_dir.join(PENDING_DB_RESTORE_META_FILENAME);

            let mut meta_tmp = tempfile::Builder::new()
                .prefix(".marquee-db-restore-meta.")
                .suffix(".tmp")
                .tempfile_in(&data_dir)
                .map_err(|e| {
                    CoreError::Internal(anyhow::anyhow!(
                        "Failed creating staged restore metadata temp file: {e}"
                    ))
                })?;
            tighten_fd_0600(meta_tmp.as_file());
            meta_tmp
                .as_file_mut()
                .write_all(&meta_bytes)
                .and_then(|()| meta_tmp.as_file_mut().sync_all())
                .map_err(|e| {
                    CoreError::Internal(anyhow::anyhow!(
                        "Failed writing staged restore metadata: {e}"
                    ))
                })?;
            let meta_tmp_path = meta_tmp.into_temp_path();
            std::fs::rename(&*meta_tmp_path, &meta_path).map_err(|e| {
                CoreError::Internal(anyhow::anyhow!(
                    "Failed finalizing staged restore metadata: {e}"
                ))
            })?;
            let _ = meta_tmp_path.keep();

            if let Err(err) = std::fs::rename(&*tmp_path, &pending_path) {
                let _ = std::fs::remove_file(&meta_path);
                return Err(CoreError::Internal(anyhow::anyhow!(
                    "Failed finalizing staged database restore file: {err}"
                )));
            }
            let _ = tmp_path.keep();
            let _ = sync_parent_dir(&pending_path);
            Ok::<(), CoreError>(())
        })
        .await
        .map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "stage_database_restore finalize join failed: {e}"
            ))
        })??;

        tracing::warn!(
            source_filename = %view.source_filename,
            staged_at = %view.staged_at,
            "staged SQLite database restore; restart Marquee to complete restore"
        );

        Ok(view)
    }

    /// Returns the currently staged SQLite database restore awaiting restart, if any.
    pub async fn staged_database_restore(&self) -> Option<StagedDbRestoreView> {
        let _lock = self.staged_restore_lock.lock().await;
        let data_dir = self.data_dir.clone();
        tokio::task::spawn_blocking(move || {
            let cap_dir = open_confined_dir(&data_dir, "Data").ok()?;
            let sym = cap_dir.symlink_metadata(PENDING_DB_RESTORE_FILENAME).ok()?;
            if sym.file_type().is_symlink() || !sym.file_type().is_file() {
                return None;
            }
            if let Some(meta) = read_staged_meta_from_dir(&data_dir) {
                return Some(meta);
            }
            let staged_at = sym
                .modified()
                .ok()
                .map(|t| DateTime::<Utc>::from(t.into_std()))
                .unwrap_or_else(Utc::now);
            Some(StagedDbRestoreView {
                source_filename: "(staged snapshot)".to_string(),
                staged_at,
            })
        })
        .await
        .ok()
        .flatten()
    }

    /// Cancels any staged SQLite database restore by removing `.marquee-db-restore.pending`
    /// and `.marquee-db-restore.meta.json`.
    pub async fn cancel_staged_database_restore(&self) -> Result<(), CoreError> {
        let _lock = self.staged_restore_lock.lock().await;
        let data_dir = self.data_dir.clone();
        tokio::task::spawn_blocking(move || {
            remove_dotfile_confined_if_exists(&data_dir, PENDING_DB_RESTORE_FILENAME)?;
            remove_dotfile_confined_if_exists(&data_dir, PENDING_DB_RESTORE_META_FILENAME)?;
            let _ = sync_parent_dir(&data_dir.join(PENDING_DB_RESTORE_FILENAME));
            Ok::<(), CoreError>(())
        })
        .await
        .map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "cancel_staged_database_restore join failed: {e}"
            ))
        })??;

        tracing::info!("cancelled staged SQLite database restore");
        Ok(())
    }
}
