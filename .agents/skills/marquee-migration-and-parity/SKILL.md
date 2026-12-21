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
- Backbone & Parity Audit: [docs/RBAC_ZERO_ESCAPE_AND_SENIOR_PLAN.md](../../../docs/RBAC_ZERO_ESCAPE_AND_SENIOR_PLAN.md)
- Architecture Direction: [docs/ARCHITECTURE_DIRECTION_AND_HANDOFF.md](../../../docs/ARCHITECTURE_DIRECTION_AND_HANDOFF.md)
- SQLite Rebuild Helper: [crates/marquee-db/src/migration/sqlite_rebuild.rs](../../../crates/marquee-db/src/migration/sqlite_rebuild.rs)

## Non-Negotiable Rules

1. **Exact SQLite ↔ PostgreSQL Schema Parity:**
   - Every migration must work identically on **both** SQLite and PostgreSQL (`up` AND `down`).
   - When modifying `CHECK` constraints or columns on SQLite via `run_sqlite_table_rebuild`, **audit the original table migration(s) and recreate EVERY index, unique index, and foreign key** on the rebuilt table (missing index recreation causes silent SQLite/Postgres parity drift, as occurred with `idx_media_requests_target` in `m0016`).
   - Keep `marquee-db` free of domain heuristics and application policy — pass policy structs from `marquee-core` instead of parsing raw `settings` JSON inside `marquee-db`.

2. **Settings, `ConfigStore` & Backup Round-Trip Safety:**
   - **Never** write dynamic per-entity rows (e.g. `invite.target_plex.{id}`) into the global `settings` KV table — add proper typed columns or a dedicated table with proper foreign keys instead.
   - Always go through `ConfigStore` (consistent `"setting:{key}"` AAD, cache/epoch invalidation) rather than raw `settings_entity` upserts.
   - Any new persistent `settings` key must be registered with its validator and backup policy (or explicitly excluded if ephemeral/operational) so `create_backup` → `restore_backup` never breaks!

3. **`ReadDb` / `WriteDb` & Transaction Discipline:**
   - HTTP `GET` handlers must **only** use `DbPools::read()` — zero DB writes on `GET`.
   - Never hold a `write_tx` open across external HTTP calls, `ffprobe`, Argon2 hashing, or slow filesystem copies.
   - Prefer `DbPools::write_tx_retry` for idempotent write transactions prone to SQLite busy contention or Postgres deadlocks (`40P01`).

4. **Background Jobs & Shutdown Hygiene:**
   - Always redact job error strings via `redact_secrets_in_text()` before persisting to `jobs.error_message`, `job_schedules.last_message`, or publishing `DomainEvent::JobFailed`.
   - Honor `CancellationToken` cleanly and distinguish server shutdown (requeue cleanly) from user cancellation.
   - Keep scheduled job metadata (`kind`, default interval, dedup key, queue class, priority, RBAC permission, handler) synchronized in one place (and update `marquee-core`, `marquee-server`, and `marquee-arr-v3` until unified into `JobSpec`).

## Verification Checklist
1. Run migration + schema parity tests on SQLite (and PostgreSQL whenever `TEST_POSTGRES_URL` is available):
   ```bash
   cargo test -p marquee-db
   cargo test -p marquee-core --test integration
   ```
2. Verify `create_backup` → `restore_backup` passes if any `settings` key was touched.
3. Verify `cargo clippy --workspace --tests -- -D warnings` and `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`.
