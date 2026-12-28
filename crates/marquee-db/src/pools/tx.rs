//! Write-transaction serialization, bounded transient retry, and PostgreSQL advisory/row locks.
//!
//! Owns `DbPools::{begin_write, write_tx, write_tx_retry}`, `acquire_tx_advisory_lock_key`,
//! `acquire_tx_advisory_locks`, `PgLockExt`, and `is_transient_db_err`.
//! Does *not* own connection pool startup or SQLite filesystem helpers (`pools/mod.rs`, `pools/sqlite_fs.rs`).
//! Invariants: SQLite writes use `BEGIN IMMEDIATE`; retries fire only on SQLSTATE `40P01`/`40001`
//! or SQLite busy/locked codes and never on domain/validation/constraint errors.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use sea_orm::{
    AccessMode, ConnectionTrait, DatabaseBackend, DatabaseTransaction, DbErr, IsolationLevel,
    SqliteTransactionMode, Statement, TransactionOptions, TransactionTrait,
};
use uuid::Uuid;

use super::{DbEngine, DbPools};

pub(super) const WRITE_TX_RETRY_BASE_DELAYS_MS: [u64; 3] = [15, 40, 100];

impl DbPools {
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
                    .begin_with_config(
                        Some(IsolationLevel::ReadCommitted),
                        Some(AccessMode::ReadWrite),
                    )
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
                    // Use alternate Debug (`{err:#?}`) so `anyhow::Error` / `CoreError` preserves
                    // inner `DbErr` / `PgDatabaseError { code: ... }` / `SqliteError { code: ... }`
                    // / `SqlxError(Io(...))` instead of stripping SQLSTATEs through `Display`.
                    if attempt < WRITE_TX_RETRY_BASE_DELAYS_MS.len()
                        && is_transient_error_text(&format!("{err:#?}"))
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
/// Callers **must** collect all advisory lock keys up front and invoke this function at most
/// once per `write_tx` so global hash sorting prevents cross-transaction deadlocks (enforced
/// statically by `marquee-core`'s `sidecar_boundaries` guard).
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

/// Matches structured `Io(` / `io::error` variants without falsely matching words such as
/// `audio(`, `studio(`, or `ratio(`.
fn contains_io_error_token(lower: &str) -> bool {
    if lower.contains("io::error")
        || lower.contains("sqlxerror(io(")
        || lower.contains("coreerror::io(")
    {
        return true;
    }
    let bytes = lower.as_bytes();
    let needle = b"io(";
    let mut start = 0;
    while let Some(rel) = lower[start..].find("io(") {
        let idx = start + rel;
        let is_boundary = idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric();
        if is_boundary {
            return true;
        }
        start = idx + needle.len();
    }
    false
}

/// Returns `true` when `err` represents a transient database lock/deadlock/serialization error
/// that is safe to retry (`SQLITE_BUSY`, `SQLITE_LOCKED`, PostgreSQL `40P01` / `40001`).
pub fn is_transient_db_err(err: &DbErr) -> bool {
    let sqlx_err = match err {
        DbErr::Exec(sea_orm::RuntimeErr::SqlxError(e))
        | DbErr::Query(sea_orm::RuntimeErr::SqlxError(e))
        | DbErr::Conn(sea_orm::RuntimeErr::SqlxError(e)) => Some(e),
        _ => None,
    };
    if let Some(e) = sqlx_err {
        return match e.as_ref() {
            sea_orm::sqlx::Error::Database(db_err) => {
                use sea_orm::sqlx::error::ErrorKind;
                if matches!(
                    db_err.kind(),
                    ErrorKind::UniqueViolation
                        | ErrorKind::ForeignKeyViolation
                        | ErrorKind::NotNullViolation
                        | ErrorKind::CheckViolation
                ) || matches!(
                    db_err.code().as_deref(),
                    Some("23505" | "23503" | "23502" | "23514" | "23P01")
                ) {
                    return false;
                }
                match db_err.code().as_deref() {
                    Some("40P01" | "40001") => true,
                    // SQLite primary/extended busy/locked codes (1..4 digits); PG SQLSTATEs are
                    // always 5 chars (e.g. `42501`, `22021`) so `len() <= 4` prevents collisions.
                    Some(code_str) if code_str.len() <= 4 => code_str
                        .parse::<i32>()
                        .is_ok_and(|c| c > 0 && matches!(c & 0xff, 5 | 6)),
                    _ => false,
                }
            }
            _ => false,
        };
    }
    if let Some(sql_err) = err.sql_err()
        && matches!(
            sql_err,
            sea_orm::SqlErr::UniqueConstraintViolation(_)
                | sea_orm::SqlErr::ForeignKeyConstraintViolation(_)
        )
    {
        return false;
    }
    is_transient_error_text(&format!("{err:#?}"))
}

pub(super) fn is_transient_error_text(debug_text: &str) -> bool {
    let lower = debug_text.to_ascii_lowercase();
    // Never retry domain/validation/constraint/external/IO errors even if text mentions "locked".
    if lower.contains("unique constraint")
        || lower.contains("foreign key constraint")
        || lower.contains("not null constraint")
        || lower.contains("not-null constraint")
        || lower.contains("check constraint")
        || lower.contains("exclusion constraint")
        || lower.contains("error communicating with database:")
        || lower.contains("23505")
        || lower.contains("23503")
        || lower.contains("23502")
        || lower.contains("23514")
        || lower.contains("23p01")
        || lower.contains("validation {")
        || lower.contains("badrequest(")
        || lower.contains("forbidden(")
        || lower.contains("unauthorized(")
        || lower.contains("notfound(")
        || lower.contains("conflict(")
        || lower.contains("external(")
        || contains_io_error_token(&lower)
    {
        return false;
    }

    // PostgreSQL transient deadlock (40P01) / serialization failure (40001), SQLSTATE-scoped
    if lower.contains("\"40p01\"")
        || (lower.contains("(40p01)") && !lower.contains("=(40p01)"))
        || lower.contains("sqlstate 40p01")
        || lower.contains("code: 40p01")
        || lower.contains("deadlock detected")
        || lower.contains("\"40001\"")
        || (lower.contains("(40001)") && !lower.contains("=(40001)"))
        || lower.contains("sqlstate 40001")
        || lower.contains("code: 40001")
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
        || lower.contains("code: 5,")
        || lower.contains("code: 6,")
        || lower.contains("code: 261,")
        || lower.contains("code: 262,")
        || lower.contains("code: 517,")
        || lower.contains("code: 518,")
        || lower.contains("code: 773,")
        || lower.contains("(code: 5)")
        || lower.contains("(code: 6)")
        || lower.contains("(code: 261)")
        || lower.contains("(code: 262)")
        || lower.contains("(code: 517)")
        || lower.contains("(code: 518)")
        || lower.contains("(code: 773)")
}
