---
name: marquee-testing-and-ci
description: >-
  Fast local test, lint, OpenAPI parity, PostgreSQL dual-DB parity, and CI
  verification workflows for Marquee v2. Activate whenever running Rust tests
  (cargo-nextest), UI tests (Vitest), clippy/rustdoc/cargo-deny, or ./scripts/ci-check.sh.
---

# Marquee v2 — Fast Testing & Local CI Runbook

Use this skill to keep verification fast, accurate, and aligned with `.githooks/pre-push` and `.github/workflows/ci-docker.yml`.

## Canonical Files
- Nextest profiles (`default`, `fast`, `ci`): [.config/nextest.toml](../../../.config/nextest.toml)
- Local CI runner: [scripts/ci-check.sh](../../../scripts/ci-check.sh)
- Architectural & boundary guards: [crates/marquee-core/tests/sidecar_boundaries.rs](../../../crates/marquee-core/tests/sidecar_boundaries.rs)
- Audit slice tracker: [scripts/audit-risk-tier.sh](../../../scripts/audit-risk-tier.sh)

## Fast Inner-Loop Commands

1. **Targeted Rust Tests (Unified Feature Cache):**
   Always pass `--workspace -E '...'` rather than bare `-p <crate>` when hopping between crates so Cargo reuses one compiled feature graph:
   ```bash
   # Single test or module in one crate (15s slow-timeout)
   cargo nextest run -P fast --workspace -E 'package(marquee-core) & test(foo)'

   # Architectural / header / RBAC / boundary guards
   cargo nextest run -P fast --workspace -E 'package(marquee-core) & test(sidecar_boundaries)'

   # Full workspace CI profile (SQLite + all guards, fail-fast = false)
   cargo nextest run -P ci --workspace
   ```

2. **PostgreSQL 17 Dual-DB & Concurrency Parity:**
   When `TEST_POSTGRES_URL` is set (or via `./scripts/ci-check.sh`, which auto-starts an ephemeral local Postgres):
   ```bash
   cargo nextest run -P ci --workspace -E 'package(marquee-db) | (package(marquee-core) & (test(pg_concurrent_) | test(postgres_parity)))'
   ```
   - Name new concurrent PostgreSQL deadlock/locking tests `pg_concurrent_*` so `scripts/ci-check.sh` picks them up automatically.

3. **Lint, Rustdoc & Supply Chain:**
   ```bash
   cargo clippy --workspace --all-targets -- -D warnings
   RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
   cargo deny check
   ```

4. **Frontend & OpenAPI Parity:**
   ```bash
   # After any /api/v1/* route or DTO edit
   cargo run -p marquee-server -- openapi --output ui/openapi.json
   cd ui && npm run api:gen && npm run typecheck && npm run i18n:check && npm test && npm run build
   ```

5. **Full Local CI Gate (Before Pushing):**
   ```bash
   ./scripts/ci-check.sh
   # Targeted flags when iterating locally:
   # ./scripts/ci-check.sh --skip-trivy --skip-pg
   ```

## Mandatory Semantic Defect Test Matrix
Whenever a change touches these areas, explicitly add or run tests covering:
- **File operations:** `Move` + `Copy` (+ `Hardlink`), delete/recycle-bin, and failure rollback.
- **Migrations:** `Migrator::down()` → `up()` with **populated parent + child FK rows** (`assert_sqlite_migration_down_up_preserves_tables`), never deleting child rows before `down()`.
- **API ID arrays:** `[999_999_999]` (invalid), `[other_parent_child_id]` (foreign), `[valid, valid]` (duplicate), and `[]` (empty) → `400`/`404`, never `500`.
- **PostgreSQL locks:** concurrent `pg_concurrent_*` test verifying deadlock-free canonical lock ordering.
- **Core ↔ Sidecar seams:** verify hooks, Arr v3 parity, backups (`create_backup` → `restore_backup` + `rotate-key`), and `bootstrap` repairs.
