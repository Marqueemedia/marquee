# Marquee v2.0 — Project-Wide Architectural Direction & Agent Handoff Document

> **Status:** Master Architectural Direction — **Approved Architecture-First 4-Step Plan**
> **Audit Date:** 2026-12-20
> **Companion Docs:** [`AGENTS.md`](../AGENTS.md) · [`V2_DESIGN.md`](./V2_DESIGN.md) · [`CODEBASE_HEALTH_AND_REFACTOR_PLAN.md`](./CODEBASE_HEALTH_AND_REFACTOR_PLAN.md) · [`EXTERNAL_API_REFERENCE.md`](./EXTERNAL_API_REFERENCE.md) · [`RBAC_ZERO_ESCAPE_AND_SENIOR_PLAN.md`](./RBAC_ZERO_ESCAPE_AND_SENIOR_PLAN.md) · [`IAM_AND_IDENTITY_ARCHITECTURE.md`](./IAM_AND_IDENTITY_ARCHITECTURE.md)
> **Workspace Skills (`.agents/skills/`):** [`marquee-rbac-guard`](../.agents/skills/marquee-rbac-guard/SKILL.md) · [`marquee-pluggable-target`](../.agents/skills/marquee-pluggable-target/SKILL.md) · [`marquee-migration-and-parity`](../.agents/skills/marquee-migration-and-parity/SKILL.md)

---

## 0. How to Use This Document (Agent Handoff Prompt & Research Protocol)

You can point a fresh agent directly at this document and say:
- **To write a detailed implementation spec (no coding):** *"Read `docs/ARCHITECTURE_DIRECTION_AND_HANDOFF.md` (and `AGENTS.md`). Run the Research Protocol for Track N and produce a file-by-file implementation plan with exact migration SQL, Rust signatures, OpenAPI/UI deltas, and test cases. Do not edit code yet."*
- **To implement a track safely:** *"Read `docs/ARCHITECTURE_DIRECTION_AND_HANDOFF.md` and `docs/EXTERNAL_API_REFERENCE.md`. Execute Track N (or Phase P0) following the Research Protocol and Definition of Done."*

### Agent Research Protocol (Mandatory Before Any Design or Edit)
1. **Read the non-negotiable contracts first:**
   - [`AGENTS.md`](../AGENTS.md) — 6-crate one-way DAG, 100% `rustls`, dual SQLite + PostgreSQL parity, compile-time `ReadDb`/`WriteDb` separation, zero `OnceLock` mutable globals, persistent jobs & transactional outbox, CSRF/proxy/encryption/RBAC invariants, `utoipa` ↔ `ui/src/api/schema.d.ts` sync, mobile-first UI (`390px`/`768px`), and Section 3 doc headers (`//!`, `///`, JSDoc).
   - [`EXTERNAL_API_REFERENCE.md`](./EXTERNAL_API_REFERENCE.md) — exact official docs URLs, Current Usage, Possible Future Usage, and **Never Use** rules for every external API.
   - Relevant sections of this document for your Track.
2. **Verify live source code before designing (never rely purely on memory):**
   - For any Track, fan out parallel read-only `research` subagents (keeping main context clean) to verify:
     1. Exact entity structs in `crates/marquee-db/src/entities/` and current latest migration in `crates/marquee-db/src/migration/mod.rs` (currently `m20261230_000017_library_default.rs`; note `sqlite_rebuild.rs` for SQLite `CHECK` widening).
     2. Exact service wiring in `crates/marquee-core/src/runtime.rs`.
     3. Exact route handlers, `utoipa` schemas, and RBAC checks in `crates/marquee-server/src/routes/`.
     4. Exact frontend API modules (`ui/src/api/`), composables, modals, and views.
     5. Existing integration tests covering the seam (`crates/marquee-core/tests/integration/`, `crates/marquee-server/tests/integration/`, `ui/src/__tests__/`).
3. **Never touch out-of-scope tracks in the same PR/stage:**
   - Keep each track/phase vertically shippable with green `cargo test`, `cargo clippy --tests -- -D warnings`, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`, `npm run typecheck`, and `vitest`.
4. **Always check the 6-Point Invariant Gate before writing a line of code:**
   - Does any `GET` route write to the DB? (Must be **no**.)
   - Does any migration change a `CHECK` constraint or index on **both** SQLite (via `sqlite_rebuild.rs`, recreating *every* index!) and PostgreSQL?
   - Does any new `settings` key go through `ConfigStore` + backup validation instead of raw `settings_entity` upserts?
   - Does any external HTTP call live in `marquee-integrations` (not `marquee-core` or `marquee-server`), use `get_or_build_no_redirects` + `reject_cloud_metadata_url` + `HttpResilience`, and redact secrets?
   - Does any RBAC/policy/invite mutation reload live actor permissions inside `write_tx` via `resolve_actor_permissions_tx` + `expand_role_permissions` + `ensure_perms_subset`, and write an audit log?
   - Does any core module import a sidecar entity (`media_requests`, `user_invites`, `user_watchlist_items`, `import_lists`)? (Must be **no**.)

---

## 1. Architectural North Star (Two Core Patterns)

Everything in this direction document enforces **two unifying patterns** across the entire Marquee v2 codebase:

### Pattern A — Framework at the Top, Pluggable Targets in Their Own Files
**Gold-standard reference already in this repo:** `crates/marquee-integrations/src/downloads/`
- `mod.rs` owns the stable trait (`DownloadClient`), declarative capability struct (`ClientCapabilities` resolved by pure `client_capabilities(type)`), shared utilities (`payload.rs`, `infohash.rs`, `path_mapping.rs`), and thin factory/dispatcher.
- Every concrete target owns **its own dedicated file** (`qbittorrent.rs`, `sabnzbd.rs`, `nzbget.rs`, `transmission.rs`, `deluge.rs`, `rtorrent.rs`, `blackhole.rs`).
- `marquee-core` orchestrators branch on **capabilities**, never on concrete target names.
- **Payoff:** Adding a new target (e.g., **Silo** as a media server, **Slack/Apprise/SMTP** as a notification channel, **Trakt/Letterboxd** as an import list) is *not* a bolted-on cross-cutting feature — it is implementing the top-level framework in one file and registering one enum variant.

### Pattern B — Wholly-Owned Core Platform Services + Clean Sidecars
**Core platform domains** (`auth/`, `iam/`, `external_auth/`, `libraries/`, `catalog/`, `targets/`, `quality/`, `jobs/`, `outbox/`, `config_store/`) are **wholly owned**.
**Sidecar features** (`requests/`, `invites/`, `watchlist/`, `import_lists/`) attach onto core contracts via explicit one-way service APIs, transactional hooks, or `DomainEvent`s — **never** the reverse.

> **The Sidecar Litmus Test:**
> 1. If `requests/`, `invites/`, `watchlist/`, and `import_lists/` were deleted tomorrow, `auth/`, `iam/`, `external_auth/`, `scanner/`, `importer/`, `targets/`, `catalog/`, and `system/backups.rs` must still compile with zero changes.
> 2. No sidecar may directly read, mutate, or overload a core table (`users`, `roles`, `role_permissions`, `user_roles`, `user_permission_overrides`, `user_identities`, `job_schedules`, raw `settings` rows) when a core service owns that table.

---

## 2. Project-Wide Architecture Health Map (Full 6-Crate Audit)

| Crate / Subsystem | Current Health | Primary Structural Finding | Track |
|---|---|---|---|
| **`marquee-domain`** | **Clean** | 100% pure Rust, zero DB/HTTP/async, zero mutable globals. | Reference |
| **`marquee-integrations/downloads/`** | **Gold Standard** | 1 file per client + `ClientCapabilities` + shared helpers. Minor API fixes only (qBit share limits/sort, Deluge reconnect, Transmission 4.1 prep). | Track 5 |
| **`marquee-integrations/indexers/`** | **Clean** | `client/{mod,query,xml}.rs` + `prowlarr.rs`. Minor Prowlarr `try_join!` resilience fix. | Track 5 |
| **`marquee-integrations/media_servers/`** | **Needs Framework Split** | `client.rs` (718 L) lumps Plex + Jellyfin/Emby; no capabilities struct; Plex.tv & Jellyfin auth HTTP calls leaked into `marquee-core/src/external_auth/`. Ready to split & add **Silo** target. | **Track 1** |
| **`marquee-core/media_servers.rs`** | **Leaks Plex State** | Embeds `PlexDiscoveryStore`, `PlexSectionCache`, ephemeral `plex_client_id` (new Plex device every restart!), and bypasses `MediaServerClient` trait on refresh. | **Track 1** |
| **`marquee-core/{auth,iam,external_auth}`** | **Core — Has Reverse Leaks** | `auth/` is clean, **but** `iam/roles.rs` reaches into `user_invites`, `external_auth/plex.rs` reaches into `user_watchlist_items`, `external_auth/discovery.rs` reads `media_servers` + writes raw `settings` breaking backups, and `external_auth/{plex,jellyfin,discovery,oidc}` run raw `reqwest`. | **Track 2** |
| **`marquee-core/{requests,invites,watchlist}`** | **Sidecars — Bypassing Core** | Directly query/mutate core RBAC/identity/settings/schedule tables; `mdblist_sync.rs` overloads `user_identities` causing a **Last-Admin lockout bypass**; stale-session anti-escalation; `invite.target_plex.*` breaks backups; 6 core write paths hardcode `media_requests` reconciliation. | **Track 2** |
| **`marquee-integrations/notifications/` & `core/notifications.rs`** | **Lumped Monoliths** | `notifications/client.rs` (633 L) lumps all 6 channels with `match` + flat union configs; `core/notifications.rs` is a 1,365 L single file; UI shows unused `username` for `ntfy`. | **Track 3** |
| **`marquee-integrations/lists/` & `core/import_lists/`** | **Single-Target Inline** | `lists/mod.rs` inlines MDBList; `mdblist.rs` builds a fresh unpooled `reqwest::Client` per call; `lists/mod.rs` has post-filter pagination offset bug; `import_lists/sync.rs` misses `disabled` user check & re-loads principal per item. | **Track 3** |
| **`marquee-core/settings/` & `system/backups.rs`** | **Kitchen Sink + Drift** | `settings/` owns 4 config domains + `CrossSeedOutboxHandler` + Calendar iCal token + ETag cache + 2 catalog `JobHandler`s + IAM role queries; `backups.rs` (1,340 L) duplicates ~700 L of drifting validation & rejects raw `settings` keys. | **Track 4** |
| **`marquee-core/{jobs,outbox,read_models}`** | **Fragmented / Leaked** | Scheduled jobs duplicated across 4 hardcoded tables + 2 drifted RBAC visibility switches; `outbox.rs` hardcodes media-server debounce; `read_models/virtual_libraries.rs` does write CRUD inside `ReadModelService`. | **Track 4** |
| **`marquee-db/{rollups,seed}.rs`** | **Domain Policy Leak** | `rollups.rs` parses raw `settings` JSON + embeds `SEADEX_MIN_BONUS_DELTA = 1500` heuristic; `seed.rs` hardcodes RBAC `ROLE_SPECS`, built-in quality profiles, and all 20 job schedules. | **Track 4** |
| **`marquee-server` & `marquee-arr-v3`** | **Mostly Thin — 2 Violations** | Zero `sea_orm` imports, **but** `routes/dashboard.rs:1147` (`GET /calendar/feed-token`) writes to DB on `GET`, and `routes/quality/sync.rs` runs external HTTP fetches & diffing inside Axum handlers. Both leak `TmdbClient` orchestration. | **Track 4** |
| **`marquee-integrations/{metadata,quality_sync}`** | **Targeted Monoliths** | Vestigial `MetadataProvider` trait; `metadata/anime/sources.rs` (867 L) bundles AniList + Fribb + TheXEM; `quality_sync/sync/mapper.rs` (886 L) bundles TRaSH + Profilarr; IMDb uses auto-redirects without per-hop SSRF checks. | **Track 5** |

---

## 3. Critical Bugs & Invariant Violations Uncovered (P0 Triage)

These concrete defects were verified directly in source code during this audit. **Fix P0 items first (or as the opening milestone of their owning track):**

### P0-1. Last-Admin & Passwordless-User Lockout Bypass (`watchlist/mdblist_sync.rs` overloading `user_identities`)
- **Where:** `crates/marquee-core/src/watchlist/mdblist_sync.rs:37,90-297`, `external_auth/plex.rs:541,826-828`, `external_auth/grants.rs:51-55`.
- **Root Cause:** MDBList is a *non-login* watchlist API key, yet it is stored in the core authentication table `user_identities` (`provider = "mdblist"`). Both `unlink_plex_account` (`can_remove_identity`) and `ensure_not_last_admin_if_sole_identity_tx` count **all** `user_identities` rows without filtering to login providers.
- **Impact:** A passwordless Plex-only user (including the **last active Admin**) who links an MDBList key appears to have 2 identities, bypassing lockout protection and allowing deletion/revocation of their sole login method. `"mdblist"` also leaks into `UserView.identities` (`iam/users.rs:173-186`) and `UserRequestPolicyView.auth_providers` (`requests/policy.rs:1508-1512`).
- **Fix (Track 2):** Move MDBList account links out of `user_identities` into a dedicated watchlist-owned table (e.g., `user_watchlist_links`) AND filter `user_identities` lockout counts explicitly to login providers (`"plex"`, `"jellyfin"`, `"oidc"`, `"forward_auth"`, future `"silo"`).

### P0-2. Unrestorable System Backups (`external_auth/discovery.rs` & `invites/service.rs` raw `settings` writes)
- **Where:** `crates/marquee-core/src/external_auth/discovery.rs:40-43,342-363` (`auth.plex.discovery_{token_enc,machine_id,client_id}`), `invites/service.rs:49-62,484-504` (`invite.target_plex.{invite_id}`), `system/backups.rs:63-84,923-940,1109-1114`.
- **Root Cause:** `create_backup` dumps **all** rows from `settings`, while `restore_backup` strictly rejects any key not in `ALLOWED_SETTING_KEYS` (and caps at `MAX_BACKUP_SETTINGS = 64`). Also note AAD mismatch (`b"settings:..."` plural vs `ConfigStore`'s `"setting:..."`).
- **Impact:** Any instance that persisted Plex server user discovery credentials or created a Plex-targeted invite produces backups that **fail restore validation**.
- **Fix (Track 2 & Track 4):** Move `target_plex_{id,username,email}` to proper nullable columns on `user_invites`; store Plex discovery credentials either through `ConfigStore` (with explicit backup handling / exclusion of ephemeral operational secrets) or on a dedicated table, and replace `ALLOWED_SETTING_KEYS` + 700 L of duplicated validation with a declarative settings registry.

### P0-3. HTTP `GET` Performing a DB Write (`AGENTS.md` Hard Invariant #3 Violation)
- **Where:** `crates/marquee-server/src/routes/dashboard.rs:1147` (`GET /calendar/feed-token` → `settings.get_or_create_calendar_feed_token()`).
- **Impact:** Violates compile-time `ReadDb`-only `GET` separation; writes to `settings` on first `GET`.
- **Fix (Track 4):** Make `GET /calendar/feed-token` strictly read-only (`ReadDb`, returning `Option<String>` / `configured: bool`) and provision/rotate tokens exclusively via `POST`.

### P0-4. Direct External HTTP & Business Logic in Axum Route Handlers
- **Where:** `crates/marquee-server/src/routes/quality/sync.rs:458-545,656-796`.
- **Impact:** Route handlers directly instantiate `QualitySyncClient`, call `fetch_bad_groups_feed_with_resilience`, validate URLs, and compute catalog diffs inside `marquee-server` instead of `QualityService`.
- **Fix (Track 4):** Move catalog listing, import diffing, and bad-groups refresh orchestration into `QualityService` in `marquee-core`.

### P0-5. SQLite vs. PostgreSQL Missing Index Parity Bug
- **Where:** `crates/marquee-db/src/migration/m20261229_000016_import_lists_and_mdblist.rs:349-354`.
- **Impact:** SQLite table rebuild of `media_requests` dropped `idx_media_requests_target (version_target_id)` and never recreated it (exists on PostgreSQL only), turning target-to-request reconciliation into full table scans on SQLite.
- **Fix (Track 2 migration):** Recreate `idx_media_requests_target` (`IF NOT EXISTS`) in the next migration.

### P0-6. RBAC / Security Anti-Escalation & Invite Hardening Gaps
- **Stale-session anti-escalation:** `requests/policy.rs:346-429,834-904` and `invites/service.rs:138-216,268-443,558-617` check the 30s-cached `AuthPrincipal` instead of reloading live DB permissions via `iam::users::resolve_actor_permissions_tx`, and inspect raw `role_permissions` without `expand_role_permissions`.
- **Unverified Plex binding on local invite signup:** `invites/redeem.rs:149-175` inserts `user_identities(provider="plex", provider_subject=target.plex_id)` during *local* password signup without proving the redeemer owns that Plex account.
- **Argon2 DoS semaphore bypass:** `invites/redeem.rs:95` hashes passwords via raw `spawn_blocking` instead of `AuthService::hash_password_for_user` (bypassing the 4-permit `password_semaphore` and `Zeroizing` wrapper).
- **Disabled-user leaks:** `import_lists/sync.rs:374-385` never checks `user_model.disabled` (and reloads principal inside the per-item loop); `watchlist/mdblist_sync.rs:289-321,484-603` skips both `users.disabled` filtering on sync and `req_settings.enabled` on auto-requests, and returns 500 instead of `409 Conflict` on duplicate MDBList account links.

### P0-7. External HTTP SSRF, Pooling, Breaking Changes & Data-Loss Bugs
- **Jellyfin 10.11 / 12.0+ breaking change:** `X-Emby-Token` and `X-Emby-Authorization` are deprecated/removed in favor of `Authorization: MediaBrowser Token="...", Client="Marquee", Device="Server", DeviceId="...", Version="..."` (`media_servers/client.rs`, `external_auth/{jellyfin,discovery}.rs`).
- **MDBList unpooled auto-redirect client + pagination bug:** `metadata/mdblist.rs:366` calls `self.http.build(false, None)` on every request (destroying connection pooling + enabling unguarded redirects); `lists/mod.rs:142-145` advances `offset` by post-filter count instead of raw page size (premature termination / offset drift).
- **IMDb unguarded redirects:** `metadata/imdb.rs:48` uses `factory.build(false, None)` instead of manual SSRF-safe redirects.
- **Plex Watchlist silent truncation + accidental pruning (>2,000 items):** `plex_watchlist.rs:16-17` caps at 40×50 = 2,000 items, and `plex_sync.rs:436-454` prunes any existing watchlist item beyond 2,000 because it's absent from `active_keys`.
- **Plex ephemeral `client_id` on restart:** `media_servers.rs:167` generates a new `Uuid::new_v4()` on every restart, creating a duplicate authorized device on the user's Plex account every time they discover servers.

---

## 4. Detailed Project-Wide Implementation Tracks

---

### Track 1 — Media Server Integration Framework + Silo Target

#### Goal
Elevate **Media Server Integration** into a clean, capability-driven framework (mirroring `downloads/`) where **Plex**, **Jellyfin/Emby**, and **Silo** are self-contained targets in their own modules, all media-server HTTP calls live strictly inside `marquee-integrations`, and `marquee-core/src/media_servers.rs` has zero provider-specific branches or state.

#### Current State (Verified)
- **Domain:** `MediaServerType` (`crates/marquee-domain/src/enums.rs:194-198`): `Plex | Jellyfin | Emby`.
- **DB:** `media_servers` (`m20260101_000001_v2_initial.rs:2201-2229`) with `CHECK (server_type IN ('plex', 'jellyfin', 'emby'))`, encrypted `api_token_enc` (per-row AAD `media_servers:{id}:api_token`), `path_mappings_json`, event booleans (`notify_on_{import,upgrade,rename,delete}`). *Missing:* optional `machine_id` / `external_server_id` column.
- **Integrations (`crates/marquee-integrations/src/media_servers/`):**
  - `mod.rs` (214 L): `MediaServerClient` trait (`test`, `refresh_path`, `refresh_all`), `HttpMediaServerClient`, `apply_path_mappings`.
  - `client.rs` (718 L): Lumps Plex + Jellyfin/Emby in one file with `match server_type`; owns `PlexSectionCache`.
  - `plex_discovery.rs` (899 L): `PlexDiscoveryStore`, PIN OAuth, `/api/v2/resources`, `/api/v2/user`, `/api/users` XML, `/api/v2/home/users`.
  - `plex_watchlist.rs` (496 L): `PlexWatchlistClient`.
- **Core leaks:**
  - `crates/marquee-core/src/media_servers.rs` (1,260 L): Hardcodes `plex_discovery`, `plex_cache`, ephemeral `plex_client_id`, `plex_api_base`, `create_plex_pin`/`poll_plex_pin`, `if server_type != Plex` validation, and calls `client::refresh_library_with_cache` directly (bypassing `MediaServerClient`).
  - `crates/marquee-core/src/external_auth/{plex,jellyfin,discovery}.rs`: Duplicate Plex.tv PIN/user/resources HTTP calls and run raw Jellyfin `GET /System/Info/Public`, `POST /Users/AuthenticateByName`, and `GET /Users` directly in `marquee-core`.
- **Outbox:** Topic `media_server.refresh_path` (currently defined in `media_fs/mod.rs:16`), debounced in `outbox.rs`. Payload already carries `{ event, library_id, media_item_id?, version_target_id?, path }`, though `MediaServerOutboxHandler` only reads `path`, `event`, and retry `server_id`.
- **Routes & UI:** `routes/integrations.rs:330-600`; `MediaServerFormModal.vue` (hardcodes `'plex'|'jellyfin'|'emby'`, placeholders, auto-names, `v-if="isPlex"`), `SetupResourcesStep.vue:141-149`.

#### Target Architecture
```text
crates/marquee-integrations/src/media_servers/
├── mod.rs            ← MediaServerClient trait, MediaServerCapabilities, media_server_capabilities(),
│                       MediaServerUserDirectory trait, MediaServerCredentialAuth trait,
│                       MediaServerContext (shared http, resilience, instance_client_id, section cache),
│                       PathMapping + apply_path_mappings, build_media_server_client() factory
├── plex/
│   ├── mod.rs        ← PlexMediaServerClient (PMS /, /identity, /library/sections, partial refresh,
│   │                   Delete parent-dir handling, optional emptyTrash, PlexSectionCache, machineIdentifier)
│   ├── cloud.rs      ← Single unified PlexTvClient (PIN OAuth + expiresIn, /api/v2/resources + includeIPv6=1,
│   │                   /api/v2/user, /api/users + /api/v2/home/users diagnostics, HttpResilience)
│   └── watchlist.rs  ← PlexWatchlistClient (truncation detection so sync never prunes >2k lists,
│                       investigate includeGuids=1 / batched /library/metadata/{k1},{k2})
├── jellyfin.rs       ← JellyfinMediaServerClient (handles Jellyfin & Emby; Authorization: MediaBrowser ...,
│                       /System/Info, /System/Info/Public, /Library/VirtualFolders, /Library/Media/Updated,
│                       /Library/Refresh, /Users, /Users/AuthenticateByName)
└── silo.rs           ← SiloMediaServerClient (target implementation — see below)
```

**Declarative Capabilities (mirroring `downloads::ClientCapabilities`):**
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaServerCapabilities {
    pub targeted_path_refresh: bool,     // Plex: true, Jellyfin/Emby: true, Silo: via library roots / quick refresh
    pub delete_event_aware: bool,        // Plex (parent dir), Jellyfin/Emby (Deleted), Silo (quick refresh)
    pub async_refresh_jobs: bool,        // Silo: true (202 Accepted + Location + Retry-After)
    pub supports_pin_discovery: bool,    // Plex: true
    pub supports_user_directory: bool,   // Plex: true, Jellyfin/Emby: true, Silo: future/verify
    pub supports_credential_auth: bool,  // Jellyfin/Emby: true, Silo: future/verify
    pub default_port: u16,               // Plex: 32400, Jellyfin/Emby: 8096, Silo: 8090
}
```

**Silo Target Contract (`media_servers/silo.rs`, per [`EXTERNAL_API_REFERENCE.md` §3.3](./EXTERNAL_API_REFERENCE.md)):**
- **Auth & Port:** Admin API key (`sa_` prefix) via `X-API-Key` (or `Authorization: Bearer`) against Silo's primary web server port (e.g., `:8090`), **never** Silo's Jellyfin-compatibility port (`:8096`).
- **`test()`:** `GET /api/v1/health` + `GET /api/v2/libraries/capabilities` (admin auth verification) + paginated `GET /api/v2/libraries/roots` (`limit=200`, following `page.next_cursor` while `page.has_more`) mapped to `Vec<RemoteLibraryInfo>`.
- **`refresh_path(path, event)` / `refresh_all()`:** Match `mapped_path` against discovered library roots (cached via shared section cache) → `POST /api/v2/libraries/{id}/refresh-metadata` with `{"mode": "quick"}`. Treat `202 Accepted` (with `Location: /api/v2/library-jobs/{job_id}` & `Retry-After`) as success; never use `"mode": "full"` on routine imports; never call deprecated `/api/v1/*` functional routes (`410 Gone`).

**Migration & UI Touchpoints:**
- New migration widening `media_servers.server_type` `CHECK` to `('plex', 'jellyfin', 'emby', 'silo')` (both SQLite rebuild preserving all indexes + PostgreSQL `ALTER TABLE`), plus optional `machine_id VARCHAR(128) NULL`.
- Pass persisted instance `X-Plex-Client-Identifier` (single source from `ConfigStore`) into `MediaServerContext` instead of ephemeral `Uuid::new_v4()` or hardcoded `"marquee-media-server-client"`.
- Drive `MediaServerFormModal.vue` from a provider metadata descriptor map (label, default port/URL placeholder, token label, supports PIN discovery) so adding Silo is adding one descriptor entry + i18n keys.

---

### Track 2 — Wholly-Owned Core Platform (Auth / IAM / External Identity) vs. Sidecars (Requests / Invites / Watchlist)

#### Goal
Enforce a strict, one-way architectural boundary:
- **Core (`auth/`, `iam/`, `external_auth/`)** wholly owns `users`, `roles`, `role_permissions`, `user_roles`, `user_permission_overrides`, `user_identities` (login identities only!), `sessions`, `api_keys`, `audit_logs`, RBAC permission expansion, anti-escalation, and user provisioning.
- **Sidecars (`requests/`, `invites/`, `watchlist/`)** own only their own domain tables and call Core APIs — zero reverse imports from Core into Sidecars, and zero sidecar direct queries/writes against core auth/RBAC tables.

#### Complete Boundary Leak Inventory (Exact Citations)
1. **Reverse Leaks (Core → Sidecar — must reach ZERO):**
   - `iam/roles.rs:403-427` → queries/deletes `user_invites` inside `delete_role` (without invite advisory lock or cleaning `invite.target_plex.*`).
   - `external_auth/plex.rs:15,548-555,851-858` → queries and deletes `user_watchlist_items` (and forgets `DomainEvent::WatchlistUpdated`).
   - `external_auth/discovery.rs:17,33,584-604` → queries `media_servers` table directly & calls `decrypt_media_server_token`.
   - Core media pipelines (`scanner/target_scan.rs:421,644`, `importer/import_flow.rs:660`, `targets/files.rs:195`, `targets/relocation.rs:465,549`, `targets/delete.rs:104,267,293`, `catalog/merge.rs:322`) → directly mutate `media_requests` and invoke `reconcile_requests_for_target_tx`.
2. **Sidecar Bypasses (Sidecar → Core Tables — must route through Core APIs):**
   - `watchlist/mdblist_sync.rs:37,90-297` → **overloads `user_identities` with `provider = "mdblist"`** (P0-1 lockout bypass!).
   - `watchlist/plex_sync.rs:83,97-109,126-130,364-374,496-514,663-667` → directly reads `settings("auth.plex_client_id")`, decrypts/mutates `user_identities`, and reads `user_request_quotas`.
   - `requests/policy.rs:133-145,236-773,879-904,1498-1533` → directly queries all 6 RBAC/identity tables, re-implements 5-table permission loader & Plex `token_stale` JSON parsing, mutates `job_schedules` for `JOB_PLEX_WATCHLIST_SYNC`, and skips `resolve_actor_permissions_tx` + `expand_role_permissions`.
   - `invites/service.rs` & `invites/redeem.rs` → directly insert `users`, `user_roles`, `user_identities`, `user_request_profile_grants`, `user_request_quotas`; bypass `AuthService::hash_password_for_user`; stash `invite.target_plex.{id}` in `settings` (P0-2); bind unverified Plex ID on local signup; skip live DB anti-escalation.

#### Target Core Service Contracts to Add (in `iam/` & `external_auth/`)
1. **On `IamService` (construct *before* sidecars in `runtime.rs`!):**
   - `batch_user_rbac_summaries_conn(&self, conn)` — single source of truth replacing 4 duplicated 5-table loaders (`auth/mod.rs`, `iam/users.rs`, `requests/policy.rs`, `external_auth/discovery.rs`).
   - `ensure_actor_can_manage_role_tx(tx, actor_id, actor_cap, role_id)` & `ensure_actor_can_manage_user_tx(tx, actor_id, actor_cap, target_user_id)` — live-DB anti-escalation using `resolve_actor_permissions_tx` + `expand_role_permissions` + `ensure_perms_subset`.
   - `provision_user_tx(tx, ProvisionUserSpec)` — single transactional helper for creating a user + assigning roles (`source`) + auditing + password hashing via `AuthService::hash_password_for_user` (used by `IamService::create_user`, `ExternalAuthService`, and `InviteService::redeem`).
   - `RoleDeleteGuard` trait (or pre-delete hook registry on `IamService`) so `InviteService` registers its own role-deletion guard/cleanup (`active invites block deletion; inactive invites cleaned with invite advisory lock`) without `iam/roles.rs` ever importing `user_invites`!
2. **On `ExternalAuthService`:**
   - Single owner of `user_identities` (strictly **login** providers only, with `const LOGIN_PROVIDERS` guard in `ensure_not_last_admin_if_sole_identity_tx` and `can_remove_identity`).
   - Typed `IdentityMetadata` helper replacing all 5 ad-hoc `metadata_json` / `token_stale` parsers.
   - Public internal token API for sidecars:
     - `get_provider_token(&self, user_id, provider) -> Result<Option<ProviderTokenHandle>>` (returns decrypted token + `instance_client_id` + `identity_id`)
     - `list_active_provider_tokens(&self, provider) -> Result<Vec<UserProviderToken>>` (filters out `users.disabled == true` automatically!)
     - `mark_token_stale(&self, identity_id, stale: bool) -> Result<()>`
     - `batch_login_provider_summaries(&self)` (for `requests/policy.rs` UI display without querying `user_identities`).
   - Emit `DomainEvent::ExternalIdentityUnlinked { user_id, provider }` (or allow `WatchlistService` / route orchestrator to prune synced watchlist rows when unlinking Plex) so `external_auth/plex.rs` never touches `user_watchlist_items`.
   - Accept `MediaServerService` (read-only credential accessor) instead of querying `media_servers` table directly in `discovery.rs`.
3. **Target Sidecar Ownership & Schema Cleanup (Migration `m0018`):**
   - **New table `user_watchlist_links`** (owned by `watchlist/`): `(id, user_id FK CASCADE, provider CHECK IN ('mdblist'), external_subject, api_key_enc, metadata_json, auto_request_movies, auto_request_tv, token_updated_at, created_at, updated_at)` + migrate existing `user_identities WHERE provider = 'mdblist'` rows into it and delete them from `user_identities`.
   - **Move Plex auto-request prefs & sync schedule ownership cleanly to `watchlist/`:** Either add a `user_watchlist_preferences` table (or columns on a watchlist-owned table) and `watchlist.settings` key (moving `plex_watchlist_sync_enabled` & `plex_watchlist_sync_interval_secs` out of `requests.settings`, with backwards-compatible DTO mapping in `routes/requests/` until UI migrates).
   - **Promote `invite.target_plex.*` out of `settings` into `user_invites`:** Add nullable columns `target_plex_id`, `target_plex_username`, `target_plex_email` to `user_invites` and backfill/clean existing `settings` rows in the migration (fixing P0-2 and ensuring `delete_role`/revoke cleanup is automatic).
   - **Recreate missing SQLite index `idx_media_requests_target`** on `media_requests(version_target_id)` (fixing P0-5).
   - **Core-to-Request Target Reconciliation Hook:** Define a tiny `TargetLifecycleHook` trait (`on_target_changed_tx(tx, version_target_id)`, `on_target_deleted_tx(tx, version_target_id)`, `on_media_merged_tx(tx, from_id, to_id)`) injected as an `Option<Arc<dyn TargetLifecycleHook>>` (or `Vec<...>`) into `CatalogService`, `TargetService`, `ScannerService`, and `ImportService` so core media pipelines never import `marquee_db::entities::media_requests` directly.
   - **Unify Watchlist auto-request engine:** Merge the two diverged `process_*_auto_requests` implementations (`plex_sync.rs:478-631` and `mdblist_sync.rs:483-603`) into one shared `watchlist/auto_request.rs` (checks `req_settings.enabled`, checks `!user.disabled`, chunks `IN (...)` by 500, audits link/unlink).

#### Required `runtime.rs` Construction Order Update
```text
ConfigStore ──▶ AuthService ──▶ IamService ──▶ MediaServerService ──▶ ExternalAuthService
                                    │                                       │
                                    ▼                                       ▼
                              RequestService ◀────────────────────── WatchlistService
                                    │                                       │
                                    ▼                                       ▼
                              InviteService                          ImportListService
```
*(Constructing `IamService` and `ExternalAuthService` before `RequestService`/`WatchlistService`/`InviteService` eliminates the circular reason those sidecars bypassed IAM and ExternalAuth in the first place!)*

---

### Track 3 — Notifications & Import Lists Target Frameworks

#### Goal
Apply Pattern A (1 file per target + declarative capabilities + factory in `marquee-integrations`) to **Notifications** and **Import Lists**, and fix the MDBList pooling/pagination bugs.

#### 3A. Notifications (`marquee-integrations/src/notifications/` + `marquee-core/src/notifications.rs`)
- **Current State:** `notifications/client.rs` (633 L) lumps all 6 channels behind `match channel_type` with flat union structs (`ChannelPublicConfig`, `ChannelSecretConfig`). `marquee-core/src/notifications.rs` is a 1,365 L monolith. UI `NotificationsSettingsView.vue` (662 L) mixes list + modal + 6 hardcoded channel branches (and shows an unused `username` field for `ntfy`).
- **Target Shape:**
  ```text
  crates/marquee-integrations/src/notifications/
  ├── mod.rs         ← NotificationChannel trait, NotificationChannelCapabilities,
  │                    NotificationEvent, NotificationPayload, shared formatting/redaction,
  │                    build_notification_channel() factory
  ├── discord.rs
  ├── ntfy.rs        ← fix: support optional Basic Auth if username+token set, or remove unused UI field
  ├── gotify.rs
  ├── pushover.rs
  ├── telegram.rs    ← fix: inspect JSON {"ok": false} even on HTTP 2xx
  └── webhook.rs
  ```
  - Split `crates/marquee-core/src/notifications.rs` (1,365 L) into `notifications/{mod.rs, types.rs, validation.rs, service.rs, outbox.rs}` and extract `NotificationChannelModal.vue` driven by channel capability descriptors.

#### 3B. Import Lists (`marquee-integrations/src/lists/` + `marquee-core/src/import_lists/`)
- **Current State:** `lists/mod.rs` (156 L) defines `ImportListProvider` trait AND inlines `MdbListImportListProvider`; `core/import_lists/service.rs:31-50,419-435` matches on `ImportListProviderType`; `service.rs:439-548` contains unused exclusion CRUD duplicated with `targets/exclusions.rs`; `ImportListsSettingsView.vue` is 100% hardcoded to MDBList and omits `create_request` in the action `<select>`.
- **Target Shape:**
  ```text
  crates/marquee-integrations/src/lists/
  ├── mod.rs         ← ImportListProvider trait, ImportListCapabilities, ExternalListItem,
  │                    validate_provider_config(), build_import_list_provider() factory
  └── mdblist.rs     ← MdbListImportListProvider (extracted; future: trakt.rs, letterboxd.rs, stevenlu.rs)
  ```
- **Required Fixes Included:**
  - Fix `metadata/mdblist.rs:366`: switch `self.http.build(false, None)` → `self.http.get_or_build_no_redirects(false, None)` (restores connection pooling + SSRF no-redirect safety); unify `unified=1`.
  - Fix `lists/mod.rs:142-145`: return `(raw_count, filtered_items)` from `MdbListClient` so pagination advances `offset` by `raw_count`, not post-filter count.
  - Fix `import_lists/sync.rs:374-385`: hoist `request_user_id` principal resolution outside the per-item loop and enforce `!user.disabled`.
  - Remove dead/duplicated exclusion CRUD from `import_lists/service.rs:439-548` (or clearly designate one canonical owner).

---

### Track 4 — Platform Backbone Cleanup (Settings/Backups, Jobs Registry, `marquee-db`, `marquee-server`, `marquee-arr-v3`)

#### Goal
Eliminate the remaining cross-crate boundary leaks uncovered by the full-project audit so the entire 6-crate DAG stays clean as the app grows.

#### Concrete Work Items
1. **Close the 2 `marquee-server` Invariant Violations (Immediate):**
   - `routes/dashboard.rs:1147` (`GET /calendar/feed-token`): make strictly `ReadDb` (no DB write on `GET`; mint/rotate via `POST`).
   - `routes/quality/sync.rs:458-545,656-796`: move `QualitySyncClient` + `fetch_bad_groups_feed_with_resilience` + catalog diffing into `QualityService` in `marquee-core`.
   - Move `rematch_media_item` post-rematch `JOB_LIBRARY_RESCAN` enqueue (`routes/media/unmatched.rs:261-281`) into `CatalogService`.
2. **Decompose the `settings/` Kitchen Sink & Eliminate `system/backups.rs` Validation Drift:**
   - Move `CrossSeedOutboxHandler` (`settings/mod.rs:881-998`) into a `marquee-integrations/src/cross_seed.rs` adapter + `importer/` (or `acquisition/`) outbox consumer (and make `allow_insecure_tls` configurable).
   - Move `AnimeMappingSyncJobHandler` & `ImdbRatingsSyncJobHandler` (`settings/metadata.rs:582-808`) into `catalog/` (matching `MdbListRatingsSyncJobHandler`).
   - Move generic `http_metadata_cache` ETag helpers (`settings/metadata.rs:522-578`) to a dedicated `marquee-core/src/http_cache.rs` (or `config_store.rs`).
   - Move Calendar iCal token lifecycle (`settings/mod.rs:767-823`) into `auth/` (or `read_models/calendar.rs` companion service).
   - Replace `backups.rs`'s hardcoded `ALLOWED_SETTING_KEYS` + 700 L of duplicated validation with a **declarative `SettingDescriptor` registry** where each domain registers its key, validator fn, backup-inclusion policy (`Include` / `ExcludeEphemeral`), and optional post-restore hook (e.g., schedule resync).
3. **Unified `JobSpec` Registry (Single Source of Truth for All Background Jobs):**
   - Replace the 4 fragmented hardcoded job tables (`marquee-db/src/seed.rs::DEFAULT_SCHEDULES`, `jobs/mod.rs::canonical_schedule_dedup_key`, `jobs/worker.rs::schedule_{priority,queue_class}`, `runtime.rs::register_handler_sync`) + 2 drifted RBAC visibility switches (`marquee-server/routes/jobs.rs:121-137` vs `marquee-arr-v3/activity/commands.rs:53-75`) with one `JobSpec { kind, default_interval_secs, default_enabled, dedup_key, priority, queue_class, required_permission, handler }` registered in `marquee-core`.
   - Move `RecomputeProfileCutoffsHandler` out of `runtime.rs:81-101` into `quality/`; migrate `"housekeeping_pruning"` to a registered `JobHandler` and delete the dead `run_builtin_job()` fallback in `jobs/worker.rs:879-915`.
4. **Pull Domain Policy Out of `marquee-db`:**
   - Pass resolved scoring/cutoff policy structs into `marquee-db/src/rollups.rs` instead of reading raw `settings` JSON and hardcoding `SEADEX_MIN_BONUS_DELTA = 1500` inside `marquee-db`.
   - Move `seed.rs` RBAC `ROLE_SPECS`, default quality profiles, and `DEFAULT_SCHEDULES` seeding to a `marquee-core::bootstrap` module invoked after `DbPools::connect_and_migrate` (keeping `marquee-db` strictly schema/pools/queries/dialect helpers, plus adding a small `SelectExt::lock_exclusive_pg` dialect helper to remove 9 `DatabaseBackend::Postgres` branches in `marquee-core`).
5. **Clean `outbox.rs`, `media_fs`, `read_models`, and `marquee-arr-v3`:**
   - Move `OUTBOX_TOPIC_*` constants out of `media_fs/mod.rs:16-18` into `outbox.rs` (or their owning domains) and generalize debouncing on `OutboxEventInput` so `outbox.rs` has zero media-server-specific branching.
   - Move `virtual_libraries` write CRUD (`read_models/virtual_libraries.rs`) out of `ReadModelService` into `LibraryService` (keeping `ReadModelService` 100% read-only) and drop unused `_http` parameter.
   - Stop exposing raw `TmdbClient` in `marquee-server` and `marquee-arr-v3` handlers — expose cohesive `CatalogService`/`TargetService` entry points instead (and retire the vestigial `MetadataProvider` trait in `marquee-integrations/src/metadata/mod.rs:58`).
   - Optional cohesion splits: `routes/dashboard.rs` (1,358 L), `routes/media_management.rs` (1,158 L), `marquee-arr-v3/src/{integrations,system}.rs` (1,258 L / 1,199 L).

---

### Track 5 — External API Hardening & Remaining Adapter Splits

*(Full endpoint-by-endpoint specs, official doc URLs, and "Never Use" rules live in [`EXTERNAL_API_REFERENCE.md`](./EXTERNAL_API_REFERENCE.md).)*

- **Security / Correctness:**
  - **IMDb (`metadata/imdb.rs:48`):** Replace `factory.build(false, None)` with `get_or_build_no_redirects` + manual SSRF-safe redirect hops (matching `tvmaze.rs` / `fribb`).
  - **OIDC (`external_auth/oidc.rs`):** Move HTTP calls to `marquee-integrations/src/auth_providers/oidc.rs` with `HttpResilience`; support `client_secret_basic` alongside `client_secret_post`; cache discovery doc; allow optional fallback to verified `id_token` claims if `userinfo_endpoint` fails.
  - **GitHub Quality Sync (`quality_sync/sync/fetch.rs:108-110`):** Short-circuit on `403` rate limit in `check_or_fetch_github_head_etag`; add ETag caching to `bad_groups.rs`.
  - **Prowlarr (`indexers/prowlarr.rs:264-268`):** Decouple `/api/v1/downloadclient` error from failing the entire `fetch_snapshot` indexer sync.
- **Download Clients (`downloads/`):**
  - **qBittorrent (`qbittorrent.rs:657-686,380-480`):** Do not overwrite unset share-limit axis with `-2` (read current or omit unset axis); add `sort=added_on` on paginated `torrents/info`.
  - **Deluge (`deluge.rs:95-114`):** Re-verify `web.connected` / `web.connect` when a cached `_session_id` encounters a restarted `deluged`.
  - **SABnzbd (`sabnzbd.rs:506-510`):** Verify `nzo_ids` on history delete (matching queue delete).
  - **Transmission (`transmission.rs`):** Detect `X-Transmission-Rpc-Version` header on `409` to prepare for Transmission 4.1+ JSON-RPC 2.0 (`"jsonrpc": "2.0"`, `snake_case`).
- **Remaining Multi-Provider Monolith Splits:**
  - Split `marquee-integrations/src/metadata/anime/sources.rs` (867 L) into `anime/{anilist.rs, fribb.rs, xem.rs}` (preserving `If-None-Match` across safe Fribb redirects + adding TTL caches for AniList/TheXEM).
  - Split `marquee-integrations/src/quality_sync/sync/mapper.rs` (886 L) into `mapper/{mod.rs, trash.rs, profilarr.rs}`.

---

## 5. Cross-Cutting Duplication Ledger (Eliminate During Tracks 1–4)

| Duplicated Logic | Exact Locations | Canonical Home |
|---|---|---|
| **5-table RBAC + user/role/override loader** | `auth/mod.rs:354-436`, `iam/users.rs:206-322`, `requests/policy.rs:496-733`, `external_auth/discovery.rs:117-209` | `IamService::batch_user_rbac_summaries_conn` |
| **`user_identities.metadata_json` / `token_stale` JSON** | `external_auth/plex.rs:46-95`, `external_auth/discovery.rs:440-445`, `requests/policy.rs:1518-1524`, `watchlist/plex_sync.rs:43-64`, `watchlist/mdblist_sync.rs:71-75` | `external_auth::IdentityMetadata` |
| **`tmdb_provider_for(MediaType)`** | `requests/fulfill.rs:43`, `watchlist/service.rs:46`, `watchlist/plex_sync.rs:66`, `watchlist/mdblist_sync.rs:77`, `import_lists/sync.rs:34` | `marquee_domain::ExternalIdProvider::tmdb_for(MediaType)` |
| **`sanitize_poster_url`** | `requests/service.rs:56-72`, `watchlist/service.rs:28-44` | Shared helper in `marquee-core` (or `marquee-domain`) |
| **`non_empty_trimmed`** | `external_auth/mod.rs:155`, `invites/service.rs:64` | Shared `marquee-core` util |
| **`auth.plex_client_id` + 4 Plex Client IDs** | `media_servers/client.rs:17`, `core/media_servers.rs:167`, `external_auth/mod.rs:32`, `watchlist/plex_sync.rs:26,90`, `system/backups.rs:58` | Single `ConfigStore` key (`auth.plex_client_id`) read once via `ExternalAuthService` / `SettingsService` |
| **Watchlist auto-request loop** | `watchlist/plex_sync.rs:478-631`, `watchlist/mdblist_sync.rs:483-603` | `watchlist/auto_request.rs` |
| **Job kind RBAC visibility (`is_library_job_kind`)** | `marquee-server/src/routes/jobs.rs:121-137`, `marquee-arr-v3/src/activity/commands.rs:53-75` | `JobSpec::required_permission` in `marquee-core/src/jobs/` |
| **Settings validation (700 L copy-paste)** | `settings/mod.rs`, `settings/metadata.rs`, `requests/policy.rs`, `routing/`, `acquisition/prowlarr.rs`, `system/backups.rs:175-866` | Domain-owned `SettingDescriptor` validators |
| **Active-invite status predicate** | `invites/service.rs:68-86`, `iam/roles.rs:407-413` | `invites/` only (via `RoleDeleteGuard`) |
| **Import Exclusions CRUD** | `targets/exclusions.rs`, `import_lists/service.rs:439-548` | Single canonical owner (`targets/exclusions.rs`) |

---

## 6. Locked-In Design Decisions (Confirmed 2026-12-20)

1. **Branching & Versioning:** Target **`v2.0.0` GA** via short-lived milestone branches cut from `develop` (`refactor/step1-rbac-iam-kernel`, `refactor/step2-sidecar-boundaries`, `refactor/step3-target-frameworks-silo`, `refactor/step4-backbone-ci-hardening`) — no `v3` branch.
2. **Forward-Auth Revocation (`FED-04`):** Re-validate live `Remote-User` header on trusted-proxy requests for `forward_auth` sessions (fail closed if missing/mismatched).
3. **Plex `require_server_access` With Empty `allowed_machine_ids` (`FED-05`):** Fail closed (deny Plex login until at least one allowed server is configured).
4. **Plex-Targeted Invite + Local Signup (`F-14` / `FED-07`):** Disallow local password signup on Plex-targeted invites (require Plex OAuth to prove ownership of `target_plex_id`).
5. **Calendar Feed Tokens (`F-09`):** Replace the single shared global token with **per-user revocable calendar feed tokens** (`GET` read-only via `ReadDb`, `POST` mint/rotate, auto-invalidated on user disable/delete).
6. **Watchlist Auto-Request Settings (`Track 2`):** Move `mdblist` out of `user_identities` and move `plex_auto_request_*` + watchlist sync schedule into `watchlist`-owned storage (keeping existing API response shapes compatible during transition).
7. **Silo Scope in Step 3 (`Track 1`):** Land `MediaServerClient` (`silo.rs` — health, capabilities, library roots, `mode: "quick"` refresh + `202 Accepted` jobs) first as proof of the Media Server framework; treat Silo external auth as a follow-up once its `/api/v2/` auth schema is pinned.

---

## 7. Approved Architecture-First Execution Sequence & Definition of Done

Build the clean Core Kernel & Pluggable Frameworks **first** so bugs are fixed once inside their final homes (never band-aided in old monoliths and rewritten later):

1. **Step 1 (`refactor/step1-rbac-iam-kernel`) — Core Kernel + Zero-Escape RBAC + Wholly-Owned IAM:** *(Completed & merged into `develop`)*
   - Typed `Permission` enum + declarative Axum extractors (`RequirePerm`, `RequireSession`, `SelfServiceSession`, `RequireAdminSession`) + exhaustive CI route-auth matrix test (`/api/v1` + `/api/v3`).
   - Wholly-owned `IamService` / `ExternalAuthService` / `AuthService` (`ActorContext`, single live-DB anti-escalation, dual-source `user_roles`, issuer-scoped login-only `user_identities`, case-insensitive uniqueness, self-delete/disable `409` guard, usable last-Admin guard, `SessionStore` SSE live revocation + `before_epoch` login guard, per-user revocable calendar tokens, `marquee recover-admin`, complete audit logs + `provider VARCHAR(32)` fix, OIDC/Forward-Auth/Plex/Jellyfin hardening, Arr v3 audit middleware & permission parity, IAM/Security/Auth UI fixes).
   - Core extension contracts: `RoleDeleteGuard`, `IdentityLifecycleHook`, `TargetLifecycleHook` ready for Step 2.
2. **Step 2 (`refactor/step2-sidecar-boundaries`) — Re-Mount Sidecars Cleanly Onto the Kernel (`requests/`, `invites/`, `watchlist/`, `import_lists/`):** *(Completed & merged into `develop`)*
   - Reorder `runtime.rs`, wire `RoleDeleteGuard`, `IdentityLifecycleHook`, and `TargetLifecycleHook` so zero Core modules import sidecar modules/entities.
   - Migrate `mdblist` out of `user_identities` → `user_watchlist_links`, promote `invite.target_plex.*` → columns on `user_invites`, move watchlist sync schedule/auto-request prefs into `watchlist/`, unify `watchlist/auto_request.rs`, fix import-list impersonation & MDBList pooling/pagination bugs.
   - Add automated **Core-vs-Sidecar CI boundary enforcement test**.
3. **Step 3 (`refactor/step3-target-frameworks-silo`) — Pluggable Target Frameworks + Drop-In Silo:** *(Completed & merged into `develop`)*
   - Mirror `downloads/` in `media_servers/` (`plex/`, `jellyfin.rs` w/ `Authorization: MediaBrowser`, **`silo.rs`** + `MediaServerCapabilities` + single persistent `X-Plex-Client-Identifier` + descriptor-driven `MediaServerFormModal.vue`).
   - Split `notifications/client.rs` (6 target files) + `core/notifications.rs` + `NotificationChannelModal.vue`; extract `lists/mdblist.rs` + factory; move OIDC/Plex/Jellyfin HTTP into `marquee-integrations` so `marquee-core` drops `reqwest`.
4. **Step 4 (`refactor/step4-backbone-ci-hardening`) — Platform Backbone, CI Gates & Production Reliability:** *(Implemented on `refactor/step4-backbone-ci-hardening`)*
   - Declarative `SettingDescriptor` & `JobSpec` registries, extract `routes/quality/sync.rs` into `QualityService`, post-rematch rescan into `CatalogService`, injectable `RollupPolicy` in `marquee-db/src/rollups.rs`, fix `develop` CI + 82-table SQLite↔Postgres schema-introspection parity test + multi-subsystem backup/restore + atomic secret key rotation (`MARQUEE_PREVIOUS_SECRET_KEY` + `marquee rotate-key`), graceful shutdown job requeue + overlapped HTTP/background drain + `stop_grace_period: 20s`, `write_tx_retry`, `CatchPanicLayer`, SPA `If-None-Match` `304`, job error redaction, `marquee.sqlite*` hide fix, per-`(topic, dedup_key)` concurrent outbox dispatch, UI `DomainEvent` ↔ `events.ts` parity test + typed `quality.ts` + unauthorized-redirect toast, and remaining external API hardening (IMDb SSRF redirects, GitHub `403` short-circuit + `bad_groups` ETag, Prowlarr decoupling, qBittorrent/Deluge/SABnzbd/Transmission fixes, `anime/{anilist,fribb,xem}.rs` + TTL caches, `mapper/{mod,trash,profilarr}.rs`).

### Definition of Done (Required After Every Milestone)
- [ ] **Rust checks:** `cargo test --workspace` (SQLite + PostgreSQL CI parity), `cargo clippy --workspace --tests -- -D warnings`, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`.
- [ ] **Dependency & TLS checks:** `cargo deny check` (zero `openssl-sys` / `native-tls` / banned crates; zero `sea-orm` in `marquee-domain`, `marquee-integrations`, `marquee-arr-v3`, `marquee-server`).
- [ ] **Contract & Frontend checks:** OpenAPI snapshot regenerated + `ui/src/api/schema.d.ts` updated if any `/api/v1/*` DTO changed; `npm run typecheck` and `vitest` green; mobile-first responsive invariants (`390px` & `768px`, no horizontal overflow, `text-base sm:text-sm`) verified on touched views/modals.
- [ ] **Documentation hygiene:** `//!` module headers & `///` public contract docs on all new/refactored Rust files; top-of-file JSDoc on touched TS/Vue files; [`EXTERNAL_API_REFERENCE.md`](./EXTERNAL_API_REFERENCE.md) & [`CODEBASE_HEALTH_AND_REFACTOR_PLAN.md`](./CODEBASE_HEALTH_AND_REFACTOR_PLAN.md) updated to reflect completed work.
