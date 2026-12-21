# Marquee v2.0 — System Architecture & Design Blueprint

> **Status:** Authoritative Living Architecture Specification  
> **Companion Docs:** [`AGENTS.md`](../AGENTS.md) · [`CODEBASE_MAP.md`](./CODEBASE_MAP.md) · [`EXTERNAL_API_REFERENCE.md`](./EXTERNAL_API_REFERENCE.md)  
> **Workspace Skills:** [`marquee-rbac-guard`](../.agents/skills/marquee-rbac-guard/SKILL.md) · [`marquee-pluggable-target`](../.agents/skills/marquee-pluggable-target/SKILL.md) · [`marquee-migration-and-parity`](../.agents/skills/marquee-migration-and-parity/SKILL.md)

---

## 1. Product & Engineering Goals

Marquee v2.0 replaces the fragmented **Sonarr + Radarr + Prowlarr + request/watchlist tooling** stack with a single self-contained Rust binary + embedded Vue 3 UI on one port (`9898`), with **zero external runtime dependencies** (no Redis, Node server, or external broker) and **100% `rustls`** (zero OpenSSL / `native-tls`).

Key design pillars:
- **Native Multi-Version Libraries:** A canonical `media_items` catalog decouples title metadata from user intent (`version_targets`), allowing side-by-side 4K Remux + 1080p Stream versions, multi-library routing rules, dynamic virtual libraries, and atomic maintained rollups.
- **Single-Instance Dual-Engine Database:** Identical schema, migrations, constraints, and queries across **SQLite** (WAL mode, R/W pool split) and **PostgreSQL 17**, enforced by automated 82-table parity tests.
- **Wholly-Owned IAM & Zero-Escape RBAC:** Central authentication, RBAC, session revocation, audit logging, and login federation live in the Core Kernel; every `/api/v1/*`, `/api/v3/*`, and SSE route enforces explicit typed policies.
- **Modular Core Kernel + Strictly 1-Way Sidecars:** Core media/IAM services never import feature sidecars (`requests`, `invites`, `watchlist`, `import_lists`); sidecars plug in via narrow transactional lifecycle hooks and call scoped Core contracts.
- **Top-Down Pluggable Target Frameworks:** External services (`downloads/`, `media_servers/`, `notifications/`, `lists/`, `auth_providers/`) expose a declarative trait + `*Capabilities` + factory in `mod.rs` with one dedicated adapter file per concrete target.
- **First-Class `*arr` v3 Compatibility:** Native `BIGINT` (`i64`) IDs give `marquee-arr-v3` O(1) indexed lookups across `/api/v3/*`, `/radarr/api/v3/*`, `/sonarr/api/v3/*`, and library-scoped `/arr/library/{library_id}/api/v3/*`.

---

## 2. 6-Crate Workspace DAG

Dependencies flow strictly one way; cycles and upward imports are forbidden:

```text
marquee-domain ──▶ marquee-db ──────────────┐
       │                                    ▼
       └──────────▶ marquee-integrations ──▶ marquee-core ──▶ marquee-arr-v3
                                                  │                │
                                                  └────────────────┴──▶ marquee-server
```

| Crate | Allowed Internal Deps | Owns | Forbidden |
| :--- | :--- | :--- | :--- |
| **`marquee-domain`** | None | Typed `i64`/UUID IDs (`ids.rs`), `define_str_enum!` enums (`enums.rs`), 13 canonical `Permission`s & `AuthPolicy` (`permissions.rs`), release `parser/`, `quality/` scorer, `naming/` templates, `hygiene.rs`, `routing.rs`, `download_state.rs`, `requests.rs` | `sea-orm`, `sqlx`, `tokio`, `axum`, `reqwest` |
| **`marquee-db`** | `marquee-domain` | `DbPools` (SQLite R/W split + Postgres), `ReadDb`, `PgLockExt` & `acquire_tx_advisory_lock_key`, SeaORM `entities/` (82 tables), dual-engine `migration/` (21 migrations) + `sqlite_rebuild.rs`, atomic `rollups.rs`, `pagination.rs` | Business policy, JSON `settings` parsing, `marquee-core` |
| **`marquee-integrations`** | `marquee-domain` | Pooled SSRF-safe `http.rs`, `resilience.rs` (RPS/retry/circuit breaker/ETag), `mediainfo.rs` (`ffprobe`), `cross_seed.rs`, pluggable targets (`downloads/`, `media_servers/`, `notifications/`, `lists/`, `auth_providers/`), `indexers/`, `metadata/`, `quality_sync/` | Direct DB ownership of core entities, `openssl-sys`, `native-tls` |
| **`marquee-core`** | `marquee-domain`, `marquee-db`, `marquee-integrations` | Single source of truth for business rules, transactions, `AppRuntime` (`runtime.rs`, zero `OnceLock` globals), `bootstrap.rs`, `ConfigStore`, `JobEngine`, `OutboxDispatcher`, Core Kernel services, and 4 1-way Sidecars | Direct `reqwest`, raw SQL dialect branches, sidecar imports in Core Kernel |
| **`marquee-arr-v3`** | `marquee-domain`, `marquee-core` | Pure Radarr/Sonarr v3 DTO bridge delegating exclusively to `marquee-core` | Direct SeaORM queries, weaker RBAC than `/api/v1/*` |
| **`marquee-server`** | All workspace crates | Thin binary (`main.rs`), Axum `/api/v1/*` handlers, `utoipa` OpenAPI 3.1 + `/api/docs`, SSE stream, proxy/CSRF/audit middleware, embedded `ui/dist/` | Business rules, DB writes in `GET` handlers |

---

## 3. Core Kernel vs. Strictly 1-Way Sidecars

Enforced statically in CI by [`crates/marquee-core/tests/sidecar_boundaries.rs`](../crates/marquee-core/tests/sidecar_boundaries.rs):

### Core Kernel (`marquee-core/src/`)
- **Runtime, Boot & Config:** `runtime.rs` (`AppRuntime`), `bootstrap.rs` (default roles, libraries, quality profiles, `ALL_JOB_SPECS` schedules), `config_store.rs` (typed settings + ChaCha20-Poly1305 `"setting:{key}"` AAD), `crypto.rs`, `http_cache.rs` (persistent ETag cache), `events.rs` (`DomainEvent`), `hooks.rs`, `error.rs`.
- **Auth & Wholly-Owned IAM:** `auth/` (sessions, epoch-guarded `SessionStore`, API keys, calendar tokens, audit logs), `iam/` (users, roles, live-DB anti-escalation, usable last-Admin lockout protection), `external_auth/` (OIDC, Plex, Jellyfin, Silo, Forward-Auth; login-only `user_identities`).
- **Media, Quality & Acquisition:** `libraries/` (libraries, root folders, virtual libraries), `catalog/` (movies, series, seasons, episodes, collections, people/credits, anime/IMDb sync jobs), `targets/` (version targets, exclusions, monitoring, files), `quality/` (profiles, custom formats, delay/release profiles, TRaSH/Profilarr sync), `tags.rs`, `routing/`, `media_fs/`, `scanner/`, `importer/` (including `cross_seed.rs`), `acquisition/` (indexers, download clients, search/grab, CDH, blocklist, delayed grabs), `media_servers.rs`, `notifications/`, `settings/`, `system/` (health, backup/restore, logs), `jobs/`, `outbox.rs`, and strictly `ReadDb`-only `read_models/`.

### 1-Way Sidecars (`marquee-core/src/{requests,invites,watchlist,import_lists}/`)
- **`requests/`:** Media requests, season granularity, user/role quotas, auto-approval, and fulfillment reconciliation.
- **`invites/`:** Encrypted invite codes, role/quota grants, and redemption through Core IAM contracts.
- **`watchlist/`:** Personal watchlists, Plex Discover / MDBList / Trakt sync, and auto-request triggers.
- **`import_lists/`:** Pluggable list sync (`ImportListProvider`), exclusions, and scheduled sync jobs.

**Boundary Rules:**
1. Core Kernel modules **never** import sidecar modules or sidecar SeaORM entities (`media_requests*`, `user_invites`, `user_watchlist_*`, `import_lists*`). Core exposes 3 transactional lifecycle hooks in `hooks.rs` (`RoleDeleteGuard`, `IdentityLifecycleHook`, `TargetLifecycleHook`) wired in `runtime.rs`.
2. Sidecars **never** directly query or mutate Core IAM/auth/settings/schedule tables (`users`, `roles`, `role_permissions`, `user_roles`, `user_permission_overrides`, `user_identities`, `sessions`, `api_keys`, `settings`, `job_schedules`); they call scoped Core service contracts and `ActorContext`.

---

## 4. Wholly-Owned IAM & Zero-Escape RBAC

- **Closed Permission Model (`marquee-domain/src/permissions.rs`):** 13 canonical permissions (`library.{view,manage,delete}`, `calendar.view`, `queue.{view,manage}`, `requests.{create,auto_approve,unlimited,manage}`, `system.{settings,users,audit}`) across 5 built-in roles (`Admin`, `Moderator`, `User`, `Requester`, `Viewer`) plus custom roles and per-user `grant`/`deny` overrides. System `Admin` always expands to all 13 permissions and cannot be stripped by `deny`.
- **Zero-Escape Route Policy:** Every `/api/v1/*` and `/api/v3/*` route explicitly declares an `AuthPolicy` (`Public`, `SelfServiceRead`, `SelfServiceSession`, or required permission(s)), verified by `rbac_zero_escape_matrix.rs` and `arr_v3_ecosystem/`. `/api/v3/*` permissions are always at least as strict as `/api/v1/*`.
- **Interactive Session Control Plane:** `AuthMethod::ApiKey` is unconditionally rejected on `/iam/*`, `/invites*`, `/security/*`, `/settings/auth*`, `/settings/general` security fields (`trusted_proxies`, `public_url`, `frame_ancestors`), `/system/backups/*/restore*`, `/account/{plex,mdblist,trakt}*`, and `/import-lists/providers/trakt/oauth/*`.
- **Live-DB Anti-Escalation & Lockout Safety:** Every role/user/invite/session/policy mutation reloads live actor permissions inside `write_tx` (`resolve_actor_permissions_tx` + `expand_role_permissions`), enforces `ensure_perms_subset`, requires `is_effective_admin()` for system `Admin` mutations, preserves `user_roles.source` (never clobbering IdP-synced roles), scopes federated identities by issuer/origin, keeps `user_identities` strictly login-only (`LOGIN_IDENTITY_PROVIDERS = ["oidc", "plex", "jellyfin", "forward_auth", "silo"]`), and counts only *usable* login methods for last-Admin protection.
- **Session Revocation, Proxy Trust & CSRF:** `SessionStore::epoch()` prevents stale cache writes across concurrent revocations; SSE `/api/v1/events` filters by live permissions/scopes and terminates on revocation; `X-Forwarded-*` and Forward-Auth headers are honored **only** when TCP peer IP matches `TRUSTED_PROXIES`; cookie-authenticated mutations require `csrf_guard_middleware` (`X-Requested-With: Marquee` + `Origin`).

---

## 5. Pluggable Target Frameworks (`marquee-integrations`)

Every multi-provider integration follows **"Framework at the Top (`mod.rs`), One Concrete Target per File"**:

| Framework | Directory | Trait & Capabilities | Current Concrete Targets |
| :--- | :--- | :--- | :--- |
| Download Clients | `downloads/` | `DownloadClient` + `DownloadClientCapabilities` | `qbittorrent`, `sabnzbd`, `nzbget`, `transmission`, `deluge`, `rtorrent` (+ blackhole) |
| Media Servers | `media_servers/` | `MediaServerClient` + `MediaServerCapabilities` | `plex/{mod,cloud,watchlist}`, `jellyfin` (Jellyfin/Emby), `silo` (native `/api/v2/`) |
| Notifications | `notifications/` | `NotificationChannel` + `NotificationChannelCapabilities` | `discord`, `ntfy`, `gotify`, `pushover`, `telegram`, `webhook` |
| Import Lists | `lists/` | `ImportListProvider` + `ImportListCapabilities` | `mdblist`, `trakt` |
| Auth Providers | `auth_providers/` | OIDC discovery/JWKS/token exchange | `oidc` (plus media-server auth in `media_servers/`) |

All outbound HTTP in `marquee-integrations` shares `HttpClientFactory::get_or_build_no_redirects(...)`, `reject_cloud_metadata_url` + `MetadataSafeDnsResolver` SSRF protection, `HttpResilience` (rate limits, `Retry-After`, circuit breakers, persistent ETag `304`), response body size caps (`read_limited_json`/`read_limited_text`), and mandatory secret/URL redaction. Orchestrators in `marquee-core` branch only on `*Capabilities`, never on concrete provider quirks, and `marquee-core` has **zero** `reqwest` dependency (enforced by CI).

---

## 6. Database Architecture (82 Tables, Dual SQLite + PostgreSQL)

### Runtime Pools & Dialect Isolation (`marquee-db`)
- **Compile-Time Read/Write Separation:** `DbPools::read()` returns `ReadDb<'_>` (SQLite `max_connections(8)`, `read_only(true)`, WAL; Postgres shared pool). HTTP `GET` handlers accept only `ReadDb` and never write to the DB.
- **SQLite Write Serialization:** `DbPools::writer()` uses `max_connections(1)` with `BEGIN IMMEDIATE` to eliminate deferred lock upgrades (`SQLITE_BUSY`). Write transactions never stay open across external HTTP calls, Argon2 hashing, `ffprobe`, or file copies.
- **Dialect Encapsulation:** Row locks and transaction-scoped advisory locks are confined to `marquee-db` (`PgLockExt::lock_exclusive_if_pg`, `acquire_tx_advisory_lock_key`). SQLite `CHECK` widening uses `migration/sqlite_rebuild.rs` and must recreate every index, unique index, and FK.
- **ID & Enum Conventions:** Monotonic `BIGINT` (`i64`) PKs everywhere in catalog/library/acquisition/job tables (serialized as strings in `/api/v1/*` and integers in `/api/v3/*`); opaque UUIDs for `users` (UUIDv7) and `sessions` (UUIDv4); `VARCHAR` + SQL `CHECK` constraints (zero Postgres-only `CREATE TYPE`); UTC `TIMESTAMPTZ`.

### Schema Overview by Domain (82 Tables, Migrations `m0001`–`m0021`)
- **Identity, RBAC & Config (11):** `users`, `roles`, `role_permissions`, `user_roles`, `user_permission_overrides`, `user_identities`, `sessions`, `api_keys`, `user_calendar_tokens`, `settings`, `audit_logs`.
- **Canonical Media Catalog (15):** `collections`, `collection_parts`, `media_items`, `movie_details`, `series_details`, `media_external_ids`, `media_aliases`, `genres`, `media_item_genres`, `seasons`, `episodes`, `people`, `media_item_credits`, `media_ratings`, `anime_id_mappings`.
- **Libraries, Targets, Routing & Files (12):** `libraries`, `root_folders`, `virtual_libraries`, `library_routing_rules`, `library_routing_rule_genres`, `library_routing_rule_profiles`, `library_routing_rule_tags`, `version_targets` (with atomic rollup columns), `version_target_episodes`, `media_files`, `media_file_episodes`, `import_exclusions`.
- **First-Class Tags (8):** `tags` + 7 typed join tables (`version_target_tags`, `library_default_tags`, `indexer_tags`, `download_client_tags`, `delay_profile_tags`, `release_profile_tags`, `import_list_tags`).
- **Quality & Scoring Policies (8):** `quality_definitions`, `quality_profiles`, `quality_profile_items`, `custom_formats`, `quality_profile_format_scores`, `profile_sync_sources`, `delay_profiles`, `release_profiles`.
- **Acquisition, Downloads & History (10):** `download_clients`, `remote_path_mappings`, `indexers`, `tracked_downloads`, `tracked_download_episodes`, `active_download_claims` (atomic anti-double-grab DB lock), `pending_delayed_grabs`, `pending_delayed_grab_episodes`, `download_blocklist`, `activity_history`.
- **Integrations, Jobs, Outbox & HTTP Cache (6):** `media_servers`, `notification_channels`, `job_schedules`, `jobs`, `outbox_events`, `http_metadata_cache`.
- **1-Way Sidecars (12):**
  - *Requests (6):* `media_requests`, `media_request_seasons`, `role_request_profile_grants`, `user_request_profile_grants`, `role_request_quotas`, `user_request_quotas`.
  - *Invites (1):* `user_invites`.
  - *Watchlist (3):* `user_watchlist_items`, `user_watchlist_links`, `user_watchlist_preferences`.
  - *Import Lists (2):* `import_lists`, `import_list_items` (plus `import_list_tags` above).

---

## 7. Persistent Jobs, Transactional Outbox & Acquisition Flow

- **Unified `JobSpec` Registry (`marquee-core/src/jobs/spec.rs`):** All **30** job kinds (21 scheduled + 9 on-demand) are defined in a single `ALL_JOB_SPECS` table (kind, queue class `disk_io | external_api | fast`, priority, dedup policy, default interval, RBAC visibility), driving `bootstrap.rs`, `JobEngine`, `/api/v1/jobs`, and Arr `/api/v3/command/{id}`.
- **Crash-Safe Execution & Graceful Drain:** Jobs use DB leases (`leased_until`), partial unique active-dedup indexes, cooperative `CancellationToken` drain (distinguishing shutdown requeue from user cancellation), and mandatory `redact_secrets_in_text()` on persisted error strings.
- **Transactional Outbox (`outbox_events`):** Post-commit side effects (media server refreshes with folder debouncing, notification channels, Cross-Seed webhooks) are inserted inside the domain write transaction and delivered asynchronously by `OutboxDispatcher` with exponential backoff and dead-letter surfacing.
- **Atomic Acquisition & Rollups:** Every grab (interactive, RSS, sweep, delayed, Arr v3) flows through `AcquisitionService::grab_release()`, claiming `active_download_claims` atomically before submission. File imports, deletions, and rematches update `version_targets` and `version_target_episodes` rollups atomically inside the same write transaction via `marquee_db::rollups::recompute_target_rollups`.

---

## 8. API Contracts & Frontend Architecture

- **Native `/api/v1/*` + OpenAPI 3.1:** 100% of `/api/v1/*` routes carry `utoipa` annotations exported to `ui/openapi.json` and generated into `ui/src/api/schema.d.ts` via `openapi-typescript`. CI verifies zero drift between live Rust schemas and committed TypeScript types.
- **Arr v3 Compatibility (`marquee-arr-v3`):** Exposes `/api/v3/*`, `/radarr/api/v3/*`, `/sonarr/api/v3/*`, and library-scoped `/arr/library/{library_id}/api/v3/*` backed exclusively by `marquee-core` services and `JobEngine`.
- **Embedded Vue 3 SPA (`ui/src/`):** Vue 3 + TypeScript (`~6.0.x`) + Pinia + Tailwind CSS v4, embedded into `marquee-server` via `spa.rs`. All API calls pass through `ui/src/lib/api.ts` (honoring `PUBLIC_URL` subpath routing) and typed `ui/src/api/*` clients. Views orchestrate layout, `composables/` own feature state and SSE subscriptions, `components/` hold reusable UI/modals, and mobile-first invariants (`390px` & `768px`, `dvh`, `text-base sm:text-sm`, no hover-only actions) are maintained across all screens.

---

## 9. Verification & CI Architecture Guards

Every PR/push is verified by four parallel CI jobs (`ui-and-security`, `rust-lint-doc`, `rust-test-openapi`, `test-postgres`) covering:
- Core-vs-Sidecar boundaries, zero `reqwest` in `marquee-core`, and 100% workspace Rust `//!` module header coverage (`crates/marquee-core/tests/sidecar_boundaries.rs`).
- Dual SQLite + PostgreSQL 17 82-table schema, migration, and rollup parity (`crates/marquee-db/tests/schema_and_pools/`).
- Zero-Escape RBAC route matrix, session-only control plane, proxy/Forward-Auth, and Arr v3 parity (`crates/marquee-server/tests/integration/`).
- `RUSTDOCFLAGS="-D warnings" cargo doc`, `cargo clippy --all-targets -- -D warnings`, `cargo deny check`, OpenAPI/TS schema sync, `vue-tsc`, Vite build, `i18n:check`, and Vitest (`vmThreads`).
