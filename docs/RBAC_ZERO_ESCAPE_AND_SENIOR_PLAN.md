# Marquee v2.0 — Zero-Escape RBAC Architecture & Principal Engineer Hardening Plan

> **Status:** Complete Pre-Implementation Audit & Architectural Specification (**No Code Changes Made Yet**)
> **Audit Date:** 2026-12-20
> **Audit Scope:** All **331** `/api/v1/*` routes, all **139** `/api/v3/*` Arr routes, all **21** `marquee-core` services, `SessionStore`, SSE `/api/v1/events`, `marquee-db` pools/migrations, CI/Docker pipelines, and `ui/` contracts.
> **Companion Docs:** [`AGENTS.md`](../AGENTS.md) · [`IAM_AND_IDENTITY_ARCHITECTURE.md`](./IAM_AND_IDENTITY_ARCHITECTURE.md) · [`ARCHITECTURE_DIRECTION_AND_HANDOFF.md`](./ARCHITECTURE_DIRECTION_AND_HANDOFF.md) · [`EXTERNAL_API_REFERENCE.md`](./EXTERNAL_API_REFERENCE.md)

---

## 1. Can We Guarantee No Call Ever Escapes Its Permissions?

**Yes.** Today, Marquee v2 already authenticates 100% of `/api/v1/*` and `/api/v3/*` routes and has strong primitives (`AuthUser` no-fallback precedence, `csrf_guard_middleware`, `SessionStore` invalidation epoch, `ensure_perms_subset`, `ensure_not_last_admin`). However, authorization can still be escaped in **5 systemic ways**:

1. **Imperative string checks at the HTTP edge:** A handler can omit `require_permission(...)` (e.g., `/account/mdblist*`), pick a weaker permission in Arr v3 (`GET /release`, `delayprofile`, `releaseprofile`), or forget `AuthMethod::Session` (`/iam/*`, `/invites*`, `public_url`).
2. **Scoped API keys triggering full-principal background workers:** A `calendar.view`-only or `library.view`-only API key can trigger `/account/mdblist/sync` or `/watchlist/sync`, or a `library.manage` user can configure an Import List with `request_user_id = <AdminId>`, causing background workers to call `load_principal_conn` with the target user's **full DB permissions**.
3. **Interactive-session bypass via unscoped Admin API keys:** Because `/iam/users*`, `/iam/roles*`, and `/invites*` accept `AuthMethod::ApiKey`, a leaked unscoped Admin Arr API key can mint a new local Admin user and log in to obtain a full `AuthMethod::Session` cookie — defeating every session-only safeguard in the server.
4. **Live streams & cache-insert races escaping revocation:** SSE `/api/v1/events` snapshots permissions once at connect time and never drops revoked/disabled/logged-out clients; `login_local_with_ttl` / `issue_session_for_user` insert into `SessionStore` without checking `before_epoch`.
5. **Sidecars bypassing Core IAM/Auth invariants:** `mdblist` stored in `user_identities` defeats last-Admin lockout (`ensure_not_last_admin_if_sole_identity_tx`); `requests/policy.rs` and `invites/service.rs` check 30s-cached `AuthPrincipal` instead of live DB permissions; `library.manage` can add arbitrary host root folders (`/home`, `/var`) to escape `ensure_path_within_configured_roots`.

---

## 2. Verified RBAC & Security Findings Matrix (F-01 through F-15)

| ID | Severity | Finding | Exact Locations |
|---|---|---|---|
| **F-01** | **CRITICAL** | **Unpermissioned & non-session `/api/v1/account/mdblist*` → Scoped API Key Escalation:** `GET/PUT/DELETE /account/mdblist` & `POST /account/mdblist/sync` have zero permission check and accept API keys. A `calendar.view`-only scoped key can link an attacker MDBList with `auto_request_enabled: true`, trigger sync, and execute `create_request` using the owner's full DB roles. | `routes/requests/account_links.rs:154-265`, `watchlist/mdblist_sync.rs:484-603` |
| **F-02** | **CRITICAL** | **Import List `request_user_id` Impersonation + `queue.manage` Bypass + Admin MDBList Exposure:** Any `library.manage` user can set `request_user_id = <AdminId>` (discoverable via `reviewed_by` in `GET /requests`) to submit unlimited, auto-approved requests as Admin; `search_on_add: true` bypasses `queue.manage`; `GET .../mdblist/browse` & `POST .../test` use global admin MDBList key / saved list secrets. | `routes/import_lists.rs:243-536`, `import_lists/service.rs:176-319,375-391`, `import_lists/sync.rs:347-403,512-525` |
| **F-03** | **HIGH** | **IAM Mutations & Invites Accept API Keys + Non-Admin 13-Perm Admin Mutation:** All 7 `/iam/{users,roles}*` mutations and `/invites*` accept `AuthMethod::ApiKey`, allowing any leaked Admin API key to mint a local Admin account and obtain an interactive session. `ensure_perms_subset` also doesn't require `is_effective_admin()` when mutating system `Admin` users. | `routes/iam.rs:226-518`, `routes/requests/invites.rs:34-119`, `iam/users.rs:62-95` |
| **F-04** | **HIGH** | **Filesystem Sandbox Escape via `library.manage` Root Folder Registration:** `POST /libraries`, `POST /libraries/{id}/root-folders`, and `POST /api/v3/rootfolder` allow `library.manage` to register `/home`, `/var`, `/opt`, `/srv`, `/tmp`, `/mnt`, immediately bypassing `AppRuntime::ensure_path_within_configured_roots` (and acting as an `is_dir()` oracle on Arr v3). | `routes/libraries.rs:219,396`, `arr-v3/src/system.rs:439`, `core/libraries.rs:69-83,676-690`, `core/runtime.rs:416-453` |
| **F-05** | **HIGH** | **SSE `/api/v1/events` Never Revokes Live Streams + Scope Leaks:** Permissions snapshotted once at connect time (disabled/demoted/logged-out users and deleted API keys keep streaming indefinitely); `library.view`-only scoped keys receive owner's `Request*`/`WatchlistUpdated` & `ImportListSynced` events; `Viewer` receives internal job error/progress strings; `queue.view`/`system.settings`-only keys rejected with 403 at connect. | `routes/events.rs:46-199`, `router.rs:399` |
| **F-06** | **HIGH** | **Last-Admin Lockout Bypass via `mdblist` in `user_identities`:** Storing non-login MDBList keys in `user_identities` inflates identity counts in `external_auth/plex.rs:541,826-828` and `external_auth/grants.rs:51-55`, letting a passwordless Plex-only Admin delete/revoke their sole login method. | `watchlist/mdblist_sync.rs:37,90-297`, `external_auth/plex.rs:541,826`, `external_auth/grants.rs:51-55` |
| **F-07** | **MEDIUM** | **Arr v3 Permission Downgrades vs. v1:** `GET /api/v3/release` triggers live indexer searches with `queue.view` (v1: `library.manage`); `GET /delayprofile*` & `GET /releaseprofile*` use `library.view` (v1: `system.settings`); `GET /tag/detail` leaks `delayProfileIds`/`restrictionIds`; `GET /exclusions*` & `GET /rename` use `library.view` (v1: `library.manage`); `GET /diskspace` uses `library.view` (v1: `system.settings`). | `arr-v3/src/activity/{releases.rs:63,manual_import.rs:282}`, `arr-v3/src/quality/delay_release.rs:126-278`, `arr-v3/src/system.rs:138,200-263,1039-1084` |
| **F-08** | **MEDIUM** | **Zero Audit Logging & Missing IP Brute-Force Parity on `marquee-arr-v3`:** Arr v3 routers are not wrapped in `security_audit_middleware` (no `403` audit rows, no audit rows for destructive Arr mutations like `deleteFiles=true`), and `arr_v3_auth_middleware` bypasses `ServerState::api_key_failure_limiter` if not wired identically. | `marquee-server/src/router.rs:435-473`, `marquee-arr-v3/src/lib.rs:410-530` |
| **F-09** | **MEDIUM** | **Global Shared Calendar Feed Token + DB Write on `GET` + `library.manage` Rotation:** `GET /calendar/feed-token` writes to DB on first `GET` (Invariant #3 violation), hands out one shared instance token that never revokes when a user is disabled/deleted, and `POST .../rotate` lets `library.manage` break every other user's iCal feed. | `routes/dashboard.rs:550-596,1147-1180`, `settings/mod.rs:779-796` |
| **F-10** | **MEDIUM** | **`PUT /settings/general` Allows API Keys / Non-Admin to Change `public_url` (CSRF/OIDC Origin) & `frame_ancestors` (CSP):** Interactive Admin session guard only triggers on `trusted_proxies`. | `routes/settings/general.rs:174-246`, `middleware.rs:647`, `routes/auth.rs:533` |
| **F-11** | **MEDIUM** | **Invite & Request-Policy Escalations + Stale Cache:** `ensure_actor_can_grant_policy_privileges` lets `requests.manage && library.manage` grant `auto_approve` even when explicitly denied `requests.auto_approve`; `Moderator` (no `system.users`) can mint unlimited peer `Moderator` invites and revoke Admin-created invites; `invites` & `requests/policy` trust 30s-cached `AuthPrincipal` and check unexpanded `role_permissions`; `invites/redeem.rs` skips `AuthService::hash_password_for_user` semaphore and binds unverified `plex_id` on local signup. | `requests/policy.rs:46-68,360-429,849-903`, `invites/service.rs:98-111,268-617`, `invites/redeem.rs:95,149-175` |
| **F-12** | **MEDIUM** | **`Viewer` Can Mutate Watchlist & Trigger Auto-Request Syncs:** `require_watchlist_access` accepts `library.view`, letting read-only `Viewer` (and `library.view`-only scoped API keys) mutate `/watchlist` and call `POST /watchlist/sync` (which executes auto-requests under full DB roles). | `routes/requests/mod.rs:38-51`, `routes/requests/watchlist.rs:71-164` |
| **F-13** | **MEDIUM** | **Tag Rename Bypasses Admin-Tag Protection:** `PUT /api/v1/tags/{id}` & `PUT /api/v3/tag/{id}` allow `library.manage` to rename tags attached to admin infrastructure; `DELETE /api/v1/tags/{id}` checks attachments outside `write_tx` (TOCTOU) and `TagSummary` omits `import_list_tags`. | `routes/tags.rs:110-165`, `arr-v3/src/system.rs:346-358`, `core/tags.rs:25-37` |
| **F-14** | **MEDIUM** | **`SessionStore` Stale-Insertion Race Window (30s):** `initial_setup`, `login_local_with_ttl`, and `issue_session_for_user` insert newly minted sessions into `SessionStore` without checking `before_epoch`, allowing a concurrent user disable/demotion to remain cached for 30s. | `auth/sessions.rs:162-171,301-310,620-629` |
| **F-15** | **LOW** | **Minor Gaps & Existence Oracles:** `DELETE /security/sessions/{id}` lacks anti-escalation against higher-privilege targets (`sessions_audit.rs:80-128`); `POST /media-servers/{id}/refresh` leaks server names/errors to `library.manage`; `GET/POST /jobs/{id}` & `GET/DELETE /requests/{id}` leak 404 vs 403 existence; `PUT /account/request-preferences` accepts API keys; `GET /api/v1/openapi.json` & `/api/docs` are public; `UpdateQualitySyncSettingsBody` derives plaintext `Debug` on `github_token`; API key creation stores unheld scopes. | `routes/security.rs:412`, `routes/integrations.rs:535`, `routes/jobs.rs:206`, `routes/quality/sync.rs:107`, `auth/api_keys.rs:75` |

---

## 3. The 5-Layer Zero-Escape RBAC Architecture

To make permission escapes **structurally impossible** rather than relying on manual vigilance:

### Layer 1 — Strongly Typed `Permission` Enum & Policy Algebra (`marquee-domain`)
Replace error-prone string literals (`"library.manage"`) with a closed enum in `marquee-domain/src/permissions.rs`:
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Permission {
    LibraryView, LibraryManage, LibraryDelete, CalendarView,
    QueueView, QueueManage,
    RequestsCreate, RequestsAutoApprove, RequestsUnlimited, RequestsManage,
    SystemSettings, SystemUsers, SystemAudit,
}

#[derive(Debug, Clone, Copy)]
pub enum AuthPolicy {
    Public,
    SelfServiceRead,                       // Any valid session or API key, strictly scoped to actor.user_id
    SelfServiceSession,                    // Interactive AuthMethod::Session only, scoped to actor.user_id
    RequireAll(&'static [Permission]),     // Session or API key holding ALL listed perms
    RequireAny(&'static [Permission]),     // Session or API key holding ANY listed perm
    SessionAll(&'static [Permission]),     // Interactive AuthMethod::Session + ALL listed perms
    SessionAdmin,                          // Interactive AuthMethod::Session + is_effective_admin()
}
```
*(Wire format in DB/JSON remains identical lowercase dot-strings via `Permission::as_str()` / `FromStr`.)*

### Layer 2 — Compile-Time Axum Extractors + Exhaustive CI Route-Authorization Gate (`marquee-server` & `marquee-arr-v3`)
1. **Typed Axum Extractors:** Replace bare `AuthUser` on protected handlers with policy-enforcing extractors:
   - `RequirePerm<P>` / `RequireAnyPerm<P1, P2>`
   - `RequireSession<P>` (rejects `AuthMethod::ApiKey` at extraction time AND feeds `is_cookie_only_auth_endpoint` from the same route policy table!)
   - `SelfServiceSession` (requires `AuthMethod::Session`, exposes only `actor.user_id` + `AuditContext`)
   - `RequireAdminSession` (requires `AuthMethod::Session` + `is_effective_admin()`)
2. **Exhaustive Route Policy Registry + Automated CI Matrix Test:**
   - Every `/api/v1/*` route (enumerated dynamically from `ApiDoc::openapi().paths`) and every `/api/v3/*` route must appear in a canonical policy test table (`Public`, `SelfServiceRead`, `SelfServiceSession`, or `Protected(...)`).
   - **CI fails automatically** if a developer adds a new endpoint without classifying it!
   - An integration test matrix probes **every** classified endpoint with:
     1. Unauthenticated → must return `401` (except `Public`)
     2. Zero-permission user (session) → must return `403` (except `Public` / `SelfService*`)
     3. `Viewer` session → must return `403` on every mutating or privileged route (including `/watchlist*`, `/account/mdblist*`, Arr v3 `delayprofile`/`releaseprofile`/`exclusions`/`rename`/`release`)
     4. Narrow scoped API key (`calendar.view` only, `library.view` only, `queue.view` only) → must return `403` on every route outside its exact scope (explicitly verifying `/account/mdblist*`, `/watchlist/sync`, and `GET /api/v3/release`)
     5. Unscoped `Admin` API key → must return `403` on **every** `Session*` / `SessionAdmin` endpoint (`/iam/*`, `/invites*`, `/security/*`, `/settings/auth`, `/settings/general` security fields, `/backups/*/restore`, `/account/plex/*`, `/account/mdblist*`).

### Layer 3 — Service-Level `ActorContext` & Live-DB Anti-Escalation (`marquee-core`)
1. **Introduce `ActorContext`** in `marquee-core/src/auth/mod.rs`:
   - `ActorContext::from_principal(principal, audit)` (HTTP callers) vs `pub(crate) enum SystemCaller { ScheduledJob(&'static str), Bootstrap }` (only constructible inside `marquee-core`!).
   - Delete unguarded `pub` twin methods (`put_role_policy`, `put_user_policy`, `create_user`, etc.) so outer crates can only call authorized entry points.
2. **Single Canonical Anti-Escalation Primitive (`IamService`):**
   - Every role/user/policy/invite/session-revocation mutation executes inside `write_tx`:
     1. Reload live actor permissions from DB (`resolve_actor_permissions_tx`), intersecting with `actor_permissions_cap` and expanding via `expand_role_permissions`.
     2. Require `is_effective_admin()` if the target user holds the system `Admin` role or target role is `is_system`.
     3. Enforce `target_perms ⊆ live_actor_perms` (`ensure_perms_subset`).
     4. Remove the `!is_unrestricted_manager(actor)` bypass on `grants_auto_approve` (`requests/policy.rs:58`) and require `system.users` (or forbid granting roles holding `requests.manage` / peer roles) on invite creation (`invites/service.rs`).
     5. Write an immutable `audit_logs` record inside the same `write_tx`.
3. **Zero Privilege Amplification in Background Workers:**
   - `ImportListService`: Require `system.settings` (or `request_user_id == actor.user_id` unless `requests.manage + system.users` + anti-escalation check) and require `queue.manage` whenever `search_on_add == true`. At sync time, hoist principal load outside the loop and skip disabled users.
   - `WatchlistService`: Re-verify `!user.disabled`, `req_settings.enabled`, and `requests.create` inside one shared `watchlist/auto_request.rs` engine.
   - `LibraryService`: Require `system.settings` to register new host filesystem root folders (`POST /libraries` with `root_folders`, `POST /libraries/{id}/root-folders`, `POST /api/v3/rootfolder`) so `ensure_path_within_configured_roots` is airtight.

### Layer 4 — Real-Time Revocation (SSE, `SessionStore`, Calendar Tokens)
1. **SSE Live Revocation Channel:** Add `broadcast::Sender<AuthInvalidation>` (`User(UserId) | Session(String) | ApiKey(i64) | All`) to `SessionStore`. Each SSE stream in `routes/events.rs` subscribes via `tokio::select!`; on any matching invalidation event (disable, demotion, logout, API key delete/edit), the server immediately re-authenticates or terminates the stream cleanly. Also align SSE event filters strictly with HTTP permissions & API key scopes.
2. **Close `SessionStore` Insertion Race (F-14):** Snapshot `let before_epoch = self.sessions.epoch();` *before* `write_tx` in `initial_setup`, `login_local_with_ttl`, and `issue_session_for_user`, and skip `cache.insert` if `self.sessions.epoch() != before_epoch`.
3. **Per-User Revocable Calendar Feed Tokens (F-09):** Replace the single global `auth.calendar_feed_token` with per-user revocable feed tokens (auto-revoked on user disable/delete or `calendar.view` loss, read via `ReadDb` on `GET`, minted/rotated only on `POST`).

### Layer 5 — Unified Edge Security & Audit Parity (`/api/v1/*` + `/api/v3/*`)
1. Wrap all 4 `marquee-arr-v3` mount points in `security_audit_middleware` so `403` denials and destructive Arr mutations emit `audit_logs` rows.
2. Verify `api_key_failure_limiter` is applied identically to `/api/v3/*` and `/api/v1/*`.
3. Align every Arr v3 permission with `/api/v1/*` (closing F-07), and enforce admin-tag protection inside `TagService::rename` & `TagService::delete` inside `write_tx` (closing F-13, adding `import_list_tags` to `TagSummary`).

---

## 4. Principal / Senior Systems Engineer Hardening Plan (Beyond Architecture Tracks)

Auditing CI/CD, database internals, shutdown semantics, observability, cryptography, and frontend contracts surfaced **10 high-leverage engineering upgrades** any senior owner should lock down alongside the refactor:

### A. CI / Supply-Chain & Contract Drift Gates (Prevent Regressions Automatically)
1. **Fix `develop` CI Gate (`.github/workflows/ci-docker.yml:31-60,151-160`):** Currently `develop` skips all Rust tests, UI tests/typecheck, and `trivy fs`, yet publishes `:develop` GHCR images. Gate `:develop` builds on `cargo nextest`, UI `typecheck` + `vitest` + `i18n:check`, and `trivy fs`.
2. **Add Missing Automated CI Gates:**
   - `cargo fmt --all -- --check`
   - `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps` (`AGENTS.md` §3.4)
   - OpenAPI & `ui/src/api/schema.d.ts` zero-diff check (`api:export` + `api:gen` + `git diff --exit-code`)
   - Automated `DomainEvent` ↔ `ui/src/api/events.ts` parity test (already drifted: `import_list.synced` is missing from `events.ts`!)
   - `[workspace.lints]` in root `Cargo.toml` + compile-time check ensuring `marquee-core` drops its direct `reqwest` dependency once Track 1 & Track 5 finish.
3. **True SQLite ↔ PostgreSQL Schema & Integration Parity:**
   - Make `TEST_POSTGRES_URL` fail loudly when `CI=true` (never silently pass).
   - Add a **schema introspection parity test** in `marquee-db/tests/schema_and_pools.rs` comparing exact tables, columns, nullability, indexes, unique indexes, and FK `ON DELETE` actions across SQLite and PostgreSQL (would have caught missing `idx_media_requests_target` automatically!).
   - Run a curated `marquee-core` + `marquee-server` Postgres integration suite in `test-postgres` (exercising `pg_advisory_xact_lock`, `SKIP LOCKED`, `OnConflict`, jobs, and outbox).
4. **Backup Round-Trip Integration Test:** Add an automated test that configures *every* subsystem (Auth, Plex discovery, Plex-targeted invite, Requests, Import Lists, Prowlarr, Routing, Quality, Metadata), runs `create_backup`, and asserts `restore_backup` succeeds cleanly (would have caught P0-2 automatically!).

### B. Production Reliability, DB Tuning & Shutdown Safety
5. **Graceful Shutdown & Docker `stop_grace_period` (`jobs/worker.rs`, `main.rs`, `docker-compose.yml`):**
   - Distinguish server shutdown (`runtime.shutdown.is_cancelled()`) from user cancellation in `jobs/worker.rs:568,676-740`: release shutdown-interrupted jobs cleanly back to `Queued` without burning attempts or advancing `job_schedules.next_run_at` (matching `outbox.rs`).
   - Overlap HTTP drain + background task drain inside a single 8s budget in `main.rs:216-235` (leaving time for `db.close_gracefully()` WAL truncate) and set `stop_grace_period: 20s` in `docker-compose.yml`.
6. **Adopt `DbPools::write_tx_retry` (`marquee-db/src/pools.rs:314-384`):** Currently dead code (0 prod callers). Wire it into high-contention idempotent write paths (`jobs/worker.rs`, `outbox.rs`, `rollups.rs`, `acquisition/`) to eliminate transient SQLite busy / Postgres deadlock (`40P01`) errors.
7. **Database Engine Guardrails (`marquee-db/src/pools.rs`):**
   - PostgreSQL: set `lock_timeout`, `idle_in_transaction_session_timeout`, and `statement_timeout`; guard startup `Migrator::up` + bootstrap seeding with a session `pg_advisory_lock`; make pool max connections configurable (`MARQUEE_DB_MAX_CONNECTIONS`).
   - SQLite: set `PRAGMA journal_size_limit = 67108864` (64 MiB) on the writer pool to cap WAL growth under long-lived read snapshots.
8. **Immediate Security/Ops Bug Fixes:**
   - **Job Error Secret Redaction (`jobs/worker.rs:707,725,734,868-872`):** Wrap persisted `error_message`, `last_message`, and SSE `JobFailed` strings with `redact_secrets_in_text()` (matching `outbox.rs:943`).
   - **Data-Dir File Hiding (`system/mod.rs:925-930`):** Fix `is_hidden_data_dir_file` to hide `marquee.sqlite*` (the actual default DB filename!) and `.secret.key*` (currently only hides `marquee.db*`).
   - **HTTP Panic Containment (`router.rs:501-515`):** Add `CatchPanicLayer::custom(...)` returning a redacted 500 JSON `ErrorEnvelope` with `x-request-id`.
   - **Outbox Concurrency & Cancellation (`outbox.rs:154-164,706-835,1039`):** Dispatch independent outbox targets concurrently (bounded `buffer_unordered(4)`, preserving per-`dedup_key` order) to eliminate head-of-line blocking, race `cancel.cancelled()` in `dispatch_with_cancel`, and remove duplicate startup recovery.
9. **Crypto Key Rotation & Symlink TOCTOU (`crypto.rs`, `system/`):**
   - Support `MARQUEE_PREVIOUS_SECRET_KEY` decryption fallback + offline `marquee rotate-key` CLI command.
   - Use Unix `O_NOFOLLOW` when opening `secret.key`, confined logs, and backup files.
10. **Frontend Contract & Observability Polish:**
    - Migrate the 6 raw `apiFetch` calls in `ui/src/api/quality.ts` onto schema-typed `api.*`, sync `ui/src/api/events.ts`, add ESLint/Oxlint + Vitest coverage thresholds + automated `390px`/`768px` overflow checks, and show an explicit toast on unauthorized route redirect (`ui/src/router/index.ts:270-273`).
    - Handle `If-None-Match` (`304 Not Modified`) in `spa.rs`, add optional auth-gating for `/api/docs` + `/api/v1/openapi.json`, require `POSTGRES_PASSWORD:?` in `docker-compose.yml:70`, and add lightweight `/metrics` counters (pool, job queue depth, outbox dead-letters, SSE count).

---

## 5. Unified Architecture-First Execution Roadmap (4 Steps)

*(Aligned 1:1 with [`ARCHITECTURE_DIRECTION_AND_HANDOFF.md`](./ARCHITECTURE_DIRECTION_AND_HANDOFF.md) §7 — build the clean kernel & frameworks first so every bug is fixed once in its final home.)*

| Step | Branch | Scope | Primary Goal |
|---|---|---|---|
| **Step 1** | `refactor/step1-rbac-iam-kernel` | Typed `Permission` enum + declarative Axum extractors (`RequirePerm`/`RequireSession`), exhaustive CI route-auth matrix (`/api/v1` + `/api/v3`), `ActorContext` + extension hook traits, wholly-owned IAM & Federation hardening (`IAM-01..15`, `FED-01..07`, `F-01..15`, `UI-IAM-01..03`), SSE live revocation broadcast, per-user revocable calendar tokens, `marquee recover-admin`, Arr v3 audit middleware & permission parity | Lock down IAM & RBAC centrally so no route, API key, SSE stream, or worker can escape its permissions. |
| **Step 2** | `refactor/step2-sidecar-boundaries` | Reorder `runtime.rs`, wire `RoleDeleteGuard`, `IdentityLifecycleHook`, `TargetLifecycleHook`, migrate `mdblist` out of `user_identities` → `user_watchlist_links`, promote `invite.target_plex.*` → `user_invites` columns, move watchlist prefs/schedule out of `requests`, unify `watchlist/auto_request.rs`, fix import-list impersonation & MDBList pooling/pagination, add CI Core-vs-Sidecar import guard test | Zero Core → Sidecar leaks; sidecars plug strictly 1-way onto Core Kernel. |
| **Step 3** | `refactor/step3-target-frameworks-silo` | Split `media_servers/` (`plex/`, `jellyfin.rs` w/ `Authorization: MediaBrowser`, **`silo.rs`** + `MediaServerCapabilities` + single persistent `X-Plex-Client-Identifier` + descriptor-driven `MediaServerFormModal.vue`); split `notifications/client.rs` (6 files) + `core/notifications.rs`; extract `lists/mdblist.rs` + factory; move OIDC/Plex/Jellyfin HTTP into `marquee-integrations` so `marquee-core` drops `reqwest` | Top-down pluggable target frameworks everywhere, proven by dropping Silo in cleanly. |
| **Step 4** | `refactor/step4-backbone-ci-hardening` | Declarative `SettingDescriptor` & `JobSpec` registries, extract `routes/quality/sync.rs` & `marquee-db/{rollups,seed}` policy, fix `develop` CI + SQLite↔PG schema-introspection parity test + backup round-trip test, graceful shutdown job requeue + `stop_grace_period: 20s`, `write_tx_retry`, `CatchPanicLayer`, job error redaction, `marquee.sqlite*` hide fix, outbox concurrency, key rotation, and remaining external API hardening | Production-grade CI gates, reliability, and zero kitchen-sink hotspots. |

---

## 6. Workspace Skills Installed for Ongoing Execution

Three workspace-scoped Antigravity skills live under `.agents/skills/` (auto-discovered via progressive disclosure in every future session):
- **`.agents/skills/marquee-rbac-guard/SKILL.md`** — Mandatory checklist when modifying routes, RBAC, auth, SSE, Arr v3, or core services touching users/roles/identities/sidecars.
- **`.agents/skills/marquee-pluggable-target/SKILL.md`** — Mandatory checklist when refactoring or adding any pluggable integration target (Media Servers, Download Clients, Notifications, Import Lists, Metadata/Auth providers).
- **`.agents/skills/marquee-migration-and-parity/SKILL.md`** — Mandatory checklist when authoring DB migrations, `ConfigStore`/backup keys, background jobs, or dual SQLite + PostgreSQL queries.
