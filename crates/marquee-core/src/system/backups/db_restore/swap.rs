//! Startup and offline SQLite database file swap, WAL checkpointing, and rollback helpers.
//!
//! Owns [`apply_staged_database_restore_if_pending`], [`restore_sqlite_database_offline`],
//! `checkpoint_live_wal_best_effort`, and `swap_sqlite_database_file`.
//! Does *not* own HTTP-triggered staging state (`db_restore/mod.rs`) or integrity checks
//! (`db_restore/validate.rs`).
//! Invariants: inspects `(busy, log, checkpointed)` from `PRAGMA wal_checkpoint(TRUNCATE)`;
//! creates `0600` pre-restore safety backups, removes stale sidecars, syncs parent dirs, and
//! attempts rollback if replacement fails.

use std::io::Read;
use std::path::{Path, PathBuf};

use chrono::Utc;
use sea_orm::sqlx::{Connection as _, Row as _, SqliteConnection, sqlite::SqliteConnectOptions};
use uuid::Uuid;

use crate::error::CoreError;
use crate::media_fs::{open_regular_file_nofollow, rename_noreplace, sync_parent_dir};

use super::super::super::open_confined_dir;
use super::validate::validate_sqlite_snapshot_file;
use super::{
    AppliedDbRestoreSummary, PENDING_DB_RESTORE_FILENAME, PENDING_DB_RESTORE_META_FILENAME,
    StagedDbRestoreView,
};

const MAX_STAGED_META_BYTES: u64 = 8 * 1024;

pub(super) fn read_staged_meta_from_dir(data_dir: &Path) -> Option<StagedDbRestoreView> {
    let cap_dir = open_confined_dir(data_dir, "Data").ok()?;
    let sym = cap_dir
        .symlink_metadata(PENDING_DB_RESTORE_META_FILENAME)
        .ok()?;
    if sym.file_type().is_symlink() || !sym.file_type().is_file() {
        return None;
    }
    let std_file = cap_dir
        .open(PENDING_DB_RESTORE_META_FILENAME)
        .ok()?
        .into_std();
    let mut buf = Vec::new();
    std_file
        .take(MAX_STAGED_META_BYTES.saturating_add(1))
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() as u64 > MAX_STAGED_META_BYTES {
        return None;
    }
    serde_json::from_slice(&buf).ok()
}

pub(super) fn remove_dotfile_confined_if_exists(
    dir: &Path,
    filename: &str,
) -> Result<(), CoreError> {
    let cap_dir = match open_confined_dir(dir, "Data") {
        Ok(d) => d,
        Err(CoreError::NotFound(_)) => return Ok(()),
        Err(err) => return Err(err),
    };
    let sym = match cap_dir.symlink_metadata(filename) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(CoreError::Internal(anyhow::anyhow!(
                "Failed inspecting '{filename}' in data dir: {e}"
            )));
        }
    };
    if sym.file_type().is_symlink() || !sym.file_type().is_file() {
        return Err(CoreError::validation(
            format!("Staged restore file '{filename}' must be a regular non-symlink file"),
            Some("path"),
        ));
    }
    match cap_dir.remove_file(filename) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(CoreError::Internal(anyhow::anyhow!(
            "Failed removing '{filename}' from data dir: {e}"
        ))),
    }
}

pub(super) fn tighten_fd_0600(file: &std::fs::File) {
    #[cfg(unix)]
    {
        let _ = rustix::fs::fchmod(file, rustix::fs::Mode::from_bits_truncate(0o600));
    }
    #[cfg(not(unix))]
    {
        let _ = file;
    }
}

fn tighten_existing_file_0600_nofollow(path: &Path) {
    #[cfg(unix)]
    {
        if let Ok(file) = open_regular_file_nofollow(path) {
            tighten_fd_0600(&file);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

fn tighten_dir_0700(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

fn copy_to_0600_temp_in_dir(
    src_path: &Path,
    dest_dir: &Path,
) -> Result<tempfile::TempPath, CoreError> {
    std::fs::create_dir_all(dest_dir).map_err(|e| {
        CoreError::Internal(anyhow::anyhow!(
            "Failed creating directory '{}': {e}",
            dest_dir.display()
        ))
    })?;

    let mut src = open_regular_file_nofollow(src_path).map_err(|e| {
        CoreError::Internal(anyhow::anyhow!(
            "Failed opening '{}' for copy: {e}",
            src_path.display()
        ))
    })?;
    let mut tmp = tempfile::Builder::new()
        .prefix(".marquee-db-swap.")
        .suffix(".tmp")
        .tempfile_in(dest_dir)
        .map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "Failed creating temp file in '{}': {e}",
                dest_dir.display()
            ))
        })?;
    tighten_fd_0600(tmp.as_file());
    std::io::copy(&mut src, tmp.as_file_mut()).map_err(|e| {
        CoreError::Internal(anyhow::anyhow!(
            "Failed copying '{}' into '{}': {e}",
            src_path.display(),
            dest_dir.display()
        ))
    })?;
    tmp.as_file_mut().sync_all().map_err(|e| {
        CoreError::Internal(anyhow::anyhow!("Failed syncing copied database file: {e}"))
    })?;
    Ok(tmp.into_temp_path())
}

fn copy_to_0600_temp_and_replace(
    src_path: &Path,
    dest_path: &Path,
    noreplace: bool,
) -> Result<(), CoreError> {
    let dest_parent = dest_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let tmp_path = copy_to_0600_temp_in_dir(src_path, dest_parent)?;
    if noreplace {
        rename_noreplace(tmp_path.as_ref(), dest_path).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "Failed finalizing '{}': {e}",
                dest_path.display()
            ))
        })?;
    } else {
        std::fs::rename(&*tmp_path, dest_path).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "Failed replacing '{}': {e}",
                dest_path.display()
            ))
        })?;
    }
    let _ = tmp_path.keep();
    let _ = sync_parent_dir(dest_path);
    Ok(())
}

fn same_filesystem(path_a: &Path, path_b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (
            std::fs::symlink_metadata(path_a),
            std::fs::metadata(path_b),
        ) {
            (Ok(a), Ok(b)) => a.dev() == b.dev(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        path_a.parent().is_some_and(|p| p == path_b)
    }
}

fn is_cross_device_io(err: &std::io::Error) -> bool {
    if err.kind() == std::io::ErrorKind::CrossesDevices {
        return true;
    }
    #[cfg(unix)]
    {
        err.raw_os_error() == Some(rustix::io::Errno::XDEV.raw_os_error())
    }
    #[cfg(not(unix))]
    {
        false
    }
}

fn remove_source_file_strict(
    source_path: &Path,
    live_db_path: &Path,
    pre_restore_backup_path: Option<&Path>,
) -> Result<(), CoreError> {
    if let Err(err) = std::fs::remove_file(source_path)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        let backup_note = pre_restore_backup_path
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "none".to_string());
        return Err(CoreError::Internal(anyhow::anyhow!(
            "Restored SQLite database to '{}' (pre-restore backup at '{}'), but failed removing staged restore file '{}': {err}",
            live_db_path.display(),
            backup_note,
            source_path.display()
        )));
    }
    let _ = sync_parent_dir(source_path);
    Ok(())
}

fn rollback_pre_restore_best_effort(
    pre_restore_backup_path: Option<&Path>,
    live_db_path: &Path,
) -> String {
    let Some(backup_path) = pre_restore_backup_path else {
        return "no prior live database existed".to_string();
    };
    let rb_res = match rename_noreplace(backup_path, live_db_path) {
        Ok(()) => {
            let _ = sync_parent_dir(live_db_path);
            let _ = sync_parent_dir(backup_path);
            Ok(())
        }
        Err(err) if is_cross_device_io(&err) => {
            copy_to_0600_temp_and_replace(backup_path, live_db_path, true)
                .map_err(|e| std::io::Error::other(e.to_string()))
        }
        Err(err) => Err(err),
    };
    match rb_res {
        Ok(()) => format!(
            "rolled back live database from pre-restore backup '{}'",
            backup_path.display()
        ),
        Err(rb_err) => format!(
            "rollback failed ({rb_err}); previous live database remains preserved at '{}'",
            backup_path.display()
        ),
    }
}

/// If `<live_db_path>-wal` exists and is non-empty, runs a best-effort
/// `PRAGMA wal_checkpoint(TRUNCATE)` and logs warnings if `busy != 0 || checkpointed < log`.
pub(super) async fn checkpoint_live_wal_best_effort(live_db_path: &Path) {
    let mut wal_os = live_db_path.as_os_str().to_os_string();
    wal_os.push("-wal");
    let wal_path = PathBuf::from(wal_os);
    let live_path = live_db_path.to_path_buf();

    let should_checkpoint = tokio::task::spawn_blocking(move || {
        let Ok(live_meta) = std::fs::symlink_metadata(&live_path) else {
            return false;
        };
        if live_meta.file_type().is_symlink() || !live_meta.file_type().is_file() {
            return false;
        }
        let Ok(wal_meta) = std::fs::symlink_metadata(&wal_path) else {
            return false;
        };
        !wal_meta.file_type().is_symlink() && wal_meta.file_type().is_file() && wal_meta.len() > 0
    })
    .await
    .unwrap_or(false);

    if !should_checkpoint {
        return;
    }

    let opts = SqliteConnectOptions::new()
        .filename(live_db_path)
        .read_only(false)
        .create_if_missing(false);
    match SqliteConnection::connect_with(&opts).await {
        Ok(mut conn) => {
            match sea_orm::sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
                .fetch_one(&mut conn)
                .await
            {
                Ok(row) => {
                    let busy: i64 = row.try_get(0).unwrap_or(0);
                    let log: i64 = row.try_get(1).unwrap_or(0);
                    let checkpointed: i64 = row.try_get(2).unwrap_or(0);
                    if busy != 0 || checkpointed < log {
                        tracing::warn!(
                            path = %live_db_path.display(),
                            busy,
                            log,
                            checkpointed,
                            "best-effort pre-restore SQLite WAL checkpoint was incomplete; pre-restore backup may miss uncheckpointed frames"
                        );
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        path = %live_db_path.display(),
                        error = %err,
                        "best-effort pre-restore SQLite WAL checkpoint failed; proceeding with swap"
                    );
                }
            }
            let _ = conn.close().await;
        }
        Err(err) => {
            tracing::warn!(
                path = %live_db_path.display(),
                error = %err,
                "could not open live SQLite DB for best-effort pre-restore WAL checkpoint; proceeding with swap"
            );
        }
    }
}

fn remove_sqlite_sidecars(live_db_path: &Path) -> Result<(), CoreError> {
    let base = live_db_path.as_os_str();
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut sidecar = base.to_os_string();
        sidecar.push(suffix);
        let sidecar_path = PathBuf::from(sidecar);
        match std::fs::symlink_metadata(&sidecar_path) {
            Ok(meta) => {
                if meta.file_type().is_dir() {
                    continue;
                }
                if let Err(err) = std::fs::remove_file(&sidecar_path)
                    && err.kind() != std::io::ErrorKind::NotFound
                {
                    return Err(CoreError::Internal(anyhow::anyhow!(
                        "Failed removing stale SQLite sidecar '{}': {err}",
                        sidecar_path.display()
                    )));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(CoreError::Internal(anyhow::anyhow!(
                    "Failed inspecting SQLite sidecar '{}': {err}",
                    sidecar_path.display()
                )));
            }
        }
    }
    Ok(())
}

pub(super) fn swap_sqlite_database_file(
    source_path: &Path,
    live_db_path: &Path,
    backup_dir: &Path,
    move_source: bool,
) -> Result<Option<PathBuf>, CoreError> {
    let live_parent = live_db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(live_parent).map_err(|e| {
        CoreError::Internal(anyhow::anyhow!(
            "Failed creating SQLite parent directory '{}': {e}",
            live_parent.display()
        ))
    })?;

    let needs_prestage_copy = !move_source || !same_filesystem(source_path, live_parent);
    let staged_in_live_dir = if needs_prestage_copy {
        Some(copy_to_0600_temp_in_dir(source_path, live_parent)?)
    } else {
        let src_file = open_regular_file_nofollow(source_path).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "Failed opening staged SQLite snapshot '{}': {e}",
                source_path.display()
            ))
        })?;
        tighten_fd_0600(&src_file);
        None
    };

    let pre_restore_backup_path = match std::fs::symlink_metadata(live_db_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Err(CoreError::validation(
                    format!(
                        "Live SQLite database path '{}' must be a regular non-symlink file",
                        live_db_path.display()
                    ),
                    Some("path"),
                ));
            }
            std::fs::create_dir_all(backup_dir).map_err(|e| {
                CoreError::Internal(anyhow::anyhow!(
                    "Failed creating backup directory '{}': {e}",
                    backup_dir.display()
                ))
            })?;
            tighten_dir_0700(backup_dir);

            let stamp = Utc::now().format("%Y%m%d-%H%M%S");
            let mut candidate = backup_dir.join(format!("marquee-db-pre-restore-{stamp}.sqlite"));
            if std::fs::symlink_metadata(&candidate).is_ok() {
                let unique = &Uuid::new_v4().simple().to_string()[..6];
                candidate =
                    backup_dir.join(format!("marquee-db-pre-restore-{stamp}-{unique}.sqlite"));
            }

            match rename_noreplace(live_db_path, &candidate) {
                Ok(()) => {
                    tighten_existing_file_0600_nofollow(&candidate);
                    let _ = sync_parent_dir(&candidate);
                }
                Err(err) if is_cross_device_io(&err) => {
                    copy_to_0600_temp_and_replace(live_db_path, &candidate, true)?;
                    std::fs::remove_file(live_db_path).map_err(|e| {
                        CoreError::Internal(anyhow::anyhow!(
                            "Failed removing old live SQLite DB after cross-device safety copy: {e}"
                        ))
                    })?;
                }
                Err(err) => {
                    return Err(CoreError::Internal(anyhow::anyhow!(
                        "Failed moving existing SQLite DB '{}' to safety backup '{}': {err}",
                        live_db_path.display(),
                        candidate.display()
                    )));
                }
            }
            Some(candidate)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => {
            return Err(CoreError::Internal(anyhow::anyhow!(
                "Failed inspecting live SQLite DB '{}': {err}",
                live_db_path.display()
            )));
        }
    };

    if let Err(err) = remove_sqlite_sidecars(live_db_path) {
        let rb = rollback_pre_restore_best_effort(pre_restore_backup_path.as_deref(), live_db_path);
        return Err(CoreError::Internal(anyhow::anyhow!("{err}; {rb}")));
    }

    if let Some(tmp_path) = staged_in_live_dir {
        if let Err(err) = std::fs::rename(&*tmp_path, live_db_path) {
            let rb =
                rollback_pre_restore_best_effort(pre_restore_backup_path.as_deref(), live_db_path);
            return Err(CoreError::Internal(anyhow::anyhow!(
                "Failed placing restored SQLite database into '{}': {err} ({rb})",
                live_db_path.display()
            )));
        }
        let _ = tmp_path.keep();
        let _ = sync_parent_dir(live_db_path);
        if move_source {
            remove_source_file_strict(
                source_path,
                live_db_path,
                pre_restore_backup_path.as_deref(),
            )?;
        }
    } else {
        match std::fs::rename(source_path, live_db_path) {
            Ok(()) => {
                let _ = sync_parent_dir(live_db_path);
                let _ = sync_parent_dir(source_path);
            }
            Err(err) if is_cross_device_io(&err) => {
                if let Err(copy_err) =
                    copy_to_0600_temp_and_replace(source_path, live_db_path, false)
                {
                    let rb = rollback_pre_restore_best_effort(
                        pre_restore_backup_path.as_deref(),
                        live_db_path,
                    );
                    return Err(CoreError::Internal(anyhow::anyhow!(
                        "Failed cross-device swap of '{}' into '{}': {copy_err} ({rb})",
                        source_path.display(),
                        live_db_path.display()
                    )));
                }
                remove_source_file_strict(
                    source_path,
                    live_db_path,
                    pre_restore_backup_path.as_deref(),
                )?;
            }
            Err(err) => {
                let rb = rollback_pre_restore_best_effort(
                    pre_restore_backup_path.as_deref(),
                    live_db_path,
                );
                return Err(CoreError::Internal(anyhow::anyhow!(
                    "Failed swapping staged SQLite snapshot '{}' into '{}': {err} ({rb})",
                    source_path.display(),
                    live_db_path.display()
                )));
            }
        }
    }

    Ok(pre_restore_backup_path)
}

/// Checks for a staged SQLite database restore (`<data_dir>/.marquee-db-restore.pending`)
/// before `DbPools::connect_and_migrate()` opens the live database.
pub async fn apply_staged_database_restore_if_pending(
    data_dir: &Path,
    backup_dir: &Path,
    database_url: &str,
) -> Result<Option<AppliedDbRestoreSummary>, CoreError> {
    let Some(live_db_raw) = marquee_db::pools::sqlite_path_from_url(database_url) else {
        return Ok(None);
    };
    let live_db_path = PathBuf::from(live_db_raw);
    let pending_path = data_dir.join(PENDING_DB_RESTORE_FILENAME);

    let pending_exists = {
        let p = pending_path.clone();
        tokio::task::spawn_blocking(move || match std::fs::symlink_metadata(&p) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                    Err(CoreError::validation(
                        format!(
                            "Pending database restore '{}' must be a regular non-symlink file",
                            p.display()
                        ),
                        Some("path"),
                    ))
                } else {
                    Ok(true)
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(CoreError::Internal(anyhow::anyhow!(
                "Failed inspecting pending database restore '{}': {err}",
                p.display()
            ))),
        })
        .await
        .map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "apply_staged_database_restore_if_pending inspect join failed: {e}"
            ))
        })??
    };

    if !pending_exists {
        return Ok(None);
    }

    validate_sqlite_snapshot_file(&pending_path).await?;
    checkpoint_live_wal_best_effort(&live_db_path).await;

    let data_dir_owned = data_dir.to_path_buf();
    let backup_dir_owned = backup_dir.to_path_buf();
    let live_db_owned = live_db_path.clone();
    let pending_for_swap = pending_path.clone();
    let summary = tokio::task::spawn_blocking(move || {
        let meta = read_staged_meta_from_dir(&data_dir_owned);
        let pre_restore_backup_path =
            swap_sqlite_database_file(&pending_for_swap, &live_db_owned, &backup_dir_owned, true)?;
        let _ = remove_dotfile_confined_if_exists(&data_dir_owned, PENDING_DB_RESTORE_META_FILENAME);
        let _ = sync_parent_dir(&data_dir_owned.join(PENDING_DB_RESTORE_META_FILENAME));
        Ok::<AppliedDbRestoreSummary, CoreError>(AppliedDbRestoreSummary {
            source_filename: meta.as_ref().map(|m| m.source_filename.clone()),
            staged_at: meta.as_ref().map(|m| m.staged_at),
            live_db_path: live_db_owned,
            pre_restore_backup_path,
        })
    })
    .await
    .map_err(|e| {
        CoreError::Internal(anyhow::anyhow!(
            "apply_staged_database_restore_if_pending swap join failed: {e}"
        ))
    })??;

    Ok(Some(summary))
}

/// Offline CLI restore helper (`marquee restore-db <snapshot_path>`).
pub async fn restore_sqlite_database_offline(
    data_dir: &Path,
    backup_dir: &Path,
    database_url: &str,
    snapshot_path: &Path,
) -> Result<AppliedDbRestoreSummary, CoreError> {
    let Some(live_db_raw) = marquee_db::pools::sqlite_path_from_url(database_url) else {
        return Err(CoreError::validation(
            "Offline `marquee restore-db` is only supported for file-backed SQLite databases; use pg_restore for PostgreSQL",
            Some("database_url"),
        ));
    };
    let live_db_path = PathBuf::from(live_db_raw);

    validate_sqlite_snapshot_file(snapshot_path).await?;

    let snap_same_as_live = {
        let s = snapshot_path.to_path_buf();
        let l = live_db_path.clone();
        tokio::task::spawn_blocking(move || {
            matches!(
                (std::fs::canonicalize(&s).ok(), std::fs::canonicalize(&l).ok()),
                (Some(sc), Some(lc)) if sc == lc
            )
        })
        .await
        .unwrap_or(false)
    };
    if snap_same_as_live {
        return Err(CoreError::validation(
            "Snapshot path must not be the active live SQLite database file itself",
            Some("snapshot_path"),
        ));
    }

    checkpoint_live_wal_best_effort(&live_db_path).await;

    let snapshot_owned = snapshot_path.to_path_buf();
    let data_dir_owned = data_dir.to_path_buf();
    let backup_dir_owned = backup_dir.to_path_buf();
    let live_db_owned = live_db_path.clone();

    tokio::task::spawn_blocking(move || {
        let pre_restore_backup_path =
            swap_sqlite_database_file(&snapshot_owned, &live_db_owned, &backup_dir_owned, false)?;
        let _ = remove_dotfile_confined_if_exists(&data_dir_owned, PENDING_DB_RESTORE_FILENAME);
        let _ = remove_dotfile_confined_if_exists(&data_dir_owned, PENDING_DB_RESTORE_META_FILENAME);

        let source_filename = snapshot_owned
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_string);
        Ok(AppliedDbRestoreSummary {
            source_filename,
            staged_at: None,
            live_db_path: live_db_owned,
            pre_restore_backup_path,
        })
    })
    .await
    .map_err(|e| {
        CoreError::Internal(anyhow::anyhow!(
            "restore_sqlite_database_offline join failed: {e}"
        ))
    })?
}
