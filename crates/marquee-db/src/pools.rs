//! Dual SQLite + PostgreSQL connection pools with compile-time `ReadDb` separation.
//!
//! Owns [`DbPools`], [`ReadDb`], [`DbEngine`], `BEGIN IMMEDIATE` SQLite serialization,
//! PostgreSQL session timeout/advisory-lock guardrails, and [`DbPools::write_tx_retry`].
//! Does *not* own SeaORM entities (`entities/`), migrations (`migration/`), or domain policies
//! (`marquee-core`).

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::str::FromStr;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use sea_orm::{
    AccessMode, ConnectionTrait, DatabaseBackend, DatabaseConnection, DatabaseTransaction, DbErr,
    IsolationLevel, SqliteTransactionMode, SqlxPostgresConnector, SqlxSqliteConnector, Statement,
    TransactionOptions, TransactionTrait,
    sqlx::ConnectOptions as SqlxConnectOptions,
    sqlx::postgres::{PgConnectOptions, PgPoolOptions},
    sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
};
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::migration::{Migrator, MigratorTrait};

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
const WRITE_TX_RETRY_BASE_DELAYS_MS: [u64; 3] = [15, 40, 100];

#[derive(Clone)]
pub struct DbPools {
    reader: DatabaseConnection,
    writer: DatabaseConnection,
    engine: DbEngine,
    is_in_memory_sqlite: bool,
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
    /// Returns an error on PostgreSQL backends (operators should use `pg_dump`) or if `dest_path`
    /// already exists (SQLite requires `VACUUM INTO` targets to be new files).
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
        self.writer
            .execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Sqlite,
                "VACUUM INTO ?",
                [dest_str.into()],
            ))
            .await
            .with_context(|| format!("SQLite VACUUM INTO '{}' failed", dest_path.display()))?;
        Ok(())
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn writer_conn(&self) -> &DatabaseConnection {
        &self.writer
    }

    /// Connect to SQLite or PostgreSQL, apply migrations, and seed built-in defaults.
    pub async fn connect_and_migrate(database_url: &str) -> Result<Self> {
        let trimmed = database_url.trim();
        let lower = trimmed.to_ascii_lowercase();
        let is_sqlite = lower.starts_with("sqlite:");
        let is_postgres = lower.starts_with("postgres://") || lower.starts_with("postgresql://");

        if !is_sqlite && !is_postgres {
            bail!("Unsupported database URL scheme (expected sqlite: or postgres:// / postgresql://)");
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
                            "SQLite database resides on a network filesystem ({fs_type}); WAL locking over network shares risks lock errors or corruption. Move CONFIG_DIR/DATABASE_URL to local storage or switch to PostgreSQL. Set MARQUEE_SQLITE_MMAP_SIZE=0 if mmap causes SIGBUS."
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
                .connect_with(writer_opts)
                .await
                .context("Failed to connect SQLite writer pool")?;

            let writer = SqlxSqliteConnector::from_sqlx_sqlite_pool(writer_pool);

            if !is_memory
                && let Some(db_path) = sqlite_path_from_url(&effective_url)
            {
                tighten_sqlite_sidecar_files_0600(Path::new(&db_path)).await;
            }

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
                    .connect_with(reader_opts)
                    .await
                    .context("Failed to connect SQLite reader pool")?;

                SqlxSqliteConnector::from_sqlx_sqlite_pool(reader_pool)
            };

            let pools = Self {
                reader,
                writer,
                engine: DbEngine::Sqlite,
                is_in_memory_sqlite: is_memory,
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

            let writer_pool = PgPoolOptions::new()
                .max_connections(max_connections)
                .min_connections(1)
                .acquire_timeout(Duration::from_secs(10))
                .idle_timeout(Some(Duration::from_secs(300)))
                .max_lifetime(Some(Duration::from_secs(1800)))
                .test_before_acquire(false)
                .connect_with(writer_opts)
                .await
                .context("Failed to connect to PostgreSQL database")?;

            // Serialize startup migrations + default seeding across processes via a dedicated
            // session-level PostgreSQL advisory lock so concurrent boots cannot race.
            let mut lock_conn = writer_pool
                .acquire()
                .await
                .context("Failed to acquire PostgreSQL migration advisory lock connection")?;
            sea_orm::sqlx::query("SELECT pg_advisory_lock($1)")
                .bind(PG_STARTUP_MIGRATION_LOCK_KEY)
                .execute(&mut *lock_conn)
                .await
                .context("Failed to acquire PostgreSQL startup migration advisory lock")?;

            let writer = SqlxPostgresConnector::from_sqlx_postgres_pool(writer_pool);

            let migrate_and_seed = async {
                Migrator::up(&writer, None)
                    .await
                    .context("Failed to run PostgreSQL migrations")?;

                let reader_pool = PgPoolOptions::new()
                    .max_connections(max_connections)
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
                    sqlite_network_fs_type: None,
                    sqlite_network_fs_warning: None,
                };
                Ok::<Self, anyhow::Error>(pools)
            }
            .await;

            let _ = sea_orm::sqlx::query("SELECT pg_advisory_unlock($1)")
                .bind(PG_STARTUP_MIGRATION_LOCK_KEY)
                .execute(&mut *lock_conn)
                .await;
            drop(lock_conn);

            let pools = migrate_and_seed?;
            tracing::info!(
                engine = ?pools.engine,
                max_connections,
                "database connected, migrated, and seeded"
            );
            Ok(pools)
        }
    }

    /// Begin a serialized write transaction.
    ///
    /// On SQLite this runs on the single-connection writer pool (`max_connections = 1`)
    /// with `BEGIN IMMEDIATE` semantics (`SqliteTransactionMode::Immediate`), preventing
    /// deferred read-to-write lock upgrade `SQLITE_BUSY` errors.
    pub async fn begin_write(&self) -> Result<DatabaseTransaction, DbErr> {
        match self.engine {
            DbEngine::Sqlite => {
                self.writer
                    .begin_with_options(TransactionOptions {
                        isolation_level: None,
                        access_mode: None,
                        sqlite_transaction_mode: Some(SqliteTransactionMode::Immediate),
                    })
                    .await
            }
            DbEngine::Postgres => {
                self.writer
                    .begin_with_config(Some(IsolationLevel::ReadCommitted), Some(AccessMode::ReadWrite))
                    .await
            }
        }
    }

    /// Execute `f` inside a serialized write transaction, committing on `Ok` and
    /// rolling back on `Err`.
    pub async fn write_tx<F, T, E>(&self, f: F) -> std::result::Result<T, E>
    where
        F: for<'c> FnOnce(
                &'c DatabaseTransaction,
            ) -> Pin<Box<dyn Future<Output = std::result::Result<T, E>> + Send + 'c>>
            + Send,
        T: Send,
        E: From<DbErr> + Send,
    {
        let tx = self.begin_write().await?;
        match f(&tx).await {
            Ok(val) => {
                tx.commit().await?;
                Ok(val)
            }
            Err(err) => {
                let _ = tx.rollback().await;
                Err(err)
            }
        }
    }

    /// Execute `op` inside a serialized write transaction, retrying up to 3 times with short
    /// jittered backoff (`15ms` / `40ms` / `100ms` base) on transient PostgreSQL deadlocks
    /// (`40P01`), serialization failures (`40001`), and SQLite lock contention
    /// (`SQLITE_BUSY` / `SQLITE_LOCKED`). Never retries unique, foreign-key, check, or
    /// validation errors.
    pub async fn write_tx_retry<F, T, E>(&self, mut op: F) -> std::result::Result<T, E>
    where
        F: for<'c> FnMut(
                &'c DatabaseTransaction,
            ) -> Pin<Box<dyn Future<Output = std::result::Result<T, E>> + Send + 'c>>
            + Send,
        T: Send,
        E: From<DbErr> + std::fmt::Debug + Send,
    {
        for attempt in 0..=WRITE_TX_RETRY_BASE_DELAYS_MS.len() {
            let tx = match self.begin_write().await {
                Ok(tx) => tx,
                Err(db_err) => {
                    if attempt < WRITE_TX_RETRY_BASE_DELAYS_MS.len()
                        && is_transient_db_err(&db_err)
                    {
                        let delay = retry_backoff_delay(attempt);
                        tracing::debug!(
                            attempt = attempt + 1,
                            delay_ms = delay.as_millis() as u64,
                            error = ?db_err,
                            "transient database error on begin_write; retrying"
                        );
                        tokio::time::sleep(delay).await;
                        continue;
                    }
                    return Err(E::from(db_err));
                }
            };

            match op(&tx).await {
                Ok(val) => match tx.commit().await {
                    Ok(()) => return Ok(val),
                    Err(db_err) => {
                        if attempt < WRITE_TX_RETRY_BASE_DELAYS_MS.len()
                            && is_transient_db_err(&db_err)
                        {
                            let delay = retry_backoff_delay(attempt);
                            tracing::debug!(
                                attempt = attempt + 1,
                                delay_ms = delay.as_millis() as u64,
                                error = ?db_err,
                                "transient database error on commit; retrying"
                            );
                            tokio::time::sleep(delay).await;
                            continue;
                        }
                        return Err(E::from(db_err));
                    }
                },
                Err(err) => {
                    let _ = tx.rollback().await;
                    if attempt < WRITE_TX_RETRY_BASE_DELAYS_MS.len()
                        && is_transient_error_text(&format!("{err:?}"))
                    {
                        let delay = retry_backoff_delay(attempt);
                        tracing::debug!(
                            attempt = attempt + 1,
                            delay_ms = delay.as_millis() as u64,
                            error = ?err,
                            "transient database error in write_tx_retry; retrying"
                        );
                        tokio::time::sleep(delay).await;
                        continue;
                    }
                    return Err(err);
                }
            }
        }
        unreachable!("write_tx_retry loop always returns on final attempt")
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
}

/// Computes a deterministic 64-bit FNV-1a hash for PostgreSQL transaction advisory lock keys.
fn advisory_lock_key_hash(key: &str) -> i64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in key.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash as i64
}

/// Acquires a single fixed 64-bit transaction-scoped advisory lock on PostgreSQL.
///
/// On SQLite this is a no-op because write transactions already serialize through a
/// single-connection `BEGIN IMMEDIATE` pool.
pub async fn acquire_tx_advisory_lock_key(
    tx: &DatabaseTransaction,
    key: i64,
) -> std::result::Result<(), DbErr> {
    if tx.get_database_backend() != DatabaseBackend::Postgres {
        return Ok(());
    }
    tx.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "SELECT pg_advisory_xact_lock($1)",
        [key.into()],
    ))
    .await?;
    Ok(())
}

/// Acquires transaction-scoped advisory locks in deterministic sorted order on PostgreSQL.
///
/// On SQLite this is a no-op because write transactions already serialize through a
/// single-connection `BEGIN IMMEDIATE` pool.
pub async fn acquire_tx_advisory_locks(
    tx: &DatabaseTransaction,
    keys: &[&str],
) -> std::result::Result<(), DbErr> {
    if tx.get_database_backend() != DatabaseBackend::Postgres || keys.is_empty() {
        return Ok(());
    }
    let mut hashes: Vec<i64> = keys.iter().map(|k| advisory_lock_key_hash(k)).collect();
    hashes.sort_unstable();
    hashes.dedup();
    for h in hashes {
        acquire_tx_advisory_lock_key(tx, h).await?;
    }
    Ok(())
}

/// Dialect-safe PostgreSQL row-locking helpers for SeaORM `Select<E>` queries.
///
/// Confines `DatabaseBackend::Postgres` row-locking checks inside `marquee-db`:
/// on PostgreSQL these emit `FOR UPDATE`, `FOR SHARE`, or `FOR UPDATE SKIP LOCKED`;
/// on SQLite (already serialized by the single-writer `BEGIN IMMEDIATE` pool) they are no-ops.
pub trait PgLockExt: Sized {
    /// Emits `SELECT ... FOR UPDATE` on PostgreSQL; no-op on SQLite.
    fn lock_exclusive_pg(self, tx: &DatabaseTransaction) -> Self;
    /// Emits `SELECT ... FOR SHARE` on PostgreSQL; no-op on SQLite.
    fn lock_shared_pg(self, tx: &DatabaseTransaction) -> Self;
    /// Emits `SELECT ... FOR UPDATE SKIP LOCKED` on PostgreSQL; no-op on SQLite.
    fn lock_update_skip_locked_pg(self, tx: &DatabaseTransaction) -> Self;
}

impl<E: sea_orm::EntityTrait> PgLockExt for sea_orm::Select<E> {
    fn lock_exclusive_pg(self, tx: &DatabaseTransaction) -> Self {
        use sea_orm::QuerySelect;
        if tx.get_database_backend() == DatabaseBackend::Postgres {
            self.lock_exclusive()
        } else {
            self
        }
    }

    fn lock_shared_pg(self, tx: &DatabaseTransaction) -> Self {
        use sea_orm::QuerySelect;
        if tx.get_database_backend() == DatabaseBackend::Postgres {
            self.lock_shared()
        } else {
            self
        }
    }

    fn lock_update_skip_locked_pg(self, tx: &DatabaseTransaction) -> Self {
        use sea_orm::QuerySelect;
        use sea_orm::sea_query::{LockBehavior, LockType};
        if tx.get_database_backend() == DatabaseBackend::Postgres {
            self.lock_with_behavior(LockType::Update, LockBehavior::SkipLocked)
        } else {
            self
        }
    }
}

impl DbPools {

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
            if let Err(err) = self
                .writer
                .execute_raw(Statement::from_string(
                    backend,
                    format!("PRAGMA wal_checkpoint({mode});"),
                ))
                .await
            {
                tracing::debug!(error = ?err, mode, "sqlite wal_checkpoint skipped");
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

fn strip_ascii_prefix<'a>(input: &'a str, prefix: &str) -> Option<&'a str> {
    if input
        .as_bytes()
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
    {
        Some(&input[prefix.len()..])
    } else {
        None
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

fn retry_backoff_delay(attempt: usize) -> Duration {
    let base_ms = WRITE_TX_RETRY_BASE_DELAYS_MS
        .get(attempt)
        .copied()
        .unwrap_or(100);
    // Add 0..=50% jitter using Uuid::new_v4 randomness to spread colliding writers.
    let jitter_cap = (base_ms / 2).max(1);
    let jitter_ms = (Uuid::new_v4().as_u128() as u64) % (jitter_cap + 1);
    Duration::from_millis(base_ms + jitter_ms)
}

/// Returns `true` when `err` represents a transient database lock/deadlock/serialization error
/// that is safe to retry (`SQLITE_BUSY`, `SQLITE_LOCKED`, PostgreSQL `40P01` / `40001`).
pub fn is_transient_db_err(err: &DbErr) -> bool {
    if let Some(sql_err) = err.sql_err()
        && matches!(
            sql_err,
            sea_orm::SqlErr::UniqueConstraintViolation(_)
                | sea_orm::SqlErr::ForeignKeyConstraintViolation(_)
        )
    {
        return false;
    }
    is_transient_error_text(&format!("{err:?}"))
}

fn is_transient_error_text(debug_text: &str) -> bool {
    let lower = debug_text.to_ascii_lowercase();
    // Never retry domain/validation/constraint errors even if a user message mentions "locked".
    if lower.contains("unique constraint")
        || lower.contains("foreign key constraint")
        || lower.contains("not null constraint")
        || lower.contains("check constraint")
        || lower.contains("23505")
        || lower.contains("23503")
        || lower.contains("23502")
        || lower.contains("23514")
        || lower.contains("validation {")
        || lower.contains("badrequest(")
        || lower.contains("forbidden(")
        || lower.contains("unauthorized(")
        || lower.contains("notfound(")
        || lower.contains("conflict(")
    {
        return false;
    }

    // PostgreSQL transient deadlock (40P01) / serialization failure (40001)
    if lower.contains("40p01")
        || lower.contains("deadlock detected")
        || lower.contains("40001")
        || lower.contains("could not serialize access")
    {
        return true;
    }

    // SQLite transient busy/locked errors (primary & extended codes: 5/261/517/773, 6/262/518)
    lower.contains("sqlite_busy")
        || lower.contains("sqlite_locked")
        || lower.contains("database is locked")
        || lower.contains("database table is locked")
        || lower.contains("database schema is locked")
        || lower.contains("code: some(\"5\")")
        || lower.contains("code: some(\"6\")")
        || lower.contains("code: some(\"261\")")
        || lower.contains("code: some(\"262\")")
        || lower.contains("code: some(\"517\")")
        || lower.contains("code: some(\"518\")")
        || lower.contains("code: some(\"773\")")
        || lower.contains("(code: 5)")
        || lower.contains("(code: 6)")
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

fn resolve_sqlite_mmap_size(raw: Option<&str>) -> u64 {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return DEFAULT_SQLITE_MMAP_SIZE;
    };
    match raw.parse::<u64>() {
        Ok(val) => val,
        Err(_) => {
            tracing::warn!(
                value = %raw,
                default = DEFAULT_SQLITE_MMAP_SIZE,
                "Invalid MARQUEE_SQLITE_MMAP_SIZE (expected non-negative integer bytes); falling back to default"
            );
            DEFAULT_SQLITE_MMAP_SIZE
        }
    }
}

fn unescape_mountinfo_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && bytes[i + 1].is_ascii_digit()
            && bytes[i + 2].is_ascii_digit()
            && bytes[i + 3].is_ascii_digit()
            && let (Some(d1), Some(d2), Some(d3)) = (
                (bytes[i + 1] as char).to_digit(8),
                (bytes[i + 2] as char).to_digit(8),
                (bytes[i + 3] as char).to_digit(8),
            )
        {
            let val = (d1 << 6) | (d2 << 3) | d3;
            if val <= 0xff {
                out.push(val as u8);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| raw.to_string())
}

fn is_network_or_remote_fs_type(fs_type: &str) -> bool {
    let lower = fs_type.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "nfs"
            | "nfs4"
            | "cifs"
            | "smb"
            | "smb3"
            | "smbfs"
            | "fuse.sshfs"
            | "fuse.rclone"
            | "fuse.s3fs"
            | "fuse.gcsfuse"
            | "fuse.glusterfs"
            | "fuse.ceph"
            | "ceph"
            | "glusterfs"
            | "davfs"
            | "fuse.davfs"
            | "9p"
    )
}

fn detect_network_fs_from_mountinfo(mountinfo: &str, target: &Path) -> Option<String> {
    let mut best_len: usize = 0;
    let mut best_fs: Option<String> = None;

    for line in mountinfo.lines() {
        let Some((left, right)) = line.split_once(" - ") else {
            continue;
        };
        let mut left_fields = left.split(' ');
        // mountinfo fields: 0:mount_id 1:parent_id 2:major:minor 3:root 4:mount_point
        let Some(raw_mount_point) = left_fields.nth(4) else {
            continue;
        };
        let Some(fs_type) = right.split(' ').next() else {
            continue;
        };
        let mount_point = unescape_mountinfo_path(raw_mount_point);
        let mount_path = Path::new(&mount_point);
        if target.starts_with(mount_path) {
            let mp_len = mount_point.len();
            if mp_len >= best_len {
                best_len = mp_len;
                best_fs = Some(fs_type.to_string());
            }
        }
    }

    best_fs.filter(|fs| is_network_or_remote_fs_type(fs))
}

#[cfg(target_os = "linux")]
fn network_fs_label_from_statfs_magic(fs_magic: u64) -> Option<&'static str> {
    // Kernel superblock magic constants from `linux/magic.h`.
    const NFS_SUPER_MAGIC: u64 = 0x6969;
    const CIFS_SUPER_MAGIC: u64 = 0xFF53_4D42;
    const SMB2_SUPER_MAGIC: u64 = 0xFE53_4D42;
    const SMB_SUPER_MAGIC: u64 = 0x517B;
    const CEPH_SUPER_MAGIC: u64 = 0x00C3_6400;
    const V9FS_MAGIC: u64 = 0x0102_1997;

    match fs_magic {
        NFS_SUPER_MAGIC => Some("nfs"),
        CIFS_SUPER_MAGIC => Some("cifs"),
        SMB2_SUPER_MAGIC => Some("smb2"),
        SMB_SUPER_MAGIC => Some("smbfs"),
        CEPH_SUPER_MAGIC => Some("ceph"),
        V9FS_MAGIC => Some("9p"),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
fn detect_sqlite_network_fs(db_path: &Path) -> Option<String> {
    let probe_dir = db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let resolved = std::fs::canonicalize(probe_dir).unwrap_or_else(|_| {
        if probe_dir.is_absolute() {
            probe_dir.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|cwd| cwd.join(probe_dir))
                .unwrap_or_else(|_| probe_dir.to_path_buf())
        }
    });
    if let Ok(mountinfo) = std::fs::read_to_string("/proc/self/mountinfo")
        && let Some(fs_type) = detect_network_fs_from_mountinfo(&mountinfo, &resolved)
    {
        return Some(fs_type);
    }
    // Direct kernel `statfs(2)` fallback via `rustix`: catches NFS/CIFS/SMB2/Ceph/9p mounts
    // even in hardened containers where `/proc/self/mountinfo` is masked or remapped.
    rustix::fs::statfs(&resolved)
        .ok()
        .and_then(|st| network_fs_label_from_statfs_magic(st.f_type as u64))
        .map(str::to_string)
}

#[cfg(not(target_os = "linux"))]
fn detect_sqlite_network_fs(_db_path: &Path) -> Option<String> {
    None
}

/// Build a `sqlite://...?mode=rwc` URL from a filesystem path, percent-encoding characters
/// (`%`, `?`, `#`, spaces, and control/non-ASCII bytes) so bare-metal paths containing
/// `#`, `?`, or literal `%XX` never get mangled by URI parsing.
pub fn sqlite_url_for_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let mut encoded = String::with_capacity(raw.len() + 24);
    encoded.push_str("sqlite://");
    for &b in raw.as_bytes() {
        let safe = b.is_ascii_alphanumeric()
            || matches!(b, b'/' | b'\\' | b'-' | b'_' | b'.' | b'~' | b':');
        if safe {
            encoded.push(b as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(encoded, "%{b:02X}");
        }
    }
    encoded.push_str("?mode=rwc");
    encoded
}

fn percent_decode_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push(((hi << 4) | lo) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| raw.to_string())
}

fn sqlite_path_from_url(url: &str) -> Option<String> {
    let without_scheme = strip_ascii_prefix(url, "sqlite://")
        .or_else(|| strip_ascii_prefix(url, "sqlite:"))?;
    let without_file = strip_ascii_prefix(without_scheme, "file:").unwrap_or(without_scheme);
    let before_query = without_file.split('?').next().unwrap_or(without_file);
    let path_only = before_query.split('#').next().unwrap_or(before_query);
    if path_only.is_empty() || path_only.eq_ignore_ascii_case(":memory:") {
        return None;
    }
    Some(percent_decode_path(path_only))
}

async fn ensure_sqlite_parent_dir(url: &str) -> Result<()> {
    let Some(path_only) = sqlite_path_from_url(url) else {
        return Ok(());
    };
    if path_only.contains('\0') {
        bail!("SQLite database path must not contain NUL bytes");
    }
    let db_path = Path::new(&path_only);
    if db_path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        bail!("SQLite database path must not contain parent-directory ('..') components");
    }
    if let Some(parent) = db_path.parent()
        && !parent.as_os_str().is_empty()
    {
        tokio::fs::create_dir_all(parent).await.with_context(|| {
            format!(
                "Failed to create SQLite parent directory at {}",
                parent.display()
            )
        })?;
    }
    Ok(())
}

/// Pre-creates a brand-new SQLite database file with `0600` permissions on Unix so sensitive
/// auth hashes, session digests, and encrypted secrets are never created world-readable under
/// a permissive default umask. Existing files are left untouched.
async fn precreate_sqlite_file_0600(db_path: &Path) {
    #[cfg(unix)]
    {
        let mut opts = tokio::fs::OpenOptions::new();
        opts.create_new(true).write(true).mode(0o600);
        if let Err(err) = opts.open(db_path).await
            && err.kind() != std::io::ErrorKind::AlreadyExists
        {
            tracing::debug!(
                path = %db_path.display(),
                error = %err,
                "unable to pre-create SQLite database file with 0600 permissions"
            );
        }
    }
    #[cfg(not(unix))]
    {
        let _ = db_path;
    }
}

/// Best-effort tightens SQLite WAL/SHM sidecar files to `0600` on Unix (ignoring symlinks and
/// filesystems that disallow chmod such as SMB/FAT).
async fn tighten_sqlite_sidecar_files_0600(db_path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mut base = db_path.as_os_str().to_os_string();
        for suffix in ["-wal", "-shm"] {
            let mut sidecar = base.clone();
            sidecar.push(suffix);
            let sidecar_path = std::path::PathBuf::from(sidecar);
            if let Ok(meta) = tokio::fs::symlink_metadata(&sidecar_path).await
                && !meta.file_type().is_symlink()
                && meta.file_type().is_file()
            {
                let _ = tokio::fs::set_permissions(
                    &sidecar_path,
                    std::fs::Permissions::from_mode(0o600),
                )
                .await;
            }
        }
        base.clear();
    }
    #[cfg(not(unix))]
    {
        let _ = db_path;
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use sea_orm::DbErr;

    use super::{
        DEFAULT_PG_MAX_CONNECTIONS, DEFAULT_SQLITE_MMAP_SIZE, DbPools, MAX_PG_MAX_CONNECTIONS,
        MIN_PG_MAX_CONNECTIONS, detect_network_fs_from_mountinfo, is_transient_db_err,
        is_transient_error_text, normalize_sqlite_url, resolve_pg_max_connections,
        resolve_sqlite_mmap_size, sqlite_path_from_url, sqlite_url_for_path,
    };

    #[test]
    fn sqlite_path_from_url_handles_standard_case_and_percent_encoded_forms() {
        assert_eq!(
            sqlite_path_from_url("sqlite:///data/marquee.db?mode=rwc").as_deref(),
            Some("/data/marquee.db")
        );
        assert_eq!(
            sqlite_path_from_url("SQLITE:///data/my%20media/marquee.db?mode=rwc").as_deref(),
            Some("/data/my media/marquee.db")
        );
        assert_eq!(
            sqlite_path_from_url("sqlite:FILE:/data/marquee.db?mode=rwc").as_deref(),
            Some("/data/marquee.db")
        );
        assert_eq!(sqlite_path_from_url("sqlite::memory:"), None);
        assert_eq!(sqlite_path_from_url("sqlite:file::memory:?cache=shared"), None);
        assert_eq!(sqlite_path_from_url("postgres://user:pass@host/db"), None);
    }

    #[test]
    fn sqlite_url_for_path_round_trips_hash_question_and_literal_percent() {
        let tricky = Path::new("/srv/media #1/100%20test?dir/marquee.sqlite");
        let url = sqlite_url_for_path(tricky);
        assert_eq!(
            url,
            "sqlite:///srv/media%20%231/100%2520test%3Fdir/marquee.sqlite?mode=rwc"
        );
        assert_eq!(
            sqlite_path_from_url(&url).as_deref(),
            Some("/srv/media #1/100%20test?dir/marquee.sqlite")
        );

        let relative = Path::new("./config/marquee.sqlite");
        let rel_url = sqlite_url_for_path(relative);
        assert_eq!(rel_url, "sqlite://./config/marquee.sqlite?mode=rwc");
        assert_eq!(
            sqlite_path_from_url(&rel_url).as_deref(),
            Some("./config/marquee.sqlite")
        );
    }

    #[tokio::test]
    async fn ensure_sqlite_parent_dir_rejects_traversal_and_nul() {
        for bad in [
            "sqlite:///tmp/../etc/marquee.db?mode=rwc",
            "sqlite:///tmp/%2e%2e/etc/marquee.db?mode=rwc",
            "sqlite:///tmp/dir%00bad/marquee.db?mode=rwc",
        ] {
            assert!(
                super::ensure_sqlite_parent_dir(bad).await.is_err(),
                "expected rejection for {bad}"
            );
        }
    }

    #[tokio::test]
    async fn sqlite_url_for_path_opens_real_db_with_special_characters() {
        let tmp = tempfile::tempdir().unwrap();
        let tricky_dir = tmp.path().join("cfg #1 %20 ?query");
        let db_path = tricky_dir.join("marquee.sqlite");
        let url = sqlite_url_for_path(&db_path);
        let pools = DbPools::connect_and_migrate(&url).await.unwrap();
        assert!(db_path.is_file(), "expected SQLite file at {}", db_path.display());
        pools.close_gracefully().await;
    }

    #[test]
    fn normalize_sqlite_url_distinguishes_memory_from_path_substrings() {
        let (norm_mem, is_mem, can_split) = normalize_sqlite_url("sqlite::memory:");
        assert!(is_mem);
        assert!(can_split);
        assert!(norm_mem.starts_with("sqlite:file:marquee-mem-"));
        assert!(norm_mem.ends_with("?mode=memory&cache=shared"));

        let (_, is_dir_mem, _) =
            normalize_sqlite_url("sqlite:///tmp/mode=memory_dir/marquee.db?mode=rwc");
        assert!(!is_dir_mem);

        let (_, is_uri_mem, can_split_shared) =
            normalize_sqlite_url("sqlite:file:custom?mode=memory&cache=shared");
        assert!(is_uri_mem);
        assert!(can_split_shared);

        let (_, is_uri_mem2, can_split_private) =
            normalize_sqlite_url("sqlite:file:custom?mode=memory");
        assert!(is_uri_mem2);
        assert!(!can_split_private);
    }

    #[test]
    fn detect_network_fs_from_mountinfo_identifies_remote_and_local_mounts() {
        let sample = "\
22 1 0:21 / / rw,relatime shared:1 - overlay overlay rw,lowerdir=/a,upperdir=/b
30 22 8:1 / /local rw,relatime - ext4 /dev/sda1 rw
41 22 0:42 / /mnt/nas\\040share rw,relatime - nfs4 192.168.1.10:/volume1/config rw
42 22 0:43 / /mnt/smb rw,relatime - cifs //nas/config rw
43 22 0:44 / /mnt/smb3 rw,relatime - smb3 //nas/config3 rw
44 22 0:45 / /mnt/ssh rw,relatime - fuse.sshfs user@host:/cfg rw
45 22 0:46 / /mnt/rclone rw,relatime - fuse.rclone remote:bucket rw
46 41 8:2 / /mnt/nas\\040share/local_nvme rw,relatime - ext4 /dev/nvme0n1p1 rw
";
        assert_eq!(
            detect_network_fs_from_mountinfo(sample, Path::new("/local/marquee")),
            None
        );
        assert_eq!(
            detect_network_fs_from_mountinfo(sample, Path::new("/config")),
            None
        );
        assert_eq!(
            detect_network_fs_from_mountinfo(sample, Path::new("/mnt/nas share/config")).as_deref(),
            Some("nfs4")
        );
        assert_eq!(
            detect_network_fs_from_mountinfo(sample, Path::new("/mnt/smb/app")).as_deref(),
            Some("cifs")
        );
        assert_eq!(
            detect_network_fs_from_mountinfo(sample, Path::new("/mnt/smb3/app")).as_deref(),
            Some("smb3")
        );
        assert_eq!(
            detect_network_fs_from_mountinfo(sample, Path::new("/mnt/ssh/app")).as_deref(),
            Some("fuse.sshfs")
        );
        assert_eq!(
            detect_network_fs_from_mountinfo(sample, Path::new("/mnt/rclone/app")).as_deref(),
            Some("fuse.rclone")
        );
        // Most-specific local mount nested under NFS must override the NFS parent.
        assert_eq!(
            detect_network_fs_from_mountinfo(sample, Path::new("/mnt/nas share/local_nvme/db")),
            None
        );
        // Path prefix boundary check: /mnt/smb_other must not match /mnt/smb.
        assert_eq!(
            detect_network_fs_from_mountinfo(sample, Path::new("/mnt/smb_other")),
            None
        );
    }

    #[test]
    fn resolve_sqlite_mmap_size_handles_override_and_invalid_values() {
        assert_eq!(resolve_sqlite_mmap_size(None), DEFAULT_SQLITE_MMAP_SIZE);
        assert_eq!(resolve_sqlite_mmap_size(Some("")), DEFAULT_SQLITE_MMAP_SIZE);
        assert_eq!(resolve_sqlite_mmap_size(Some("0")), 0);
        assert_eq!(resolve_sqlite_mmap_size(Some(" 67108864 ")), 67_108_864);
        assert_eq!(resolve_sqlite_mmap_size(Some("not-a-num")), DEFAULT_SQLITE_MMAP_SIZE);
        assert_eq!(resolve_sqlite_mmap_size(Some("-1")), DEFAULT_SQLITE_MMAP_SIZE);
    }

    #[test]
    fn resolve_pg_max_connections_clamps_and_handles_invalid_values() {
        assert_eq!(resolve_pg_max_connections(None), DEFAULT_PG_MAX_CONNECTIONS);
        assert_eq!(resolve_pg_max_connections(Some("")), DEFAULT_PG_MAX_CONNECTIONS);
        assert_eq!(resolve_pg_max_connections(Some("1")), MIN_PG_MAX_CONNECTIONS);
        assert_eq!(resolve_pg_max_connections(Some(" 32 ")), 32);
        assert_eq!(resolve_pg_max_connections(Some("999")), MAX_PG_MAX_CONNECTIONS);
        assert_eq!(resolve_pg_max_connections(Some("invalid")), DEFAULT_PG_MAX_CONNECTIONS);
    }

    #[test]
    fn transient_error_classifier_distinguishes_retryable_from_permanent() {
        assert!(is_transient_db_err(&DbErr::Custom(
            "SQLITE_BUSY: database is locked".to_string()
        )));
        assert!(is_transient_db_err(&DbErr::Custom(
            "SQLITE_LOCKED: database table is locked".to_string()
        )));
        assert!(is_transient_db_err(&DbErr::Custom(
            "PgDatabaseError { code: \"40P01\", message: \"deadlock detected\" }".to_string()
        )));
        assert!(is_transient_db_err(&DbErr::Custom(
            "PgDatabaseError { code: \"40001\", message: \"could not serialize access\" }"
                .to_string()
        )));

        assert!(!is_transient_db_err(&DbErr::Custom(
            "UNIQUE constraint failed: users.username (code: 2067)".to_string()
        )));
        assert!(!is_transient_db_err(&DbErr::Custom(
            "FOREIGN KEY constraint failed (code: 787)".to_string()
        )));
        assert!(!is_transient_db_err(&DbErr::Custom(
            "CHECK constraint failed: size_bytes >= 0 (code: 275)".to_string()
        )));
        assert!(!is_transient_db_err(&DbErr::Custom(
            "duplicate key value violates unique constraint (23505)".to_string()
        )));
        assert!(!is_transient_db_err(&DbErr::Custom(
            "insert or update on table violates foreign key constraint (23503)".to_string()
        )));
        assert!(!is_transient_db_err(&DbErr::Custom(
            "null value in column violates not-null constraint (23502)".to_string()
        )));
        assert!(!is_transient_db_err(&DbErr::Custom(
            "new row violates check constraint (23514)".to_string()
        )));
        assert!(!is_transient_error_text(
            "Validation { message: \"database is locked\", field: Some(\"name\") }"
        ));
    }

    #[tokio::test]
    async fn write_tx_retry_retries_transient_errors_and_stops_on_permanent_errors() {
        use sea_orm::{ConnectionTrait, Statement};

        let pools = DbPools::connect_and_migrate("sqlite::memory:").await.unwrap();
        let backend = pools.read().conn().get_database_backend();

        // 1. Transient error fails twice (rolling back partial writes each time), succeeds on 3rd attempt.
        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_c = attempts.clone();
        let val: i32 = pools
            .write_tx_retry(|tx| {
                let attempts_c = attempts_c.clone();
                Box::pin(async move {
                    let n = attempts_c.fetch_add(1, Ordering::SeqCst);
                    tx.execute_raw(Statement::from_string(
                        backend,
                        "INSERT INTO tags (name, created_at) VALUES ('retry-rollback-check', '2026-01-01T00:00:00Z')",
                    ))
                    .await?;
                    if n < 2 {
                        Err(DbErr::Custom("SQLITE_BUSY: database is locked".to_string()))
                    } else {
                        Ok(42)
                    }
                })
            })
            .await
            .unwrap();
        assert_eq!(val, 42);
        assert_eq!(attempts.load(Ordering::SeqCst), 3);

        // 2. Exhausting retries runs 1 initial + 3 retries = 4 total attempts.
        let pg_attempts = Arc::new(AtomicUsize::new(0));
        let pg_attempts_c = pg_attempts.clone();
        let err = pools
            .write_tx_retry::<_, (), DbErr>(|_tx| {
                let pg_attempts_c = pg_attempts_c.clone();
                Box::pin(async move {
                    pg_attempts_c.fetch_add(1, Ordering::SeqCst);
                    Err(DbErr::Custom(
                        "PgDatabaseError { code: \"40P01\", message: \"deadlock detected\" }"
                            .to_string(),
                    ))
                })
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("40P01"));
        assert_eq!(pg_attempts.load(Ordering::SeqCst), 4);

        // 3. Unique constraint violation is never retried (exact 1 attempt).
        let perm_attempts = Arc::new(AtomicUsize::new(0));
        let perm_attempts_c = perm_attempts.clone();
        let perm_err = pools
            .write_tx_retry::<_, (), DbErr>(|_tx| {
                let perm_attempts_c = perm_attempts_c.clone();
                Box::pin(async move {
                    perm_attempts_c.fetch_add(1, Ordering::SeqCst);
                    Err(DbErr::Custom(
                        "UNIQUE constraint failed: users.username (code: 2067)".to_string(),
                    ))
                })
            })
            .await
            .unwrap_err();
        assert!(perm_err.to_string().contains("UNIQUE"));
        assert_eq!(perm_attempts.load(Ordering::SeqCst), 1);

        // 4. Real SQLite CHECK constraint violation fails immediately on attempt 1.
        let chk_attempts = Arc::new(AtomicUsize::new(0));
        let chk_attempts_c = chk_attempts.clone();
        let chk_err = pools
            .write_tx_retry::<_, (), DbErr>(|tx| {
                let chk_attempts_c = chk_attempts_c.clone();
                Box::pin(async move {
                    chk_attempts_c.fetch_add(1, Ordering::SeqCst);
                    tx.execute_raw(Statement::from_string(
                        backend,
                        "INSERT INTO outbox_events (topic, payload_json, state, attempts, next_attempt_at, created_at) \
                         VALUES ('test', '{}', 'pending', -1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                    ))
                    .await?;
                    Ok(())
                })
            })
            .await;
        assert!(chk_err.is_err());
        assert_eq!(chk_attempts.load(Ordering::SeqCst), 1);

        pools.close_gracefully().await;
    }

    #[test]
    fn strip_ascii_prefix_handles_non_ascii_database_urls_without_panicking() {
        assert_eq!(
            super::strip_ascii_prefix("sqlite:日本語/marquee.db", "sqlite://"),
            None
        );
        assert_eq!(
            super::strip_ascii_prefix("sqlite:日本語/marquee.db", "sqlite:"),
            Some("日本語/marquee.db")
        );
        assert_eq!(
            super::strip_ascii_prefix("日本語/marquee.db", "sqlite://"),
            None
        );
        let (norm, is_mem, _) = normalize_sqlite_url("sqlite:日本語/marquee.db");
        assert!(!is_mem);
        assert!(norm.contains("日本語/marquee.db"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fresh_file_sqlite_db_is_created_with_0600_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("secure.sqlite");
        let url = sqlite_url_for_path(&db_path);
        let pools = DbPools::connect_and_migrate(&url).await.unwrap();
        let mode = std::fs::metadata(&db_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "expected 0600 on fresh SQLite DB, got {mode:04o}");
        pools.close_gracefully().await;
    }

    #[tokio::test]
    async fn vacuum_into_sqlite_produces_readable_consistent_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("source.sqlite");
        let snap_path = dir.path().join("snapshot.sqlite");
        let pools = DbPools::connect_and_migrate(&sqlite_url_for_path(&db_path))
            .await
            .unwrap();

        pools.vacuum_into_sqlite(&snap_path).await.unwrap();
        assert!(snap_path.is_file());
        assert!(std::fs::metadata(&snap_path).unwrap().len() > 0);

        // Snapshot must open cleanly as an independent SQLite database with the migrated schema.
        let snap_pools = DbPools::connect_and_migrate(&sqlite_url_for_path(&snap_path))
            .await
            .unwrap();
        snap_pools.close_gracefully().await;
        pools.close_gracefully().await;
    }
}
