//! Dual SQLite + PostgreSQL connection pools with compile-time `ReadDb` separation.
//!
//! Owns [`DbPools`], [`ReadDb`], [`DbEngine`], `connect_and_migrate`, `vacuum_into_sqlite`,
//! `health_check`, and `checkpoint`/`close_gracefully`, re-exporting transaction/lock helpers
//! (`tx`) and SQLite filesystem helpers (`sqlite_fs`).
//! Does *not* own SeaORM entities (`entities/`), migrations (`migration/`), or domain policies
//! (`marquee-core`).

use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use sea_orm::{
    ConnectionTrait, DatabaseBackend, DatabaseConnection, SqlxPostgresConnector, SqlxSqliteConnector,
    Statement,
    sqlx::ConnectOptions as SqlxConnectOptions,
    sqlx::Connection as _,
    sqlx::SqliteConnection,
    sqlx::postgres::{PgConnectOptions, PgConnection, PgPoolOptions},
    sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
};
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::migration::{Migrator, MigratorTrait};

mod sqlite_fs;
#[cfg(test)]
mod tests;
mod tx;

pub use sqlite_fs::{sqlite_path_from_url, sqlite_url_for_path};
use sqlite_fs::{
    detect_sqlite_network_fs, ensure_sqlite_parent_dir, precreate_sqlite_file_0600,
    strip_ascii_prefix, tighten_sqlite_file_0600, tighten_sqlite_sidecar_files_0600,
};
pub use tx::{
    PgLockExt, acquire_tx_advisory_lock_key, acquire_tx_advisory_locks, is_transient_db_err,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum DbEngine {
    Sqlite,
    Postgres,
}

impl DbEngine {
    pub fn from_backend(backend: DatabaseBackend) -> Self {
        match backend {
            DatabaseBackend::Postgres => Self::Postgres,
            _ => Self::Sqlite,
        }
    }
}

/// Read-only database handle passed to query repositories and HTTP `GET` handlers
/// so accidental writes during reads are prevented at compile time.
#[derive(Clone, Copy)]
pub struct ReadDb<'a>(pub(crate) &'a DatabaseConnection);

impl<'a> ReadDb<'a> {
    pub fn conn(&self) -> &'a DatabaseConnection {
        self.0
    }
}

const DEFAULT_SQLITE_MMAP_SIZE: u64 = 134_217_728;
const DEFAULT_SQLITE_JOURNAL_SIZE_LIMIT: i64 = 67_108_864;
const DEFAULT_PG_MAX_CONNECTIONS: u32 = 20;
const MIN_PG_MAX_CONNECTIONS: u32 = 2;
const MAX_PG_MAX_CONNECTIONS: u32 = 100;
/// Deterministic 64-bit PostgreSQL session advisory lock key (`"MQ_MIGRA"`) serializing
/// startup migrations and default seeding when multiple processes connect concurrently.
const PG_STARTUP_MIGRATION_LOCK_KEY: i64 = 0x4d51_5f4d_4947_5241;

#[derive(Clone)]
pub struct DbPools {
    reader: DatabaseConnection,
    writer: DatabaseConnection,
    engine: DbEngine,
    is_in_memory_sqlite: bool,
    sqlite_url: Option<String>,
    sqlite_network_fs_type: Option<String>,
    sqlite_network_fs_warning: Option<String>,
}

impl DbPools {
    pub fn engine(&self) -> DbEngine {
        self.engine
    }

    pub fn read(&self) -> ReadDb<'_> {
        ReadDb(&self.reader)
    }

    /// Returns `true` when backed by an in-memory SQLite database (`:memory:` / `mode=memory`).
    pub fn is_in_memory_sqlite(&self) -> bool {
        self.is_in_memory_sqlite
    }

    /// Returns the detected network/remote filesystem type (e.g. `"nfs4"`, `"cifs"`) when
    /// SQLite is opened on a network mount, or `None` for local filesystems / PostgreSQL.
    pub fn sqlite_network_fs_type(&self) -> Option<&str> {
        self.sqlite_network_fs_type.as_deref()
    }

    /// Returns a human-readable health warning when SQLite resides on a network/FUSE filesystem.
    pub fn sqlite_network_fs_warning(&self) -> Option<&str> {
        self.sqlite_network_fs_warning.as_deref()
    }

    /// Creates a consistent, defragmented online snapshot of a SQLite database using
    /// `VACUUM INTO ?` without interrupting concurrent readers or copying live `-wal`/`-shm` files.
    ///
    /// For file-backed SQLite databases this opens a short-lived dedicated WAL-snapshot connection
    /// so large backups never stall or starve the single-connection writer pool.
    /// On Unix, callers should place `dest_path` inside a `0700` directory because `VACUUM INTO`
    /// creates the file under the process umask before this method tightens it to `0600`.
    /// Returns an error on PostgreSQL backends (operators should use `pg_dump`) or if `dest_path`
    /// already exists or is a symlink.
    pub async fn vacuum_into_sqlite(&self, dest_path: &Path) -> Result<()> {
        if self.engine != DbEngine::Sqlite {
            bail!("VACUUM INTO is only supported on SQLite backends");
        }
        let dest_str = dest_path
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("SQLite backup path must be valid UTF-8"))?;
        if dest_str.contains('\0') {
            bail!("SQLite backup path must not contain NUL bytes");
        }
        if dest_path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            bail!("SQLite backup path must not contain parent-directory ('..') components");
        }
        match tokio::fs::symlink_metadata(dest_path).await {
            Ok(_) => bail!("SQLite backup destination already exists or is a symlink"),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(err).with_context(|| {
                    format!(
                        "Failed to inspect SQLite backup destination '{}'",
                        dest_path.display()
                    )
                });
            }
        }
        if !self.is_in_memory_sqlite
            && let Some(ref url) = self.sqlite_url
        {
            let mut opts = SqliteConnectOptions::from_str(url)
                .context("Invalid SQLite database URL for VACUUM INTO snapshot")?
                .read_only(false)
                .create_if_missing(false)
                .busy_timeout(Duration::from_secs(30));
            opts = SqlxConnectOptions::disable_statement_logging(opts);
            let mut conn = SqliteConnection::connect_with(&opts)
                .await
                .context("Failed to open dedicated SQLite snapshot connection for VACUUM INTO")?;
            let res = sea_orm::sqlx::query("VACUUM INTO ?")
                .bind(dest_str)
                .execute(&mut conn)
                .await
                .with_context(|| format!("SQLite VACUUM INTO '{}' failed", dest_path.display()));
            let _ = conn.close().await;
            res?;
            tighten_sqlite_file_0600(dest_path).await;
            return Ok(());
        }
        self.writer
            .execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Sqlite,
                "VACUUM INTO ?",
                [dest_str.into()],
            ))
            .await
            .with_context(|| format!("SQLite VACUUM INTO '{}' failed", dest_path.display()))?;
        tighten_sqlite_file_0600(dest_path).await;
        Ok(())
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn writer_conn(&self) -> &DatabaseConnection {
        &self.writer
    }

    /// Connect to SQLite or PostgreSQL and apply pending migrations.
    /// Default roles, settings, and job schedules are seeded later by `marquee-core::bootstrap`.
    pub async fn connect_and_migrate(database_url: &str) -> Result<Self> {
        let trimmed = database_url.trim();
        let lower = trimmed.to_ascii_lowercase();
        let is_sqlite = lower.starts_with("sqlite:");
        let is_postgres = lower.starts_with("postgres://") || lower.starts_with("postgresql://");

        if !is_sqlite && !is_postgres {
            bail!(
                "Unsupported database URL scheme (expected sqlite: or postgres:// / postgresql://)"
            );
        }

        if is_sqlite {
            let (effective_url, is_memory, can_split_memory_reader) =
                normalize_sqlite_url(trimmed);
            let mut sqlite_network_fs_type = None;
            let mut sqlite_network_fs_warning = None;
            if !is_memory {
                ensure_sqlite_parent_dir(&effective_url).await?;
                if let Some(db_path) = sqlite_path_from_url(&effective_url) {
                    precreate_sqlite_file_0600(Path::new(&db_path)).await;
                    if let Some(fs_type) = detect_sqlite_network_fs(Path::new(&db_path)) {
                        let warning = format!(
                            "SQLite database resides on a network filesystem ({fs_type}); WAL locking over network shares risks lock errors or corruption. Move CONFIG_DIR/DATABASE_URL to local storage or switch to PostgreSQL. SQLite mmap has been disabled automatically (mmap_size=0); override with MARQUEE_SQLITE_MMAP_SIZE if needed."
                        );
                        tracing::warn!(
                            fs_type = %fs_type,
                            db_path = %db_path,
                            "{warning}"
                        );
                        sqlite_network_fs_type = Some(fs_type);
                        sqlite_network_fs_warning = Some(warning);
                    }
                }
            }

            let mmap_size = resolve_sqlite_mmap_size(
                std::env::var("MARQUEE_SQLITE_MMAP_SIZE").ok().as_deref(),
                sqlite_network_fs_type.is_some(),
            );
            let mmap_size_str = mmap_size.to_string();

            let mut writer_opts = SqliteConnectOptions::from_str(&effective_url)
                .context("Invalid SQLite database URL")?
                .read_only(false)
                .create_if_missing(true)
                .journal_mode(SqliteJournalMode::Wal)
                .synchronous(SqliteSynchronous::Normal)
                .foreign_keys(true)
                .busy_timeout(Duration::from_secs(15))
                .pragma("cache_size", "-32000")
                .pragma("temp_store", "MEMORY")
                .pragma(
                    "journal_size_limit",
                    DEFAULT_SQLITE_JOURNAL_SIZE_LIMIT.to_string(),
                )
                .pragma("mmap_size", mmap_size_str.clone());
            writer_opts = SqlxConnectOptions::disable_statement_logging(writer_opts);

            let writer_pool = SqlitePoolOptions::new()
                .max_connections(1)
                .min_connections(1)
                .acquire_timeout(Duration::from_secs(15))
                .idle_timeout(None)
                .max_lifetime(None)
                .connect_with(writer_opts)
                .await
                .context("Failed to connect SQLite writer pool")?;

            let writer = SqlxSqliteConnector::from_sqlx_sqlite_pool(writer_pool);

            Migrator::up(&writer, None)
                .await
                .context("Failed to run SQLite migrations")?;

            let reader = if is_memory && !can_split_memory_reader {
                writer.clone()
            } else {
                // Connect the read-only pool AFTER migrations create the DB file / schema.
                let mut reader_opts = SqliteConnectOptions::from_str(&effective_url)
                    .context("Invalid SQLite reader URL")?
                    .foreign_keys(true)
                    .busy_timeout(Duration::from_secs(15))
                    .pragma("query_only", "ON")
                    .pragma("cache_size", "-32000")
                    .pragma("temp_store", "MEMORY")
                    .pragma("mmap_size", mmap_size_str);
                if !is_memory {
                    reader_opts = reader_opts.read_only(true);
                }
                reader_opts = SqlxConnectOptions::disable_statement_logging(reader_opts);

                let reader_pool = SqlitePoolOptions::new()
                    .max_connections(if is_memory { 4 } else { 8 })
                    .min_connections(1)
                    .acquire_timeout(Duration::from_secs(15))
                    .idle_timeout(if is_memory {
                        None
                    } else {
                        Some(Duration::from_secs(600))
                    })
                    .max_lifetime(None)
                    .connect_with(reader_opts)
                    .await
                    .context("Failed to connect SQLite reader pool")?;

                SqlxSqliteConnector::from_sqlx_sqlite_pool(reader_pool)
            };

            if !is_memory
                && let Some(db_path) = sqlite_path_from_url(&effective_url)
            {
                tighten_sqlite_sidecar_files_0600(Path::new(&db_path)).await;
            }

            let pools = Self {
                reader,
                writer,
                engine: DbEngine::Sqlite,
                is_in_memory_sqlite: is_memory,
                sqlite_url: (!is_memory).then_some(effective_url),
                sqlite_network_fs_type,
                sqlite_network_fs_warning,
            };

            tracing::info!(engine = ?pools.engine, "database connected and migrated");
            Ok(pools)
        } else {
            // Parse with sqlx directly (never via SeaORM ConnectOptions::new(url)) so raw
            // DATABASE_URL credentials cannot leak into trace spans or parse error strings.
            let max_connections = resolve_pg_max_connections(
                std::env::var("MARQUEE_DB_MAX_CONNECTIONS").ok().as_deref(),
            );
            let (writer_max_connections, reader_max_connections) =
                split_pg_pool_budget(max_connections);
            let mut lock_opts = PgConnectOptions::from_str(trimmed)
                .map_err(|_| {
                    anyhow::anyhow!(
                        "Invalid PostgreSQL database URL (credentials redacted; verify scheme, host, port, and percent-encoding)"
                    )
                })?
                .application_name("marquee-migrate")
                .options([("idle_in_transaction_session_timeout", "60000")]);
            lock_opts = SqlxConnectOptions::disable_statement_logging(lock_opts);

            let mut writer_opts = PgConnectOptions::from_str(trimmed)
                .map_err(|_| {
                    anyhow::anyhow!(
                        "Invalid PostgreSQL database URL (credentials redacted; verify scheme, host, port, and percent-encoding)"
                    )
                })?
                .application_name("marquee")
                .options([
                    ("lock_timeout", "10000"),
                    ("idle_in_transaction_session_timeout", "60000"),
                    ("statement_timeout", "120000"),
                ]);
            writer_opts = SqlxConnectOptions::disable_statement_logging(writer_opts);

            let mut reader_opts = PgConnectOptions::from_str(trimmed)
                .map_err(|_| {
                    anyhow::anyhow!(
                        "Invalid PostgreSQL database URL (credentials redacted; verify scheme, host, port, and percent-encoding)"
                    )
                })?
                .application_name("marquee")
                .options([
                    ("default_transaction_read_only", "on"),
                    ("idle_in_transaction_session_timeout", "30000"),
                    ("statement_timeout", "60000"),
                ]);
            reader_opts = SqlxConnectOptions::disable_statement_logging(reader_opts);

            // Serialize startup migrations across processes on a dedicated non-pooled connection
            // without the 10s writer `lock_timeout`. Dropping/closing the connection always
            // releases the session advisory lock without poisoning `writer_pool`.
            let mut lock_conn = PgConnection::connect_with(&lock_opts)
                .await
                .context("Failed to open PostgreSQL migration advisory lock connection")?;
            sea_orm::sqlx::query("SELECT pg_advisory_lock($1)")
                .bind(PG_STARTUP_MIGRATION_LOCK_KEY)
                .execute(&mut lock_conn)
                .await
                .context("Failed to acquire PostgreSQL startup migration advisory lock")?;

            let migrate_res = async {
                let writer_pool = PgPoolOptions::new()
                    .max_connections(writer_max_connections)
                    .min_connections(1)
                    .acquire_timeout(Duration::from_secs(10))
                    .idle_timeout(Some(Duration::from_secs(300)))
                    .max_lifetime(Some(Duration::from_secs(1800)))
                    .test_before_acquire(false)
                    .connect_with(writer_opts)
                    .await
                    .context("Failed to connect to PostgreSQL database")?;

                let writer = SqlxPostgresConnector::from_sqlx_postgres_pool(writer_pool);

                Migrator::up(&writer, None)
                    .await
                    .context("Failed to run PostgreSQL migrations")?;

                let reader_pool = PgPoolOptions::new()
                    .max_connections(reader_max_connections)
                    .min_connections(1)
                    .acquire_timeout(Duration::from_secs(10))
                    .idle_timeout(Some(Duration::from_secs(300)))
                    .max_lifetime(Some(Duration::from_secs(1800)))
                    .test_before_acquire(false)
                    .connect_with(reader_opts)
                    .await
                    .context("Failed to connect to PostgreSQL read-only pool")?;

                let reader = SqlxPostgresConnector::from_sqlx_postgres_pool(reader_pool);

                let pools = Self {
                    reader,
                    writer,
                    engine: DbEngine::Postgres,
                    is_in_memory_sqlite: false,
                    sqlite_url: None,
                    sqlite_network_fs_type: None,
                    sqlite_network_fs_warning: None,
                };
                Ok::<Self, anyhow::Error>(pools)
            }
            .await;

            let _ = sea_orm::sqlx::query("SELECT pg_advisory_unlock($1)")
                .bind(PG_STARTUP_MIGRATION_LOCK_KEY)
                .execute(&mut lock_conn)
                .await;
            let _ = lock_conn.close().await;

            let pools = migrate_res?;
            tracing::info!(
                engine = ?pools.engine,
                max_connections,
                writer_max_connections,
                reader_max_connections,
                "database connected and migrated"
            );
            Ok(pools)
        }
    }

    pub async fn health_check(&self) -> Result<DbEngine> {
        let backend = self.reader.get_database_backend();
        self.reader
            .execute_raw(Statement::from_string(backend, "SELECT 1"))
            .await
            .context("Database reader health check query failed")?;
        self.writer
            .execute_raw(Statement::from_string(backend, "SELECT 1"))
            .await
            .context("Database writer health check query failed")?;
        Ok(DbEngine::from_backend(backend))
    }

    async fn checkpoint_with_mode(&self, mode: &str) {
        if self.engine == DbEngine::Sqlite && !self.is_in_memory_sqlite {
            let backend = self.writer.get_database_backend();
            if let Err(err) = self
                .writer
                .execute_raw(Statement::from_string(backend, "PRAGMA optimize;"))
                .await
            {
                tracing::debug!(error = ?err, "sqlite PRAGMA optimize skipped");
            }
            match self
                .writer
                .query_one_raw(Statement::from_string(
                    backend,
                    format!("PRAGMA wal_checkpoint({mode});"),
                ))
                .await
            {
                Ok(Some(row)) => {
                    let busy = row.try_get_by_index::<i64>(0).unwrap_or(0);
                    let log_frames = row.try_get_by_index::<i64>(1).unwrap_or(0);
                    let checkpointed = row.try_get_by_index::<i64>(2).unwrap_or(0);
                    if mode == "TRUNCATE" && (busy != 0 || checkpointed < log_frames) {
                        tracing::warn!(
                            mode,
                            busy,
                            log_frames,
                            checkpointed,
                            "sqlite WAL TRUNCATE checkpoint incomplete; WAL frames remain"
                        );
                    } else if busy != 0 {
                        tracing::debug!(
                            mode,
                            busy,
                            log_frames,
                            checkpointed,
                            "sqlite WAL checkpoint reported busy reader"
                        );
                    }
                }
                Ok(None) => {}
                Err(err) => {
                    tracing::debug!(error = ?err, mode, "sqlite wal_checkpoint skipped");
                }
            }
        }
    }

    /// Perform best-effort maintenance and WAL checkpointing without closing active pools.
    pub async fn checkpoint(&self) {
        self.checkpoint_with_mode("PASSIVE").await;
    }

    /// Perform best-effort maintenance/checkpointing and close pools on final process exit.
    pub async fn close_gracefully(&self) {
        if self.engine == DbEngine::Sqlite && !self.is_in_memory_sqlite {
            // Close reader snapshots first so WAL checkpoint(TRUNCATE) can reclaim WAL cleanly.
            let _ = self.reader.clone().close().await;
            self.checkpoint_with_mode("TRUNCATE").await;
            let _ = self.writer.clone().close().await;
        } else {
            let _ = self.reader.clone().close().await;
            let _ = self.writer.clone().close().await;
        }
    }
}

fn normalize_sqlite_url(raw: &str) -> (String, bool, bool) {
    let Some(without_scheme) = strip_ascii_prefix(raw, "sqlite://")
        .or_else(|| strip_ascii_prefix(raw, "sqlite:"))
    else {
        return (raw.to_string(), false, false);
    };

    let without_file = strip_ascii_prefix(without_scheme, "file:").unwrap_or(without_scheme);
    let (path_part, query_part) = match without_file.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (without_file, None),
    };

    let has_mode_memory = query_part.is_some_and(|q| {
        q.split('&')
            .any(|pair| pair.eq_ignore_ascii_case("mode=memory"))
    });
    let has_cache_shared = query_part.is_some_and(|q| {
        q.split('&')
            .any(|pair| pair.eq_ignore_ascii_case("cache=shared"))
    });
    let is_colon_memory = path_part.eq_ignore_ascii_case(":memory:");

    if is_colon_memory {
        // Assign an isolated shared-cache in-memory URI so `DbPools` can maintain a dedicated
        // `query_only=ON` reader pool even in `:memory:` tests.
        let mem_id = Uuid::new_v4().simple();
        return (
            format!("sqlite:file:marquee-mem-{mem_id}?mode=memory&cache=shared"),
            true,
            true,
        );
    }

    if has_mode_memory {
        return (raw.to_string(), true, has_cache_shared);
    }

    (raw.to_string(), false, false)
}

fn resolve_pg_max_connections(raw: Option<&str>) -> u32 {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return DEFAULT_PG_MAX_CONNECTIONS;
    };
    match raw.parse::<u32>() {
        Ok(val) => val.clamp(MIN_PG_MAX_CONNECTIONS, MAX_PG_MAX_CONNECTIONS),
        Err(_) => {
            tracing::warn!(
                value = %raw,
                default = DEFAULT_PG_MAX_CONNECTIONS,
                "Invalid MARQUEE_DB_MAX_CONNECTIONS (expected positive integer); falling back to default"
            );
            DEFAULT_PG_MAX_CONNECTIONS
        }
    }
}

fn split_pg_pool_budget(total_max_connections: u32) -> (u32, u32) {
    let clamped = total_max_connections.clamp(MIN_PG_MAX_CONNECTIONS, MAX_PG_MAX_CONNECTIONS);
    let writer = (clamped / 2).max(1);
    let reader = (clamped - writer).max(1);
    (writer, reader)
}

fn resolve_sqlite_mmap_size(raw: Option<&str>, is_network_fs: bool) -> u64 {
    let default = if is_network_fs {
        0
    } else {
        DEFAULT_SQLITE_MMAP_SIZE
    };
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return default;
    };
    match raw.parse::<u64>() {
        Ok(val) => val,
        Err(_) => {
            tracing::warn!(
                value = %raw,
                default,
                "Invalid MARQUEE_SQLITE_MMAP_SIZE (expected non-negative integer bytes); falling back to default"
            );
            default
        }
    }
}
