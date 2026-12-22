//! Safe staged SQLite database restore, snapshot integrity validation, and startup/offline swap.
//!
//! Owns [`StagedDbRestoreView`], [`AppliedDbRestoreSummary`], [`validate_sqlite_snapshot_file`],
//! `SystemService::{stage_database_restore, staged_database_restore, cancel_staged_database_restore}`,
//! [`apply_staged_database_restore_if_pending`], and [`restore_sqlite_database_offline`].
//! Does *not* own online `VACUUM INTO` snapshot creation or JSON settings restore (`backups/mod.rs`).
//! Invariants: never hot-overwrites an active WAL-mode SQLite file while `DbPools` has open
//! connections; verifies the 16-byte SQLite header, `PRAGMA quick_check(1)`, and
//! `seaql_migrations >= 1`; confines backup/staging access via `cap-std` / `O_NOFOLLOW` with
//! `0600` permissions, `sync_all`, and `sync_parent_dir`.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use sea_orm::sqlx::{Connection as _, Row as _, SqliteConnection, sqlite::SqliteConnectOptions};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::CoreError;
use crate::media_fs::{open_regular_file_nofollow, rename_noreplace, sync_parent_dir};

use super::super::{
    SystemService, open_confined_dir, open_confined_regular_file, validate_safe_filename,
};

pub const PENDING_DB_RESTORE_FILENAME: &str = ".marquee-db-restore.pending";
pub const PENDING_DB_RESTORE_META_FILENAME: &str = ".marquee-db-restore.meta.json";

const SQLITE_HEADER_MAGIC: &[u8; 16] = b"SQLite format 3\0";
const MAX_STAGED_META_BYTES: u64 = 8 * 1024;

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

fn verify_sqlite_magic_header(file: &mut std::fs::File) -> Result<(), CoreError> {
    let mut header = [0u8; 16];
    file.read_exact(&mut header).map_err(|_| {
        CoreError::validation(
            "File is too small or unreadable to be a valid SQLite 3 database snapshot",
            Some("filename"),
        )
    })?;
    if &header != SQLITE_HEADER_MAGIC {
        return Err(CoreError::validation(
            "File is not a valid SQLite 3 database snapshot (invalid header)",
            Some("filename"),
        ));
    }
    Ok(())
}

/// Validates that `path` is a regular, non-symlink SQLite 3 file that passes
/// `PRAGMA quick_check(1)` and contains a populated Marquee `seaql_migrations` table.
pub async fn validate_sqlite_snapshot_file(path: &Path) -> Result<(), CoreError> {
    if path
        .to_str()
        .is_some_and(|s| s.contains('\0'))
        || path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(CoreError::validation(
            "SQLite snapshot path must not contain '..' or NUL bytes",
            Some("filename"),
        ));
    }

    let path_for_header = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let mut file = open_regular_file_nofollow(&path_for_header).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                CoreError::NotFound(format!(
                    "SQLite snapshot '{}' not found",
                    path_for_header.display()
                ))
            } else {
                CoreError::validation(
                    format!(
                        "SQLite snapshot '{}' must be a readable regular non-symlink file: {e}",
                        path_for_header.display()
                    ),
                    Some("filename"),
                )
            }
        })?;
        verify_sqlite_magic_header(&mut file)
    })
    .await
    .map_err(|e| {
        CoreError::Internal(anyhow::anyhow!(
            "validate_sqlite_snapshot_file header check join failed: {e}"
        ))
    })??;

    let opts = SqliteConnectOptions::new()
        .filename(path)
        .read_only(true)
        .immutable(true);
    let mut conn = SqliteConnection::connect_with(&opts).await.map_err(|e| {
        CoreError::validation(
            format!("Unable to open SQLite snapshot read-only: {e}"),
            Some("filename"),
        )
    })?;

    let quick_check = sea_orm::sqlx::query("PRAGMA quick_check(1)")
        .fetch_one(&mut conn)
        .await;
    let check_result: String = match quick_check {
        Ok(row) => row.try_get(0).map_err(|e| {
            CoreError::validation(
                format!("SQLite integrity check returned unexpected format: {e}"),
                Some("filename"),
            )
        })?,
        Err(e) => {
            let _ = conn.close().await;
            return Err(CoreError::validation(
                format!("SQLite integrity check failed: {e}"),
                Some("filename"),
            ));
        }
    };
    if !check_result.eq_ignore_ascii_case("ok") {
        let _ = conn.close().await;
        return Err(CoreError::validation(
            format!("SQLite snapshot failed integrity check: {check_result}"),
            Some("filename"),
        ));
    }

    let mig_query = sea_orm::sqlx::query("SELECT COUNT(*) FROM seaql_migrations")
        .fetch_one(&mut conn)
        .await;
    let mig_count: i64 = match mig_query {
        Ok(row) => row.try_get(0).unwrap_or(0),
        Err(_) => {
            let _ = conn.close().await;
            return Err(CoreError::validation(
                "SQLite file is not a valid Marquee database (missing seaql_migrations table)",
                Some("filename"),
            ));
        }
    };
    let _ = conn.close().await;

    if mig_count < 1 {
        return Err(CoreError::validation(
            "SQLite file is not a valid Marquee database (seaql_migrations is empty)",
            Some("filename"),
        ));
    }

    Ok(())
}

fn read_staged_meta_from_dir(data_dir: &Path) -> Option<StagedDbRestoreView> {
    let cap_dir = open_confined_dir(data_dir, "Data").ok()?;
    let sym = cap_dir.symlink_metadata(PENDING_DB_RESTORE_META_FILENAME).ok()?;
    if sym.file_type().is_symlink() || !sym.file_type().is_file() {
        return None;
    }
    let std_file = cap_dir.open(PENDING_DB_RESTORE_META_FILENAME).ok()?.into_std();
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

fn remove_dotfile_confined_if_exists(dir: &Path, filename: &str) -> Result<(), CoreError> {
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

fn tighten_fd_0600(file: &std::fs::File) {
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

/// If `<live_db_path>-wal` exists and is non-empty (e.g. after an unclean `SIGKILL`/OOM),
/// runs a best-effort `PRAGMA wal_checkpoint(TRUNCATE)` so committed WAL frames are folded into
/// the main SQLite file before it is moved to the pre-restore safety backup.
async fn checkpoint_live_wal_best_effort(live_db_path: &Path) {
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
            if let Err(err) = sea_orm::sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
                .execute(&mut conn)
                .await
            {
                tracing::warn!(
                    path = %live_db_path.display(),
                    error = %err,
                    "best-effort pre-restore SQLite WAL checkpoint failed; proceeding with swap"
                );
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

fn swap_sqlite_database_file(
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

    // 0. Pre-stage a 0600 synced copy inside `live_parent` before touching `live_db_path` whenever
    //    preserving `source_path` (`move_source == false`) or crossing filesystems. For same-device
    //    moves, verify & tighten `source_path` via `O_NOFOLLOW` FD first so read/symlink errors
    //    fail harmlessly before `live_db_path` is moved.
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

    // 1. Move existing live SQLite DB into backup_dir as a pre-restore safety net.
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

    // 2. Remove stale -wal, -shm, and -journal sidecars so SQLite never replays old frames
    //    onto the restored database file.
    if let Err(err) = remove_sqlite_sidecars(live_db_path) {
        let rb = rollback_pre_restore_best_effort(pre_restore_backup_path.as_deref(), live_db_path);
        return Err(CoreError::Internal(anyhow::anyhow!(
            "{err}; {rb}"
        )));
    }

    // 3. Atomically rename the pre-staged temp file (or same-FS staged snapshot) onto `live_db_path`.
    //    On failure, attempt best-effort rollback of `pre_restore_backup_path` back to `live_db_path`.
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
                if let Err(copy_err) = copy_to_0600_temp_and_replace(source_path, live_db_path, false)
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
///
/// If present on a file-backed SQLite installation, re-verifies the snapshot, moves the existing
/// live database to `<backup_dir>/marquee-db-pre-restore-<YYYYMMDD-HHMMSS>.sqlite` (`0600`),
/// deletes stale `-wal`/`-shm`/`-journal` sidecars, swaps the staged snapshot into place, and
/// removes the staging metadata sidecar.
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

    // Re-verify SQLite header, integrity, and Marquee schema before replacing the live DB.
    validate_sqlite_snapshot_file(&pending_path).await?;
    // Fold any uncheckpointed WAL frames (e.g. after SIGKILL/OOM) into the live DB before backup.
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
///
/// Validates `snapshot_path`, backs up the current live SQLite database into `backup_dir`,
/// removes stale `-wal`/`-shm`/`-journal` sidecars, copies `snapshot_path` atomically into the
/// live database location (leaving `snapshot_path` intact), and clears any pending staged restore.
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

    // Fold any uncheckpointed WAL frames (e.g. after SIGKILL/OOM) into the live DB before backup.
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

impl SystemService {
    /// Validates a `.sqlite` snapshot inside `backup_dir` and stages it atomically to
    /// `<data_dir>/.marquee-db-restore.pending` (plus `.marquee-db-restore.meta.json`) to be
    /// swapped into place safely on the next restart before `DbPools` opens.
    pub async fn stage_database_restore(
        &self,
        filename: &str,
    ) -> Result<StagedDbRestoreView, CoreError> {
        if self.db.engine() != marquee_db::DbEngine::Sqlite {
            return Err(CoreError::validation(
                "Staged SQLite database restore is only available on SQLite backends; use pg_restore for PostgreSQL",
                None::<&str>,
            ));
        }
        let safe = validate_safe_filename(filename)?;
        if !safe.ends_with(".sqlite") {
            return Err(CoreError::validation(
                "Database restore snapshot filename must end with .sqlite",
                Some("filename"),
            ));
        }

        let backup_dir = self.backup_dir.clone();
        let data_dir = self.data_dir.clone();
        let safe_for_copy = safe.clone();

        // Copy through a capability-confined FD into a private 0600 staging temp file first so
        // validation and final atomic rename inspect the exact immutable bytes (zero TOCTOU).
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

        // Validate full SQLite integrity + Marquee schema on the staged copy; if invalid,
        // `tmp_path` drops and unlinks automatically.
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

            // Write and atomically publish metadata first so `.pending` never appears without meta.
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
            let staged_at = std::fs::metadata(data_dir.join(PENDING_DB_RESTORE_FILENAME))
                .ok()
                .and_then(|m| m.modified().ok())
                .map(DateTime::<Utc>::from)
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::Utc;
    use sea_orm::sqlx::{Connection as _, SqliteConnection, sqlite::SqliteConnectOptions};
    use tempfile::TempDir;

    use super::*;
    use crate::{ConfigStore, SecretKey, SecretKeySource, SettingsService};

    #[tokio::test]
    async fn validate_sqlite_snapshot_file_accepts_valid_and_rejects_bad_inputs() {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("valid.sqlite");
        let url = marquee_db::pools::sqlite_url_for_path(&db_path);
        let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
        let key = Arc::new(SecretKey::ephemeral_for_tests());
        let cfg = ConfigStore::new(pools.clone(), key);
        let settings = SettingsService::new(
            cfg.clone(),
            marquee_integrations::http::HttpClientFactory::new_default(),
        );
        let sys = SystemService::new(
            pools.clone(),
            cfg,
            settings,
            Utc::now(),
            SecretKeySource::Ephemeral,
            dir.path().to_path_buf(),
        );
        let snap = sys.create_database_backup(Some("valid")).await.unwrap();
        let snap_path = sys.backup_dir().join(&snap.filename);

        // 1. Valid Marquee SQLite snapshot passes.
        validate_sqlite_snapshot_file(&snap_path)
            .await
            .expect("valid Marquee DB snapshot must pass validation");

        // 2. Random / non-SQLite bytes rejected.
        let random_path = dir.path().join("random.sqlite");
        std::fs::write(&random_path, b"not a sqlite file at all, just random bytes").unwrap();
        assert!(
            matches!(
                validate_sqlite_snapshot_file(&random_path).await,
                Err(CoreError::Validation { .. })
            ),
            "random bytes must be rejected"
        );

        // 3. Valid SQLite 3 database without Marquee seaql_migrations table rejected.
        let non_marquee_path = dir.path().join("other.sqlite");
        let opts = SqliteConnectOptions::new()
            .filename(&non_marquee_path)
            .create_if_missing(true);
        let mut conn = SqliteConnection::connect_with(&opts).await.unwrap();
        sea_orm::sqlx::query("CREATE TABLE unrelated (id INTEGER PRIMARY KEY)")
            .execute(&mut conn)
            .await
            .unwrap();
        conn.close().await.unwrap();
        assert!(
            matches!(
                validate_sqlite_snapshot_file(&non_marquee_path).await,
                Err(CoreError::Validation { .. })
            ),
            "non-Marquee SQLite DB must be rejected"
        );

        // 4. Symlink pointing to a valid Marquee DB rejected.
        #[cfg(unix)]
        {
            let link_path = dir.path().join("symlink.sqlite");
            std::os::unix::fs::symlink(&snap_path, &link_path).unwrap();
            assert!(
                matches!(
                    validate_sqlite_snapshot_file(&link_path).await,
                    Err(CoreError::Validation { .. })
                ),
                "symlink snapshot must be rejected"
            );
        }

        pools.close_gracefully().await;
    }

    #[tokio::test]
    async fn staged_restore_startup_swap_and_offline_restore_preserve_data_and_clean_sidecars() {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("marquee.sqlite");
        let url = marquee_db::pools::sqlite_url_for_path(&db_path);
        let key = Arc::new(SecretKey::ephemeral_for_tests());

        // 1. Boot DB, set instance_name = "Restored Original", take snapshot, then mutate live DB.
        let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
        let cfg = ConfigStore::new(pools.clone(), key.clone());
        let settings = SettingsService::new(
            cfg.clone(),
            marquee_integrations::http::HttpClientFactory::new_default(),
        );
        let mut gen_before = settings.get_general().await.unwrap();
        gen_before.instance_name = "Restored Original".to_string();
        settings.update_general(gen_before).await.unwrap();

        let sys = SystemService::new(
            pools.clone(),
            cfg.clone(),
            settings.clone(),
            Utc::now(),
            SecretKeySource::Ephemeral,
            dir.path().to_path_buf(),
        );
        let snap = sys.create_database_backup(Some("golden")).await.unwrap();

        let mut gen_after = settings.get_general().await.unwrap();
        gen_after.instance_name = "Mutated After Snapshot".to_string();
        settings.update_general(gen_after).await.unwrap();
        assert_eq!(
            settings.get_general().await.unwrap().instance_name,
            "Mutated After Snapshot"
        );

        // 2. Stage and cancel verifies clean removal; then re-stage for startup swap.
        assert!(sys.staged_database_restore().await.is_none());
        let staged = sys.stage_database_restore(&snap.filename).await.unwrap();
        assert_eq!(staged.source_filename, snap.filename);
        assert_eq!(
            sys.staged_database_restore().await.as_ref().map(|s| s.source_filename.as_str()),
            Some(snap.filename.as_str())
        );
        sys.cancel_staged_database_restore().await.unwrap();
        assert!(sys.staged_database_restore().await.is_none());
        assert!(!dir.path().join(PENDING_DB_RESTORE_FILENAME).exists());
        assert!(!dir.path().join(PENDING_DB_RESTORE_META_FILENAME).exists());

        let _staged = sys.stage_database_restore(&snap.filename).await.unwrap();
        pools.close_gracefully().await;

        // Seed stale -wal, -shm, and -journal files to verify startup swap removes them.
        let wal_path = dir.path().join("marquee.sqlite-wal");
        let shm_path = dir.path().join("marquee.sqlite-shm");
        let journal_path = dir.path().join("marquee.sqlite-journal");
        std::fs::write(&wal_path, b"stale-wal-bytes").unwrap();
        std::fs::write(&shm_path, b"stale-shm-bytes").unwrap();
        std::fs::write(&journal_path, b"stale-journal-bytes").unwrap();

        // 3. Apply staged startup swap before reopening DbPools.
        let applied = apply_staged_database_restore_if_pending(
            dir.path(),
            sys.backup_dir(),
            &url,
        )
        .await
        .unwrap()
        .expect("staged restore should have been applied");

        assert_eq!(applied.source_filename.as_deref(), Some(snap.filename.as_str()));
        let pre_restore = applied
            .pre_restore_backup_path
            .expect("pre-restore safety backup should be created");
        assert!(pre_restore.is_file());
        assert!(
            pre_restore
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("marquee-db-pre-restore-")
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let pre_mode = std::fs::symlink_metadata(&pre_restore).unwrap().permissions().mode() & 0o777;
            let live_mode = std::fs::symlink_metadata(&db_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(pre_mode, 0o600);
            assert_eq!(live_mode, 0o600);
        }
        assert!(!wal_path.exists(), "stale -wal must be removed");
        assert!(!shm_path.exists(), "stale -shm must be removed");
        assert!(!journal_path.exists(), "stale -journal must be removed");
        assert!(!dir.path().join(PENDING_DB_RESTORE_FILENAME).exists());
        assert!(!dir.path().join(PENDING_DB_RESTORE_META_FILENAME).exists());

        // 4. Reopen DB and verify original snapshot rows are intact!
        let pools2 = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
        let cfg2 = ConfigStore::new(pools2.clone(), key.clone());
        let settings2 = SettingsService::new(
            cfg2,
            marquee_integrations::http::HttpClientFactory::new_default(),
        );
        assert_eq!(
            settings2.get_general().await.unwrap().instance_name,
            "Restored Original"
        );
        pools2.close_gracefully().await;

        // 5. Offline CLI restore from the pre-restore safety backup restores "Mutated After Snapshot"
        //    without deleting the source snapshot file.
        let offline = restore_sqlite_database_offline(dir.path(), sys.backup_dir(), &url, &pre_restore)
            .await
            .unwrap();
        assert!(pre_restore.is_file(), "offline restore must not delete source snapshot");
        assert!(offline.pre_restore_backup_path.is_some());

        let pools3 = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
        let cfg3 = ConfigStore::new(pools3.clone(), key);
        let settings3 = SettingsService::new(
            cfg3,
            marquee_integrations::http::HttpClientFactory::new_default(),
        );
        assert_eq!(
            settings3.get_general().await.unwrap().instance_name,
            "Mutated After Snapshot"
        );
        pools3.close_gracefully().await;
    }

    #[test]
    fn swap_sqlite_database_file_leaves_live_db_intact_when_staging_fails() {
        let dir = TempDir::new().unwrap();
        let backup_dir = dir.path().join("backups");
        let live_db = dir.path().join("marquee.sqlite");
        let original_bytes = b"live-db-bytes-must-survive";
        std::fs::write(&live_db, original_bytes).unwrap();

        let missing_src = dir.path().join("does-not-exist.sqlite");
        for move_source in [false, true] {
            let res = swap_sqlite_database_file(&missing_src, &live_db, &backup_dir, move_source);
            assert!(
                res.is_err(),
                "swap with missing source (move_source={move_source}) must fail"
            );
            assert_eq!(
                std::fs::read(&live_db).unwrap(),
                original_bytes,
                "live DB must remain intact when staging fails (move_source={move_source})"
            );
            assert!(
                !backup_dir.exists()
                    || std::fs::read_dir(&backup_dir).unwrap().next().is_none(),
                "no pre-restore backup should be created when staging fails"
            );
        }

        #[cfg(unix)]
        {
            let target = dir.path().join("real.sqlite");
            std::fs::write(&target, b"replacement").unwrap();
            let sym_src = dir.path().join("link.sqlite");
            std::os::unix::fs::symlink(&target, &sym_src).unwrap();
            for move_source in [false, true] {
                let res = swap_sqlite_database_file(&sym_src, &live_db, &backup_dir, move_source);
                assert!(
                    res.is_err(),
                    "swap with symlink source (move_source={move_source}) must fail"
                );
                assert_eq!(
                    std::fs::read(&live_db).unwrap(),
                    original_bytes,
                    "live DB must remain intact when symlink source is rejected"
                );
            }
        }
    }

    #[tokio::test]
    async fn checkpoint_live_wal_preserves_uncheckpointed_rows_in_pre_restore_backup() {
        use sea_orm::sqlx::sqlite::SqliteJournalMode;

        let dir = TempDir::new().unwrap();
        let backup_dir = dir.path().join("backups");
        let live_db = dir.path().join("marquee.sqlite");

        // Create a WAL-mode DB with autocheckpoint disabled and leave committed data in -wal.
        let opts = SqliteConnectOptions::new()
            .filename(&live_db)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .pragma("wal_autocheckpoint", "0");
        let mut writer = SqliteConnection::connect_with(&opts).await.unwrap();
        // Hold a second connection open while closing writer so SQLite doesn't auto-checkpoint on last close.
        let reader_opts = SqliteConnectOptions::new()
            .filename(&live_db)
            .read_only(true);
        let reader = SqliteConnection::connect_with(&reader_opts).await.unwrap();

        sea_orm::sqlx::query("CREATE TABLE wal_probe (val TEXT NOT NULL)")
            .execute(&mut writer)
            .await
            .unwrap();
        sea_orm::sqlx::query("INSERT INTO wal_probe (val) VALUES ('uncheckpointed-row')")
            .execute(&mut writer)
            .await
            .unwrap();

        // Drop connections abruptly without running a TRUNCATE checkpoint, simulating crash/SIGKILL.
        drop(writer);
        drop(reader);

        let wal_path = dir.path().join("marquee.sqlite-wal");
        if !wal_path.exists() || std::fs::metadata(&wal_path).unwrap().len() == 0 {
            // Even if SQLite chose to checkpoint on drop in this environment, verify checkpoint helper is safe.
            checkpoint_live_wal_best_effort(&live_db).await;
            return;
        }

        // Run best-effort WAL checkpoint before swapping live DB into pre-restore safety backup.
        checkpoint_live_wal_best_effort(&live_db).await;

        let replacement = dir.path().join("replacement.sqlite");
        std::fs::write(&replacement, b"SQLite format 3\0").unwrap();
        let pre_restore = swap_sqlite_database_file(&replacement, &live_db, &backup_dir, false)
            .unwrap()
            .expect("pre-restore backup should be created");

        // Verify the standalone pre-restore backup file (with no -wal sidecar) retains the row!
        let verify_opts = SqliteConnectOptions::new()
            .filename(&pre_restore)
            .read_only(true)
            .immutable(true);
        let mut verify_conn = SqliteConnection::connect_with(&verify_opts).await.unwrap();
        let row = sea_orm::sqlx::query("SELECT val FROM wal_probe")
            .fetch_one(&mut verify_conn)
            .await
            .unwrap();
        let val: String = row.try_get(0).unwrap();
        assert_eq!(val, "uncheckpointed-row");
        let _ = verify_conn.close().await;
    }
}
