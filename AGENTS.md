# Marquee v2.0 — Agent & Contributor Instructions

This file defines the non-negotiable engineering invariants for **Marquee v2.0**. Keep it lean, accurate, and grounded in [`docs/V2_DESIGN.md`](./docs/V2_DESIGN.md).

---

## 1. Workspace Architecture (6-Crate DAG)

Maintain a strict one-way dependency graph across workspace crates:

```text
marquee-domain ──▶ marquee-db ──────────────┐
       │                                    ▼
       └──────────▶ marquee-integrations ──▶ marquee-core ──▶ marquee-arr-v3
                                                  │                │
                                                  └────────────────┴──▶ marquee-server
```

- **`marquee-domain`:** Pure Rust types, typed ID newtypes, enums, release parser, quality scorer, naming templates, hygiene checks, and download state machines. **Zero** `sqlx`/`sea-orm`, **zero** `axum`, **zero** `tokio`, **zero** HTTP clients.
- **`marquee-db`:** Squashed & incremental v2 migrations, SeaORM entities, `DbPools` (SQLite R/W split + PostgreSQL), `PgLockExt` / `acquire_tx_advisory_lock_key` dialect helpers, SQL pagination, and atomic rollup maintenance.
- **`marquee-integrations`:** Pluggable target traits & adapters (`DownloadClient`, `IndexerClient`, `MediaServerClient`, `NotificationChannel`, `ImportListProvider`, `AuthProvider`), metadata/quality-sync clients, `ffprobe` wrapper, and `HttpResilience` (rate limits, retries, circuit breakers, persistent ETag cache). **No** direct DB table ownership for core domain entities.
- **`marquee-core`:** Application services (`AuthService`, `ConfigStore`, `LibraryService`, `CatalogService`, `TargetService`, `TagService`, `QualityService`, `ScannerService`, `ImportService`, `AcquisitionService`, `IntegrationService`, `JobEngine`, `OutboxDispatcher`, `HealthService`, read-only `ReadModelService`), plus `bootstrap` (initial roles/defaults/`ALL_JOB_SPECS` schedules) and `http_cache`. Single source of truth for all business rules and transactions.
- **`marquee-arr-v3`:** Pure DTO compatibility bridge (`/api/v3/*`, `/radarr/api/v3/*`, `/sonarr/api/v3/*`, `/arr/library/{library_id}/api/v3/*`) delegating exclusively to `marquee-core` services. **Never** query SeaORM directly from `marquee-arr-v3`.
- **`marquee-server`:** Thin binary entry point, CLI, Axum `/api/v1/*` handlers, `utoipa` OpenAPI 3.1 generation, SSE stream, security middleware, and embedded `ui/dist/`.

---

## 2. Hard Engineering Invariants

1. **100% `rustls` — Zero OpenSSL:** Never add crates or features that pull in `openssl-sys` or `native-tls`.
2. **Dual SQLite + PostgreSQL Compatibility (Single-Instance):** Every migration, index, `CHECK` constraint, `OnConflict` upsert, and query must work identically on **SQLite** and **PostgreSQL** and pass CI on both engines. Confine all dialect differences inside `marquee-db`.
3. **Compile-Time Read/Write Separation:**
   - HTTP `GET` handlers must only accept `ReadDb` (`DbPools::read()`). Never perform DB writes during `GET` requests (including token/feed initialization or PIN state mutation).
   - SQLite writes run through a `max_connections(1)` pool using `BEGIN IMMEDIATE`; reads run through a separate read-only pool (`max_connections(8)`).
   - Never hold a DB write transaction open across external HTTP calls, Argon2 hashing, or slow disk/process I/O (`ffprobe`, file copies).
   - When rebuilding SQLite tables via `sqlite_rebuild.rs`, recreate **every** index, unique index, and foreign key so SQLite and PostgreSQL schemas never drift.
4. **Zero Mutable Global State (`OnceLock`):** Never introduce process-global mutable caches, mutex maps, semaphores, rate limiters, or cooldown maps. All runtime state lives inside instance-owned `AppRuntime` (`Arc<AppState>`) for clean test isolation and deterministic lifecycle.
5. **No External Runtime Dependencies:** Single self-contained binary + DB only (no Redis, separate Node servers, or external queues/brokers).
6. **Persistent Jobs & Transactional Outbox:**
   - Long-running operations (scans, refreshes, organize/rename, syncs, backups) enqueue into `jobs` (`202 Accepted` `{ job_id }`) and respect `CancellationToken` graceful drain.
   - External side effects after DB commits (media server refreshes, notifications, Cross-Seed webhooks) go through `outbox_events` inside the same write transaction.
7. **Reverse Proxy, Zero-Escape RBAC & Wholly-Owned IAM:**
   - Honor `X-Forwarded-*` and Forward-Auth headers **only** when the TCP peer IP matches `TRUSTED_PROXIES`.
   - Enforce `csrf_guard_middleware` on cookie-authenticated `/api/v1/*` mutations (`X-Requested-With: Marquee` + `Origin` checks).
   - Encrypt all secrets stored in DB tables with ChaCha20-Poly1305; never log plaintext secrets, API keys, tokens, or unredacted job error strings; wrap core password/token inputs in `SecretString` (never plaintext `#[derive(Debug)]`).
   - **Zero-Escape RBAC:** Every `/api/v1/*` and `/api/v3/*` route must explicitly declare a typed permission/session policy (verified by automated route-matrix tests). Keep `/api/v3/*` permissions at least as strict as `/api/v1/*`.
   - **Interactive Session Control Plane:** Reject `AuthMethod::ApiKey` on `/iam/*`, `/invites*`, `/security/*`, `/settings/auth*`, `/settings/general` security fields (`trusted_proxies`, `public_url`, `frame_ancestors`), `/system/backups/*/restore*`, `/account/{plex,mdblist,trakt}*`, and `/import-lists/providers/trakt/oauth/*`.
   - **Wholly-Owned IAM:** Reload live actor permissions inside `write_tx` (`resolve_actor_permissions_tx` + `expand_role_permissions`), require `is_effective_admin()` for system `Admin` mutations, preserve `user_roles.source` (never overwrite IdP-synced roles as `manual`), scope federated identities by issuer/origin, keep `user_identities` strictly login-only (never store non-login keys like MDBList there), and preserve usable last-Admin lockout protection.
   - **Config & Backup Safety:** Route persistent settings through `ConfigStore` + the settings/backup registry — never write dynamic per-entity rows directly to `settings`.
8. **Type-Safe Frontend Contract & Responsive UI:**
   - Annotate 100% of `/api/v1/*` endpoints with `utoipa` and keep `ui/src/api/schema.d.ts` in sync via `openapi-typescript`.
   - Frontend API calls go through `ui/src/lib/api.ts` (respecting `PUBLIC_URL` subpath routing) and typed `ui/src/api/*` modules.
   - Maintain mobile-first responsive invariants (`390px` & `768px`, zero horizontal overflow, `text-base sm:text-sm` on inputs/selects, `dvh`, no hover-only actions).
9. **Dependency Freshness Policy:**
   - Centralize all crate versions in root `[workspace.dependencies]` and keep `deny.toml` enforced (banning `openssl-sys`, `native-tls`, `serde_yaml`, and `serde_yml`).
   - Always resolve latest stable compatible packages when adding dependencies; keep `ui/` pinned on TypeScript `~6.0.x` until TypeScript 7.1+ Content Mappers and Vue Language Tools v4 reach stable GA.

---

## 3. Module Ownership, Core-vs-Sidecar Boundaries & Code Documentation

Keep modules cohesive and self-documenting so features are never "tacked on" to unrelated or top-level files:

1. **Core Kernel vs. Strictly 1-Way Sidecars (Never Tack Sidecar Logic Onto Core):**
   - **Core Kernel** (`auth/`, `iam/`, `external_auth/`, `libraries/`, `catalog/`, `targets/`, `scanner/`, `importer/`, `quality/`, `routing/`, `acquisition/`, `jobs/`, `outbox/`, `config_store/`) must **never** import sidecar modules or sidecar SeaORM entities (`requests`/`media_requests`, `invites`/`user_invites`, `watchlist`/`user_watchlist_items`, `import_lists`). Core exposes narrow lifecycle hooks/registries (`RoleDeleteGuard`, `IdentityLifecycleHook`, `TargetLifecycleHook`, `SettingDescriptor`, `JobSpec`) that sidecars plug into.
   - **Sidecars** (`requests/`, `invites/`, `watchlist/`, `import_lists/`) must **never** directly query or mutate core auth/RBAC/identity tables (`users`, `roles`, `user_roles`, `role_permissions`, `user_identities`, raw `settings`); they call scoped Core service contracts and `ActorContext`.
2. **Top-Down Pluggable Target Frameworks (Mirror `downloads/`):**
   - Multi-provider integrations (`downloads/`, `media_servers/`, `notifications/`, `lists/`, `auth_providers/`) keep the trait, declarative `*Capabilities`, shared helpers, and factory in `mod.rs`, with **one dedicated file/module per target** (e.g., `media_servers/{plex/, jellyfin.rs, silo.rs}`).
   - **Orchestrators coordinate; adapters own quirks:** Keep all external HTTP calls, headers, and protocol quirks strictly inside `marquee-integrations` (never raw `reqwest` in `marquee-core` or `marquee-server`). Consult [`docs/EXTERNAL_API_REFERENCE.md`](./docs/EXTERNAL_API_REFERENCE.md) before calling external APIs.
3. **One Clear Responsibility per File/Module (Scope & Boundary Ownership — Never Arbitrary Line Counts):**
   - A file owns one cohesive domain responsibility, state machine, or target—there is **no per-file line-count limit**. Never split a single-scope module just to hit an arbitrary line number (which weakens private struct encapsulation and wastes tokens).
   - Split modules strictly along **architectural or invariant boundaries**: (a) separating external/disk I/O (`disk.rs`) from pure DB `write_tx` commits (`commit.rs`) so transactions cannot span I/O, (b) keeping one dedicated file/folder per concrete provider/target, (c) keeping Vue state/fetching in `composables/`, reusable modals/cards in `components/`, and page orchestration in `views/`, and (d) never creating generic `helpers.rs` / `utils.rs` dumping grounds.
4. **Codebase Map, Workspace Skills & Living Architecture Docs:**
   - Start with [`docs/CODEBASE_MAP.md`](./docs/CODEBASE_MAP.md) for the live directory, module ownership, shared helpers, and architectural guard test map.
   - **Keep Living Docs in Sync:** Whenever you add or split a module/submodule, pluggable target/provider, reusable shared helper (Rule of Two), or architectural guard test, update [`docs/CODEBASE_MAP.md`](./docs/CODEBASE_MAP.md) (and [`docs/EXTERNAL_API_REFERENCE.md`](./docs/EXTERNAL_API_REFERENCE.md) for new external API endpoints) in the same commit.
   - Activate the matching workspace skill in `.agents/skills/` before editing: `sea-orm-2` (SeaORM 2.0 queries/entities/transactions), `axum-utoipa-contract` (Axum 0.8 + utoipa 6 HTTP routes/DTOs/OpenAPI), `marquee-ui-frontend` (Tailwind v4, Reka UI 2, `@/lib/http`, i18n, responsive UI), `marquee-testing-and-ci` (fast `nextest`/Vitest/Postgres parity/`ci-check.sh`), `marquee-rbac-guard` (routes/RBAC/IAM/auth/sidecars), `marquee-pluggable-target` (integration targets & external APIs), `marquee-migration-and-parity` (migrations/DB/settings/backups/jobs), `marquee-wave-review` (fast read-only diff review before committing any multi-file wave), and `marquee-code-audit` (incremental code audits & pre-feature audit gate).
   - Reference [`docs/V2_DESIGN.md`](./docs/V2_DESIGN.md) (system architecture & 82-table schema overview) and [`docs/EXTERNAL_API_REFERENCE.md`](./docs/EXTERNAL_API_REFERENCE.md) (external API endpoints & **Never Use** rules).
5. **File/Module Headers (Required & CI-Enforced):**
   - **Rust:** Start every non-generated module (`crates/*/src/**/*.rs`, excluding `entities/` and `migration/`) with a concise `//!` header (3–8 lines) stating: (a) what this module owns, (b) what it explicitly does *not* own (where adjacent responsibilities live), and (c) key invariants or quirks (TX boundaries, advisory locks, RBAC/scoping, external API quirks). Enforced by `crates/marquee-core/tests/sidecar_boundaries.rs`.
   - **TypeScript / Vue:** Add a concise top-of-file `/** ... */` JSDoc block on `ui/src/{api,stores,lib,composables,views}/` and reusable components describing role, state ownership, and key props/RBAC expectations.
6. **Public Contract Docs (`///`):**
   - Document public types/enums in `marquee-domain`, trait contracts and adapter quirks in `marquee-integrations`, and primary service/orchestrator entry points in `marquee-core`—focusing on **invariants, side effects (outbox/events/jobs), and error conditions** rather than restating function names.
   - Skip redundant prose comments on mechanical SeaORM entity fields or self-explanatory `utoipa` DTO structs.
7. **Inline Comments & Rustdoc Hygiene:**
   - Use inline `//` comments only to explain *why* non-obvious logic exists (dialect quirks, lock ordering, protocol workarounds).
   - Keep rustdoc intra-doc links valid (`RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`).

---

## 4. Fast Verification Cheatsheet

Versioned Git hooks in [`.githooks/`](./.githooks/) (enabled via `git config core.hooksPath .githooks`) run fast staged checks on `pre-commit` and the path-filtered local CI gate ([`scripts/ci-check.sh`](./scripts/ci-check.sh)) on `pre-push`.

```bash
# Full local CI gate (UI audit/i18n/test/build, cargo-deny, trivy fs, clippy, rustdoc, nextest, OpenAPI parity)
./scripts/ci-check.sh

# Fast local Rust inner loop (cargo-nextest, 15s slow-timeout; use --workspace -E to keep unified feature cache)
cargo nextest run -P fast --workspace -E 'package(marquee-core) & test(foo)'

# Full workspace CI test suite (SQLite + boundary/header/RBAC/OpenAPI guards)
cargo nextest run -P ci --workspace

# PostgreSQL 17 dual-DB parity (when TEST_POSTGRES_URL is set)
cargo nextest run -P ci --workspace -E 'package(marquee-db) | (package(marquee-core) & (test(pg_concurrent_) | test(postgres_parity)))'

# Lint, rustdoc & supply-chain checks
cargo clippy --workspace --all-targets -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
cargo deny check

# Regenerate OpenAPI & TypeScript schema after /api/v1/* DTO or route changes
cargo run -p marquee-server -- openapi --output ui/openapi.json
cd ui && npm run api:gen && npm run build && npm run i18n:check && npm test
```

---

## 5. Mandatory Code Audit Gate & Quota-Efficient Review Engine (v2)

Prevent giant rewrites while keeping token burn low through **per-wave pre-commit diff reviews** and **per-slice steady-state delta audits** backed by [`scripts/audit-slices.tsv`](./scripts/audit-slices.tsv) and [`scripts/audit-risk-tier.sh`](./scripts/audit-risk-tier.sh).

### One Vertical Wave per Commit, Two-Speed Review Funnel & Subagent Model Discipline
- Keep every wave focused: target `<= 1,500` non-test production lines (`MARQUEE_WAVE_WARN_LINES=1500` warns, `MARQUEE_WAVE_MAX_LINES=2500` hard-blocks in `.githooks/pre-commit` / `scripts/ci-check.sh`, **excluding test files**, generated OpenAPI/schema/entities/lockfiles, and docs; override only for mechanical splits/renames with `MARQUEE_ALLOW_LARGE_COMMIT=1`). Never penalize a commit for thorough tests.
- Never stack multiple waves uncommitted: verify and commit Wave N before starting Wave N+1.
- **Two-Speed Review Funnel (Zero Double-Auditing):**
  - **Standalone 1-commit bugfixes / isolated waves:** Run `./scripts/audit-risk-tier.sh --wave-brief` and follow `marquee-wave-review` (`"Gemini Carbon (High)"` or `"Gemini Neon (XHigh)"` for zero-threshold critical seams & `>= 80L` auth/IAM/DB/backup/crypto; `"Gemini Neon (High)"` for other standalone `>= 80L` Tier 1; `"Gemini Neon (Medium)"` for Tier 2 Rust or `< 80L` surgical Tier 1; `"Gemini Helium (High)"` for Tier 2 UI).
  - **Planned multi-wave features & rewrites (Waves `1..N`):** During intermediate waves `1..N-1`, skip heavy multi-auditor passes (rely on `clippy`, targeted `nextest`, static guards, and at most a single `"Gemini Neon (High)"` pass if an intermediate wave touches migration `down()` or destructive FS moves). Spend your dual-frontier **`"Gemini Carbon (High)"` + `"Gemini Neon (High)"`** audit **once after final Wave `N`** via `./scripts/audit-risk-tier.sh --feature-brief <pre_wave_1_sha> [--spec docs/<FEATURE>_TECH_SPEC.md]` when the complete vertical feature is wired end-to-end.
- **Explicit Frontier Subagent Models (`NEVER` Use `"inherit"`, `Orchestrator (...)`, or Generic `"pro"`/`"flash"` on Audits):** Generic `invoke_subagent` tier aliases (`"pro"` / `"flash"`) route to `Helium` / `Hydrogen` rather than `Carbon` or `Neon`, while `"inherit"` clones nested `Orchestrator` loops. Always pass the explicit Gemini 4 model prescribed by `audit-risk-tier.sh` (`"Gemini Carbon (High)"`, `"Gemini Neon (XHigh)"`, `"Gemini Neon (High)"`, `"Gemini Neon (Medium)"`, or `"Gemini Helium (High)"` / `"Gemini Helium (Medium)"`) and hand subagents the pre-packed `/tmp/marquee-*-brief*.md` packet (`<= 3–4` turns, zero re-checking of CI static-guard invariants).
- Explicitly test all recurring semantic defect classes on every relevant change:
  1. **Destructive + alternate paths:** `Move` + `Copy` (+ `Hardlink`), delete/recycle-bin, and failure rollback.
  2. **Migration `down()` with populated FK children:** never delete child rows before calling `Migrator::down()` (use `assert_sqlite_migration_down_up_preserves_tables` and full index/FK recreation in `sqlite_rebuild.rs`).
  3. **Invalid / foreign / duplicate / empty IDs on every new API array:** `[999_999_999]`, `[other_parent_child_id]`, `[valid, valid]`, `[]` → `400`/`404`, never `500`.
  4. **Lock ordering across concurrent `write_tx`s on PostgreSQL:** single `acquire_tx_advisory_locks` call per `write_tx`, sorted+deduped IDs, canonical parent→child order, `pg_concurrent_*` tests run by `scripts/ci-check.sh`.
  5. **Core ↔ Sidecar & multi-pipeline seams:** enforce sidecar policies on Core mutations via `hooks.rs`, and preserve behavioral parity across offline `marquee-db/src/rollups/`, live search, delay bypass, `Clone to Advanced`, Arr v3, backups, and `bootstrap` repairs.
- Automated CI guards in `crates/marquee-core/tests/sidecar_boundaries.rs` block `std::fs`/`std::thread::sleep` inside `async fn`, ratchet legacy locked `.write_tx(...)` calls toward `.write_tx_retry(...)`, and verify 100% file coverage in `scripts/audit-slices.tsv`.

### Per-Slice Steady-State Audit Gate (`./scripts/audit-risk-tier.sh --status`)
- **Per-Slice Baselines (Decoupled From SemVer Bumps):** Each of the 19 canonical slices in `scripts/audit-slices.tsv` tracks its own last commit carrying an `Audit-Slices: <slice-id>, ...` trailer (or `Audit-Slices: all`), plus any uncommitted working-tree diff and embedded `crates/*/data/*.json` changes. Any commit (including a feature's final audit/polish commit) may carry `Audit-Slices:` without bumping `Cargo.toml` / `ui/package.json`, avoiding unnecessary full-workspace recompiles.
- **Risk-Weighted Thresholds (any single trigger trips the gate before a *new* feature):**
  - **Zero-Threshold Critical Seams (`1` line):** Any touch in `crates/marquee-db/src/migration/*`, `crates/marquee-core/src/system/backups/*`, or `crates/marquee-core/src/crypto.rs`.
  - **Tier 1 Slice / Pool:** `>= 400` added prod lines (or `>= 10` touched files) in a single Tier 1 slice, or `>= 900` added prod lines combined across Tier 1.
  - **Tier 2 Slice / Pool:** `>= 1,200` added prod lines in a single Tier 2 slice, or `>= 2,500` added prod lines combined across Tier 2 (Tier 3 display/read-model changes are exempt).
- **Multi-Wave Feature & Rewrite Rhythm:**
  1. Before starting **Wave 1 of a new feature**, run `./scripts/audit-risk-tier.sh --status`. If prior unrelated slices tripped the gate, propose running `marquee-code-audit` on those dirty slices first (unless waived by the user).
  2. Build Waves `1..N` without pausing mid-feature for full slice audits, then run **one cohesive post-feature audit** (`./scripts/audit-risk-tier.sh --feature-brief <pre_wave_1_sha> [--spec docs/<FEATURE>_TECH_SPEC.md]`) once Wave `N` lands, fix findings, and include `Audit-Slices: <slice-id-1>, <slice-id-2>` in the final commit message.

---

## 6. Versioning, Changelog & Git Remote Policy

- **SemVer 2.0 (`MAJOR.MINOR.PATCH[-rc.N]`):** Keep root `Cargo.toml` (`[workspace.package]`), `ui/package.json`, and the top entry of root `changelog.json` strictly in sync (verified by `marquee-core` unit tests).
  - Bump `PATCH` (or `-rc.N` while in release-candidate phase) for user-facing RC/release cuts, `MINOR` for new feature releases, and `MAJOR` for breaking releases (internal `Audit-Slices:` checkpoints do **not** require a SemVer bump).
  - On user-facing changes (`feat`, `fix`, `perf`, UI/API improvements), add concise bullets under `new`, `improved`, or `fixed` in `changelog.json` (which powers the in-app **What's New** modal and **Update Available** preview). Finalize and group entries at each `chore(audit):` checkpoint before promoting to `main`.
- **Active Push Remote & Branch:** GitHub `github` (`https://github.com/Marqueemedia/marquee.git`) on branch `develop` (for fast-path Docker test builds). Promote to `main` only when requested.
  - **Local-First `develop` Fast-Path & Gated `main`/Release CI:** Only pushes to `develop` skip the GitHub lint/audit/test jobs in [`.github/workflows/ci-docker.yml`](./.github/workflows/ci-docker.yml) and fast-path straight to `docker-build` (with container Trivy scan) → `docker-manifest`, relying on 100% local verification via `.githooks/pre-push` / `./scripts/ci-check.sh` (UI audit/i18n/tests/build, `cargo-deny`, Trivy fs, Clippy, Rustdoc, SQLite Nextest, ephemeral local PostgreSQL dual-DB parity, OpenAPI parity, and clean-tree check). Pushes to **`main`** and **`v*` tags**, pull requests, and manual `workflow_dispatch` runs **always** execute the full 4-job GitHub CI gate (`ui-and-security`, `rust-lint-doc`, `rust-test-openapi`, `test-postgres`) and block Docker image publishing unless every job succeeds. Never bypass `pre-push` (`--no-verify`) on code pushes unless explicitly requested.
