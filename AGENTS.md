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
- **`marquee-db`:** Squashed v2 migrations, SeaORM entities, `DbPools` (SQLite R/W split + PostgreSQL), SQL repositories, and atomic rollup maintenance.
- **`marquee-integrations`:** Trait definitions (`DownloadClient`, `IndexerClient`, `MetadataProvider`, `MediaServerClient`, `NotificationChannel`), adapters, and `HttpResilience` (rate limits, retries, circuit breakers, persistent ETag cache). **No** direct DB table ownership for core domain entities.
- **`marquee-core`:** Application services (`AuthService`, `ConfigStore`, `LibraryService`, `CatalogService`, `TargetService`, `TagService`, `QualityService`, `ScannerService`, `ImportService`, `AcquisitionService`, `IntegrationService`, `JobEngine`, `OutboxDispatcher`, `HealthService`). Single source of truth for all business rules and transactions.
- **`marquee-arr-v3`:** Pure DTO compatibility bridge (`/api/v3/*`, `/radarr/api/v3/*`, `/sonarr/api/v3/*`, `/arr/library/{library_id}/api/v3/*`) delegating exclusively to `marquee-core` services. **Never** query SeaORM directly from `marquee-arr-v3`.
- **`marquee-server`:** Thin binary entry point, CLI, Axum `/api/v1/*` handlers, `utoipa` OpenAPI 3.1 generation, SSE stream, security middleware, and embedded `ui/dist/`.

---

## 2. Hard Engineering Invariants

1. **100% `rustls` — Zero OpenSSL:** Never add crates or features that pull in `openssl-sys` or `native-tls`.
2. **Dual SQLite + PostgreSQL Compatibility (Single-Instance):** Every migration, index, `CHECK` constraint, `OnConflict` upsert, and query must work identically on **SQLite** and **PostgreSQL** and pass CI on both engines. Confine all dialect differences inside `marquee-db`.
3. **Compile-Time Read/Write Separation:**
   - HTTP `GET` handlers must only accept `ReadDb` (`DbPools::read()`). Never perform DB writes during `GET` requests.
   - SQLite writes run through a `max_connections(1)` pool using `BEGIN IMMEDIATE`; reads run through a separate read-only pool (`max_connections(8)`).
   - Never hold a DB write transaction open across external HTTP calls or slow disk/process I/O (`ffprobe`, file copies).
4. **Zero Mutable Global State (`OnceLock`):** Never introduce process-global mutable caches, mutex maps, semaphores, rate limiters, or cooldown maps. All runtime state lives inside instance-owned `AppRuntime` (`Arc<AppState>`) for clean test isolation and deterministic lifecycle.
5. **No External Runtime Dependencies:** Single self-contained binary + DB only (no Redis, separate Node servers, or external queues/brokers).
6. **Persistent Jobs & Transactional Outbox:**
   - Long-running operations (scans, refreshes, organize/rename, syncs, backups) enqueue into `jobs` (`202 Accepted` `{ job_id }`) and respect `CancellationToken` graceful drain.
   - External side effects after DB commits (media server refreshes, notifications, Cross-Seed webhooks) go through `outbox_events` inside the same write transaction.
7. **Reverse Proxy & Security Hardening:**
   - Honor `X-Forwarded-*` and Forward-Auth headers **only** when the TCP peer IP matches `TRUSTED_PROXIES`.
   - Enforce `csrf_guard_middleware` on cookie-authenticated `/api/v1/*` mutations (`X-Requested-With: Marquee` + `Origin` checks).
   - Encrypt all secrets stored in DB tables with ChaCha20-Poly1305; never log plaintext secrets, API keys, or tokens.
   - Enforce RBAC permissions on all protected routes and preserve last-Admin lockout protection.
8. **Type-Safe Frontend Contract & Responsive UI:**
   - Annotate 100% of `/api/v1/*` endpoints with `utoipa` and keep `ui/src/api/schema.d.ts` in sync via `openapi-typescript`.
   - Frontend API calls go through `ui/src/lib/api.ts` (respecting `PUBLIC_URL` subpath routing) and typed `ui/src/api/*` modules.
   - Maintain mobile-first responsive invariants (`390px` & `768px`, zero horizontal overflow, `text-base sm:text-sm` on inputs/selects, `dvh`, no hover-only actions).
9. **Dependency Freshness Policy:**
   - Centralize all crate versions in root `[workspace.dependencies]` and keep `deny.toml` enforced (banning `openssl-sys`, `native-tls`, `serde_yaml`, and `serde_yml`).
   - Always resolve latest stable compatible packages when adding dependencies; keep `ui/` pinned on TypeScript `~6.0.x` until TypeScript 7.1+ Content Mappers and Vue Language Tools v4 reach stable GA.

---

## 3. Git & Remote Policy

- **Active Push Remote & Branch:** GitHub `github` (`https://github.com/Marqueemedia/marquee.git`) on branch `develop` (for fast-path Docker test builds). Promote to `main` only when requested.
