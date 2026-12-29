---
name: marquee-migration-and-parity
description: >-
  Runbook for authoring SeaORM migrations, dual SQLite + PostgreSQL schema
  parity, ConfigStore/settings/backup safety, ReadDb/WriteDb transaction
  discipline, and background job registration in Marquee v2. Activate whenever
  creating/editing migrations, entities, marquee-db code, settings keys,
  system backups, or scheduled background jobs.
---

# Marquee v2 — Migration, Dual-Engine Parity & Backbone Runbook

Use this runbook whenever touching `marquee-db`, migrations, `settings`/`ConfigStore`, `system/backups.rs`, or `jobs/`.

## Canonical References
- Live Codebase Map: [docs/CODEBASE_MAP.md](../../../docs/CODEBASE_MAP.md)
- System Architecture Blueprint: [docs/V2_DESIGN.md](../../../docs/V2_DESIGN.md)
- SQLite Rebuild Helper: [crates/marquee-db/src/migration/sqlite_rebuild.rs](../../../crates/marquee-db/src/migration/sqlite_rebuild.rs)
- Dialect Lock Helpers: [crates/marquee-db/src/pools.rs](../../../crates/marquee-db/src/pools.rs) (`PgLockExt`, `acquire_tx_advisory_lock_key`)
- Seed & Default Schedules: [crates/marquee-core/src/bootstrap.rs](../../../crates/marquee-core/src/bootstrap.rs)

## Non-Negotiable Rules

1. **Exact SQLite ↔ PostgreSQL Schema Parity:**
   - Every migration must work identically on **both** SQLite and PostgreSQL (`up` AND `down`).
   - When modifying `CHECK` constraints or columns on SQLite via `run_sqlite_table_rebuild`, **audit the original table migration(s) and recreate EVERY index, unique index, and foreign key** on the rebuilt table (missing index recreation causes silent SQLite/Postgres parity drift, as occurred with `idx_media_requests_target` in `m0016`).
   - **Never delete child FK rows before testing `Migrator::down()`:** populate parent + child FK rows first, then run `assert_sqlite_migration_down_up_preserves_tables` (`crates/marquee-db/tests/schema_and_pools/common.rs`) so `PRAGMA foreign_key_check` and exact preserved table row counts prove `down()` → `up()` does not silently cascade-wipe data.
   - Keep `marquee-db` free of domain heuristics and application policy — pass policy structs from `marquee-core` instead of parsing raw `settings` JSON inside `marquee-db`, and put default seed rows/schedules in `marquee-core::bootstrap` (not `marquee-db`).
   - Confine all SQLite/PostgreSQL dialect differences (such as `FOR UPDATE` / `pg_advisory_xact_lock`) inside `marquee-db` via `PgLockExt` and `acquire_tx_advisory_lock_key`.
   - **Canonical PostgreSQL Lock Ordering:** collect all advisory lock keys up front and call `acquire_tx_advisory_locks` **at most once per `write_tx`** (enforced statically by `crates/marquee-core/tests/sidecar_boundaries.rs`). Sort and dedup ID lists before batch `FOR UPDATE` / DML, lock tables parent→child (`roles(Admin) -> settings(auth) -> roles sorted -> users sorted` for IAM), and name concurrent PostgreSQL deadlock tests `pg_concurrent_*` so `scripts/ci-check.sh` runs them automatically against ephemeral PostgreSQL.

2. **Settings, `ConfigStore` & Backup Round-Trip Safety:**
   - **Never** write dynamic per-entity rows (e.g. `invite.target_plex.{id}`) into the global `settings` KV table — add proper typed columns or a dedicated table with proper foreign keys instead.
   - Always go through `ConfigStore` (consistent `"setting:{key}"` AAD, cache/epoch invalidation) rather than raw `settings_entity` upserts.
   - Any new persistent `settings` key must be registered with its validator and backup policy (or explicitly excluded if ephemeral/operational) so `create_backup` → `restore_backup` never breaks!
   - Any new encrypted column or per-provider ChaCha20-Poly1305 AAD pattern **must** be wired into `rotate_database_secret_key` (`crates/marquee-core/src/system/backups.rs`) and covered by `full_multi_subsystem_backup_restore_and_secret_key_rotation` so `marquee rotate-key` never fails with AEAD mismatch.

3. **`ReadDb` / `WriteDb` & Transaction Discipline:**
   - HTTP `GET` handlers must **only** use `DbPools::read()` — zero DB writes on `GET`.
   - Never hold a `write_tx` open across external HTTP calls, `ffprobe`, Argon2 hashing, or slow filesystem copies.
   - Prefer `DbPools::write_tx_retry` for idempotent write transactions prone to SQLite busy contention or Postgres deadlocks (`40P01`).

4. **Background Jobs & Shutdown Hygiene:**
   - Always redact job error strings via `redact_secrets_in_text()` before persisting to `jobs.error_message`, `job_schedules.last_message`, or publishing `DomainEvent::JobFailed`.
   - Honor `CancellationToken` cleanly and distinguish server shutdown (requeue cleanly) from user cancellation.
   - Register every scheduled job in the unified `JobSpec` registry (`ALL_JOB_SPECS` in `crates/marquee-core/src/jobs/spec.rs`) so `bootstrap.rs`, `JobEngine`, `/api/v1/*`, and `/api/v3/*` stay in lockstep.

## Verification Checklist
1. Run migration + schema parity tests on SQLite (and PostgreSQL whenever `TEST_POSTGRES_URL` is available):
   ```bash
   cargo nextest run -P fast -p marquee-db
   cargo nextest run -P fast -p marquee-core --test integration
   ```
2. Verify `create_backup` → `restore_backup` passes if any `settings` key was touched.
3. Verify `cargo clippy --workspace --all-targets -- -D warnings` and `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`.
