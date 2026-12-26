//! SQLite snapshot integrity, schema identity, and adjacent-WAL validation.
//!
//! Owns [`verify_sqlite_magic_header`] and [`validate_sqlite_snapshot_file`].
//! Does *not* own staging/swapping (`db_restore/mod.rs`, `db_restore/swap.rs`).
//! Invariants: rejects symlinks, adjacent non-empty `-wal` sidecars, non-Marquee SeaORM DBs,
//! missing core tables, and unknown future migrations not present in `Migrator::migrations()`.

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};

use marquee_db::migration::{Migrator, MigratorTrait};
use sea_orm::sqlx::{Connection as _, Row as _, SqliteConnection, sqlite::SqliteConnectOptions};

use crate::error::CoreError;
use crate::media_fs::open_regular_file_nofollow;

const SQLITE_HEADER_MAGIC: &[u8; 16] = b"SQLite format 3\0";

pub(super) fn verify_sqlite_magic_header(file: &mut std::fs::File) -> Result<(), CoreError> {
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

/// Validates that `path` is a regular, non-symlink SQLite 3 file with no uncheckpointed `-wal`
/// sidecar that passes `PRAGMA quick_check(1)`, contains core Marquee tables, and contains only
/// known Marquee migrations in `seaql_migrations`.
pub async fn validate_sqlite_snapshot_file(path: &Path) -> Result<(), CoreError> {
    if path.to_str().is_some_and(|s| s.contains('\0'))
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
        verify_sqlite_magic_header(&mut file)?;

        // Reject adjacent non-empty `-wal` files because immutable validation & single-file
        // snapshot restore would silently drop uncheckpointed frames.
        let mut wal_os = path_for_header.as_os_str().to_os_string();
        wal_os.push("-wal");
        let wal_path = PathBuf::from(wal_os);
        if let Ok(wal_meta) = std::fs::symlink_metadata(&wal_path)
            && !wal_meta.file_type().is_symlink()
            && wal_meta.file_type().is_file()
            && wal_meta.len() > 0
        {
            return Err(CoreError::validation(
                "SQLite snapshot has an adjacent non-empty '-wal' file; checkpoint the snapshot cleanly before restoring",
                Some("filename"),
            ));
        }
        Ok::<(), CoreError>(())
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

    let mig_rows = match sea_orm::sqlx::query("SELECT version FROM seaql_migrations")
        .fetch_all(&mut conn)
        .await
    {
        Ok(rows) => rows,
        Err(_) => {
            let _ = conn.close().await;
            return Err(CoreError::validation(
                "SQLite file is not a valid Marquee database (missing seaql_migrations table)",
                Some("filename"),
            ));
        }
    };

    if mig_rows.is_empty() {
        let _ = conn.close().await;
        return Err(CoreError::validation(
            "SQLite file is not a valid Marquee database (seaql_migrations is empty)",
            Some("filename"),
        ));
    }

    let known_migrations: HashSet<String> = Migrator::migrations()
        .into_iter()
        .map(|m| m.name().to_string())
        .collect();
    for row in &mig_rows {
        let version: String = row.try_get(0).unwrap_or_default();
        if !known_migrations.contains(&version) {
            let _ = conn.close().await;
            return Err(CoreError::validation(
                format!(
                    "SQLite snapshot contains unrecognized or newer migration '{version}'; upgrade Marquee before restoring this snapshot"
                ),
                Some("filename"),
            ));
        }
    }

    let core_tables: Vec<String> = sea_orm::sqlx::query(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name IN ('settings', 'users', 'roles')",
    )
    .fetch_all(&mut conn)
    .await
    .map(|rows| {
        rows.into_iter()
            .filter_map(|r| r.try_get::<String, _>(0).ok())
            .collect()
    })
    .unwrap_or_default();
    let _ = conn.close().await;

    if core_tables.len() < 3 {
        return Err(CoreError::validation(
            "SQLite file is missing core Marquee tables (settings, users, roles)",
            Some("filename"),
        ));
    }

    Ok(())
}
