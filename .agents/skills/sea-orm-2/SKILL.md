---
name: sea-orm-2
description: >-
  SeaORM 2.0 and sea-orm-migration 2.0 query, entity, ActiveModel, transaction,
  and dual SQLite + PostgreSQL patterns for Marquee v2. Activate whenever writing
  or refactoring SeaORM 2.0 queries, entities, OnConflict upserts, write_tx_retry
  transactions, or database migrations in marquee-db or marquee-core.
---

# SeaORM 2.0 — Marquee v2 Patterns & Guardrails

Use this skill alongside [marquee-migration-and-parity](../marquee-migration-and-parity/SKILL.md) whenever writing SeaORM 2.0 queries, entities, or migrations. For detailed API snippets and 1.x → 2.0 differences, read [references/sea-orm-2-cheatsheet.md](./references/sea-orm-2-cheatsheet.md).

## Canonical Files
- Connection pools & `ReadDb`: [crates/marquee-db/src/pools/mod.rs](../../../crates/marquee-db/src/pools/mod.rs)
- `write_tx_retry` & PG locks: [crates/marquee-db/src/pools/tx.rs](../../../crates/marquee-db/src/pools/tx.rs)
- Entities (generated/maintained): [crates/marquee-db/src/entities/mod.rs](../../../crates/marquee-db/src/entities/mod.rs)
- SQLite table rebuild helper: [crates/marquee-db/src/migration/sqlite_rebuild.rs](../../../crates/marquee-db/src/migration/sqlite_rebuild.rs)
- Pagination helpers: [crates/marquee-db/src/pagination.rs](../../../crates/marquee-db/src/pagination.rs)

## Core Rules

1. **Compile-Time Read/Write Split:**
   - Read paths & HTTP `GET` handlers accept `ReadDb<'_>` (`pools.read()`) and query via `db.conn()`. Never take `&DatabaseConnection` from the writer pool for reads.
   - Write paths use `pools.write_tx_retry(|tx| Box::pin(async move { ... })).await` by default so transient SQLite `SQLITE_BUSY` and PostgreSQL deadlocks (`40P01` / `40001`) retry cleanly with jittered backoff.
   - Never hold a `DatabaseTransaction` across outbound HTTP calls, Argon2 hashing, `ffprobe`, or filesystem I/O. Split into I/O step → pure `write_tx_retry` commit.

2. **PostgreSQL Locking & Deadlock Prevention:**
   - Confine all dialect differences inside `marquee-db` via `PgLockExt` (`.for_update_if_pg(...)`) and `acquire_tx_advisory_locks`.
   - Call `acquire_tx_advisory_locks` **at most once per `write_tx`** with all keys collected up front (enforced by `sidecar_boundaries.rs`).
   - Always sort and dedup ID lists before batch `FOR UPDATE`, `UPDATE`, or `DELETE`, and lock parent tables before child tables.

3. **Dual SQLite + PostgreSQL Query & Upsert Parity:**
   - Avoid dialect-specific raw SQL unless branched explicitly on `db.get_database_backend()` (`DatabaseBackend::Postgres` vs `DatabaseBackend::Sqlite`) inside `marquee-db`.
   - For `OnConflict` upserts, verify the conflict target matches an existing `UNIQUE` index/constraint on **both** engines (PostgreSQL rejects `ON CONFLICT` without a matching unique index/constraint).
   - Prefer `sea_query::Expr` and typed `Column` filters over string-interpolated SQL; use `Statement::from_sql_and_values` only when SeaORM query builders cannot express the query.

4. **Entity & Migration Hygiene:**
   - Keep `crates/marquee-db/src/entities/*.rs` pure data mappings (`DeriveEntityModel`, `DeriveRelation`, `ActiveModelBehavior`); never put domain business logic or `marquee-core` policy there.
   - Guard migration `up()` / `down()` with `manager.has_table(...)` / `manager.has_column(...)` where appropriate so idempotent re-runs and rollbacks stay safe.
   - Whenever an API signature in `sea-orm 2.0` or `sea-query` is uncertain, query the **Context7 MCP** (`resolve-library-id` → `query-docs` for `sea-orm`) instead of guessing SeaORM 1.x APIs.

## Fast Verification
```bash
cargo nextest run -P fast --workspace -E 'package(marquee-db)'
cargo nextest run -P fast --workspace -E 'package(marquee-core) & test(sidecar_boundaries)'
```
