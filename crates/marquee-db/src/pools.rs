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
use crate::seed;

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

#[derive(Clone)]
pub struct DbPools {
    reader: DatabaseConnection,
    writer: DatabaseConnection,
    engine: DbEngine,
    is_in_memory_sqlite: bool,
}

impl DbPools {
    pub fn engine(&self) -> DbEngine {
        self.engine
    }

    pub fn read(&self) -> ReadDb<'_> {
        ReadDb(&self.reader)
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
            if !is_memory {
                ensure_sqlite_parent_dir(&effective_url).await?;
            }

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
                .pragma("mmap_size", "134217728");
            writer_opts = SqlxConnectOptions::disable_statement_logging(writer_opts);

            let writer_pool = SqlitePoolOptions::new()
                .max_connections(1)
                .min_connections(1)
                .acquire_timeout(Duration::from_secs(15))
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
                    .pragma("mmap_size", "134217728");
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
            };
            seed::seed_defaults(&pools)
                .await
                .context("Failed to seed default v2 records")?;

            tracing::info!(engine = ?pools.engine, "database connected, migrated, and seeded");
            Ok(pools)
        } else {
            // Parse with sqlx directly (never via SeaORM ConnectOptions::new(url)) so raw
            // DATABASE_URL credentials cannot leak into trace spans or parse error strings.
            let mut writer_opts = PgConnectOptions::from_str(trimmed)
                .map_err(|_| {
                    anyhow::anyhow!(
                        "Invalid PostgreSQL database URL (credentials redacted; verify scheme, host, port, and percent-encoding)"
                    )
                })?
                .application_name("marquee");
            writer_opts = SqlxConnectOptions::disable_statement_logging(writer_opts);

            let mut reader_opts = writer_opts
                .clone()
                .options([("default_transaction_read_only", "on")]);
            reader_opts = SqlxConnectOptions::disable_statement_logging(reader_opts);

            let writer_pool = PgPoolOptions::new()
                .max_connections(20)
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
                .max_connections(20)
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
            };
            seed::seed_defaults(&pools)
                .await
                .context("Failed to seed default v2 records")?;

            tracing::info!(engine = ?pools.engine, "database connected, migrated, and seeded");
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
    if input.len() >= prefix.len() && input[..prefix.len()].eq_ignore_ascii_case(prefix) {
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
    let path_only = without_file.split('?').next().unwrap_or(without_file);
    if path_only.is_empty() || path_only.eq_ignore_ascii_case(":memory:") {
        return None;
    }
    Some(percent_decode_path(path_only))
}

async fn ensure_sqlite_parent_dir(url: &str) -> Result<()> {
    let Some(path_only) = sqlite_path_from_url(url) else {
        return Ok(());
    };
    if let Some(parent) = Path::new(&path_only).parent()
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

#[cfg(test)]
mod tests {
    use super::{normalize_sqlite_url, sqlite_path_from_url};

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
}
