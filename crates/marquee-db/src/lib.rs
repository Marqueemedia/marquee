//! Database persistence layer for Marquee v2 across SQLite and PostgreSQL.
//!
//! Owns `entities`, `migration`, `pagination`, `pools` (`DbPools`, `ReadDb`), and `rollups`
//! for atomic denormalized counters. Does *not* own business rules, authorization, or HTTP
//! handlers (`marquee-core` / `marquee-server`).
//! Invariant: all SQLite vs. PostgreSQL dialect differences stay confined inside `marquee-db`.

#![forbid(unsafe_code)]

pub mod entities;
pub mod migration;
pub mod pagination;
pub mod pools;
pub mod rollups;

pub use pagination::{NormalizedPage, PageRequest, Paginated};
pub use pools::{
    DbEngine, DbPools, PgLockExt, ReadDb, acquire_tx_advisory_lock_key, acquire_tx_advisory_locks,
    create_isolated_postgres_test_db, drop_isolated_postgres_test_db,
};
