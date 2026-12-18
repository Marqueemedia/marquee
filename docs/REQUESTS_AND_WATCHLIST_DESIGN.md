# Marquee v2.0 — Requests & Watchlist Design Specification

This document defines the end-to-end architecture for **Media Requests** (profile-gated, quota-enforced, per-season TV aware, natively integrated with Marquee's Routing Engine and Acquisition pipeline) and **Your Watchlist** (unified local bookmarks + Plex Discover Watchlist sync) across all 6 workspace crates and the Vue 3 frontend.

All design decisions strictly preserve the hard engineering invariants in [`AGENTS.md`](../AGENTS.md):
- 6-crate one-way DAG (`marquee-domain` → `marquee-db` / `marquee-integrations` → `marquee-core` → `marquee-arr-v3` / `marquee-server`)
- Dual **SQLite + PostgreSQL** compatibility on every migration, constraint, and query
- Strict **compile-time Read/Write separation** (`ReadDb` only on `GET`, `BEGIN IMMEDIATE` write transactions, never holding a DB write lock across HTTP/disk I/O)
- Zero mutable global state (`OnceLock`); all caches/state instance-owned inside `AppRuntime`
- ChaCha20-Poly1305 encryption with per-row AAD for stored user tokens
- Transactional `outbox_events` for notifications and persistent `jobs` for background syncs

---

## 1. Goals & Product Model

1. **Native Requests Without External *arr Bridges:** Because Marquee owns the catalog, multi-library routing engine (`RoutingService`), quality profiles, and acquisition pipeline, approving a request directly resolves target libraries/root folders, creates or updates `media_items` + `version_targets`, monitors requested seasons, triggers searches, and automatically transitions request status to `partially_available` / `available` as imports land.
2. **Profile-Gated Version Access:** Instead of a hardcoded "Standard vs. 4K" split, admins grant roles and/or individual users access to specific `quality_profiles` per media type, with per-grant `auto_approve` flags (e.g., auto-approve `1080p`, require approval for `4K Remux`).
3. **Per-Season TV Requests from Day One:** TV/Anime requests track individual requested seasons plus a `monitor_future_seasons` flag, enabling partial season requests, additive requests on existing shows, and accurate `partially_available` vs. `available` lifecycle tracking.
4. **Full Quota System:** 3-tier quota inheritance (`Global Default` → `Role Default` → `Per-User Override`) with independent rolling windows for Movies and TV/Anime, live remaining-slot reporting, and fair accounting (declined/cancelled/failed requests do not burn quota).
5. **Unified "Your Watchlist" (Local + Plex):** Every user (Local, Jellyfin, Emby, OIDC, Forward-Auth, Plex) gets personal Watchlist bookmarks immediately on **Discover** and **Dashboard**. Phase 4 layers **Plex Discover Watchlist Sync** (and optional per-user auto-request) onto the exact same table and UI.
6. **Clean Requester Experience with Library Visibility:** The built-in `Requester` role can search, browse libraries, and open the full **Hero Media Page** (`/media/:id`) to verify what's already on the server (and request missing versions or seasons), while all operator noise (file paths, owned-file ledgers, release pickers, queue, wanted/cutoffs, triage, disk space, admin settings) is cleanly hidden.

---

## 2. RBAC, Built-In Roles & Profile Access Grants

### 2.1 New Canonical Permissions (`marquee-domain/src/permissions.rs`)

Extend `ALL_PERMISSIONS` (currently 9) with 4 request permissions (total 13):

| Permission | Purpose |
| :--- | :--- |
| `requests.create` | Submit media requests (subject to granted quality profiles and quotas), view/cancel own requests, and manage own Watchlist. |
| `requests.auto_approve` | Global auto-approve fallback when a profile grant defers to role/user default (`auto_approve = NULL`). |
| `requests.unlimited` | Bypass movie and TV rolling-window request quotas. |
| `requests.manage` | View all users' requests, approve/decline/delete any request, and override target library/profile on approval. |

> **Watchlist Note:** Any authenticated user with `library.view` OR `requests.create` can manage their own personal Watchlist bookmarks.

### 2.2 Built-In Roles (`crates/marquee-db/src/seed.rs`)

Preserve existing roles and add a 5th built-in role **`Requester`**:

| Role | Permissions | Notes |
| :--- | :--- | :--- |
| `Admin` (system) | `*` (all 13) | Always retains all permissions; bypasses quotas and profile gates. |
| `Moderator` | `library.view`, `library.manage`, `library.delete`, `queue.view`, `queue.manage`, `calendar.view`, `system.audit`, `requests.create`, `requests.auto_approve`, `requests.unlimited`, `requests.manage` | Can triage and approve/decline all requests. |
| `User` | `library.view`, `library.manage`, `queue.view`, `calendar.view`, `requests.create`, `requests.auto_approve` | Existing power-user role (can directly manage library or submit auto-approved requests). |
| `Requester` *(new)* | `library.view`, `calendar.view`, `requests.create` | **Default role for household/friend Plex/Jellyfin users.** Can browse libraries, open Hero Media pages, search/discover, manage Watchlist, and submit gated requests. Cannot see Queue, Wanted, Unmatched, file paths, or Settings. |
| `Viewer` | `library.view`, `calendar.view` | Strict read-only; cannot submit requests. |

### 2.3 Profile-Gated Access Model

Admins configure which `quality_profiles` a role or user is allowed to request:

- **Role-level grants:** `role_request_profile_grants(role_id, media_type, quality_profile_id, auto_approve)`
- **User-level overrides:** `user_request_profile_grants(user_id, media_type, quality_profile_id, effect, auto_approve)` where `effect ∈ {'grant', 'deny'}` and `auto_approve ∈ {NULL, true, false}` (`NULL` inherits from role grant or `requests.auto_approve` permission).

**Resolution algorithm (pure function in `marquee-domain`):**
1. If user is `Admin` or has `requests.manage` + `library.manage`, all quality profiles for `media_type` are requestable with `auto_approve = true`.
2. Otherwise:
   - Start with the union of `role_request_profile_grants` across all roles assigned to the user for `media_type` (if multiple roles grant the same profile, `auto_approve` is `true` if any grant is `true`).
   - Apply `user_request_profile_grants` with `effect = 'grant'` (adding profile or overriding `auto_approve`).
   - Apply `user_request_profile_grants` with `effect = 'deny'` (removing profile).
3. If the effective granted profile set for `media_type` is empty, the user cannot submit requests for that `media_type` (UI shows a clear message: *"No requestable quality profiles assigned for Movies/TV"*).

---

## 3. Quota Architecture

### 3.1 3-Tier Quota Resolution

| Tier | Storage | Precedence |
| :--- | :--- | :--- |
| **Global Defaults** | `settings` (`requests.settings` JSON via `ConfigStore`) | Lowest (fallback) |
| **Role Defaults** | `role_request_quotas` table | Overrides Global; when a user has multiple roles, take the **most generous** limit (`0` = unlimited wins, else `MAX(limit)`). |
| **User Overrides** | `user_request_quotas` table | Highest (`NULL` = inherit, `0` = unlimited, `> 0` = explicit cap). |

Each tier specifies:
- `movie_limit: Option<i32>` (`0` = unlimited) and `movie_window_days: Option<i32>` (default `7`)
- `tv_limit: Option<i32>` (`0` = unlimited) and `tv_window_days: Option<i32>` (default `7`)

Global `requests.settings` also includes:
- `enabled: bool` (default `true`)
- `tv_quota_mode: "series" | "season"` (default `"series"` — 1 slot per TV request submission, or 1 slot per requested season)
- `allow_requester_note: bool` (default `true`)
- `auto_search_on_approve: bool` (default `true`)
- `plex_watchlist_sync_enabled: bool` (default `true`)
- `plex_watchlist_sync_interval_secs: i32` (default `600`)

### 3.2 Rolling-Window Accounting Rules

- **Counted statuses:** `pending`, `approved`, `processing`, `partially_available`, `available`.
- **Excluded statuses (immediately restore quota):** `declined`, `cancelled`, `failed`.
- **Bypass:** Users with `Admin` role or `requests.unlimited` return `unlimited: true`.
- **Window calculation:** Count requests by `user_id` where `created_at >= NOW() - window_days` (for `tv_quota_mode = "season"`, sum `COUNT(media_request_seasons)` for TV/Anime requests in the window).
- **`resets_at`:** Timestamp of the oldest counted request in the window + `window_days`, so the UI can display *"Next slot resets in 2 days"*.

---

## 4. Database Schema (`marquee-db`)

All tables, indexes, and `CHECK` constraints are written for identical behavior on **SQLite** and **PostgreSQL**.

### 4.1 `media_requests`

| Column | Type | Constraints / Notes |
| :--- | :--- | :--- |
| `id` | `BIGINT` PK (auto-inc) | `MediaRequestId` |
| `user_id` | `TEXT` NOT NULL | FK → `users(id)` `ON DELETE CASCADE` |
| `media_type` | `TEXT` NOT NULL | `CHECK (media_type IN ('movie', 'series', 'anime'))` |
| `tmdb_id` | `INTEGER` NOT NULL | Canonical TMDB ID for movies & TV/anime |
| `tvdb_id` | `INTEGER` NULL | Populated when known |
| `imdb_id` | `TEXT` NULL | Populated when known |
| `title` | `TEXT` NOT NULL | Snapshot at request time |
| `year` | `INTEGER` NULL | Snapshot release/first-air year |
| `poster_url` | `TEXT` NULL | Snapshot poster URL |
| `quality_profile_id` | `BIGINT` NOT NULL | FK → `quality_profiles(id)` `ON DELETE RESTRICT` |
| `target_library_id` | `BIGINT` NULL | Optional admin override; FK → `libraries(id)` `ON DELETE SET NULL` |
| `media_item_id` | `BIGINT` NULL | Linked on approval (or if item already existed); FK → `media_items(id)` `ON DELETE SET NULL` |
| `version_target_id` | `BIGINT` NULL | Linked target created/updated on approval; FK → `version_targets(id)` `ON DELETE SET NULL` |
| `status` | `TEXT` NOT NULL | `CHECK (status IN ('pending','approved','processing','partially_available','available','declined','cancelled','failed'))` |
| `source` | `TEXT` NOT NULL | `CHECK (source IN ('manual','plex_watchlist'))` |
| `monitor_future_seasons` | `BOOLEAN` NOT NULL DEFAULT FALSE | For TV/Anime: monitor upcoming unaired seasons |
| `note` | `TEXT` NULL | Optional requester note (max 500 chars) |
| `reviewed_by` | `TEXT` NULL | FK → `users(id)` `ON DELETE SET NULL` |
| `reviewed_at` | `TIMESTAMPTZ` NULL | Approval/decline timestamp |
| `decline_reason` | `TEXT` NULL | Optional reason shown to requester |
| `failure_reason` | `TEXT` NULL | Populated if fulfillment fails |
| `created_at` | `TIMESTAMPTZ` NOT NULL | Indexed for rolling-window quota queries |
| `updated_at` | `TIMESTAMPTZ` NOT NULL | |

**Indexes:**
- `idx_media_requests_user_type_created (user_id, media_type, created_at)` — fast rolling-window quota & "My Requests"
- `idx_media_requests_status_created (status, created_at)` — fast admin approval queue
- `idx_media_requests_tmdb_profile (media_type, tmdb_id, quality_profile_id)` — fast duplicate/status lookup
- `idx_media_requests_target (version_target_id)` — fast import-completion availability hook

### 4.2 `media_request_seasons`

| Column | Type | Constraints / Notes |
| :--- | :--- | :--- |
| `id` | `BIGINT` PK (auto-inc) | |
| `request_id` | `BIGINT` NOT NULL | FK → `media_requests(id)` `ON DELETE CASCADE` |
| `season_number` | `INTEGER` NOT NULL | `CHECK (season_number >= 0)` |
| `status` | `TEXT` NOT NULL | `CHECK (status IN ('pending','approved','processing','partially_available','available','declined','cancelled','failed'))` |
| `created_at` | `TIMESTAMPTZ` NOT NULL | |
| `updated_at` | `TIMESTAMPTZ` NOT NULL | |

**Unique Constraint:** `UNIQUE (request_id, season_number)`.

### 4.3 `role_request_profile_grants`, `user_request_profile_grants`, `role_request_quotas`, `user_request_quotas`

- `role_request_profile_grants(id, role_id FK→roles CASCADE, media_type, quality_profile_id FK→quality_profiles CASCADE, auto_approve BOOLEAN NULL, created_at, updated_at)` — `UNIQUE (role_id, media_type, quality_profile_id)`.
- `user_request_profile_grants(id, user_id FK→users CASCADE, media_type, quality_profile_id FK→quality_profiles CASCADE, effect CHECK ('grant','deny'), auto_approve BOOLEAN NULL, created_at, updated_at)` — `UNIQUE (user_id, media_type, quality_profile_id)`.
- `role_request_quotas(role_id PK FK→roles CASCADE, movie_limit INTEGER NULL, movie_window_days INTEGER NULL, tv_limit INTEGER NULL, tv_window_days INTEGER NULL, updated_at)`.
- `user_request_quotas(user_id PK FK→users CASCADE, movie_limit INTEGER NULL, movie_window_days INTEGER NULL, tv_limit INTEGER NULL, tv_window_days INTEGER NULL, plex_auto_request_movies BOOLEAN NOT NULL DEFAULT FALSE, plex_auto_request_tv BOOLEAN NOT NULL DEFAULT FALSE, updated_at)`.

### 4.4 `user_watchlist_items`

| Column | Type | Constraints / Notes |
| :--- | :--- | :--- |
| `id` | `BIGINT` PK (auto-inc) | `WatchlistItemId` |
| `user_id` | `TEXT` NOT NULL | FK → `users(id)` `ON DELETE CASCADE` |
| `media_type` | `TEXT` NOT NULL | `CHECK (media_type IN ('movie', 'series', 'anime'))` |
| `tmdb_id` | `INTEGER` NOT NULL | |
| `tvdb_id` | `INTEGER` NULL | |
| `imdb_id` | `TEXT` NULL | |
| `title` | `TEXT` NOT NULL | |
| `year` | `INTEGER` NULL | |
| `poster_url` | `TEXT` NULL | |
| `source` | `TEXT` NOT NULL | `CHECK (source IN ('local', 'plex'))` |
| `external_rating_key` | `TEXT` NULL | Plex Discover `ratingKey` when `source = 'plex'` |
| `added_at` | `TIMESTAMPTZ` NOT NULL | Preserves user bookmark / Plex watchlistedAt order |
| `synced_at` | `TIMESTAMPTZ` NULL | Last Plex sync timestamp |

**Constraints & Indexes:**
- `UNIQUE (user_id, media_type, tmdb_id, source)`
- `idx_user_watchlist_user_added (user_id, added_at DESC)`

### 4.5 `user_identities` Extension (for Phase 4 Plex Sync)

Add two nullable columns to existing `user_identities` ([user_identities.rs](file:///home/kevin/projects/marquee-v2/crates/marquee-db/src/entities/user_identities.rs)):
- `access_token_enc: TEXT NULL` — ChaCha20-Poly1305 encrypted with per-row AAD `user_identities:{id}:access_token`
- `token_updated_at: TIMESTAMPTZ NULL`

---

## 5. Core Services & Lifecycle (`marquee-core`)

### 5.1 `RequestService`

1. **`list_request_options(user_id, media_type, tmdb_id)`** *(ReadDb)*:
   - Returns:
     - User's granted `quality_profiles` for `media_type` (with `auto_approve` boolean per profile)
     - Current quota state (`movie` & `tv`: `used`, `limit`, `remaining`, `unlimited`, `resets_at`)
     - Existing availability per profile (which profiles already exist on disk, and for TV: per-season status `available` / `partially_available` / `requested` / `unrequested`)
     - Existing active requests for `(media_type, tmdb_id)` so the modal disables already-requested profiles/seasons.
2. **`create_request(principal, input)`**:
   - Validates `requests.create` and global `requests.enabled`.
   - Fetches TMDB metadata snapshot (outside any DB write transaction!) to verify `tmdb_id`, title, year, poster, and valid season numbers.
   - Inside a single `write_tx`:
     - Verifies `quality_profile_id` is in the user's granted profile set for `media_type`.
     - Checks duplicates:
       - **Movies:** Reject `409 Conflict` if an active request (`pending`/`approved`/`processing`/`available`) already exists for `(movie, tmdb_id, quality_profile_id)` OR a `version_target` with that `quality_profile_id` already has a file on disk.
       - **TV/Anime:** Filter/validate requested `season_numbers` against already-available and already-requested seasons for that `quality_profile_id`; reject `409 Conflict` if no new seasons remain.
     - Enforces rolling-window quota (unless `Admin` or `requests.unlimited`).
     - Inserts `media_requests` (+ `media_request_seasons` for TV/Anime).
     - Enqueues `NotificationEvent::RequestPending` into `outbox_events` (if manual approval needed) and broadcasts `request.created` SSE event.
   - If the profile grant resolves to `auto_approve = true`, immediately invokes `fulfill_approved_request(request_id)` (after releasing the initial write tx, since fulfillment may call metadata/routing/search).
3. **`approve_request(admin_principal, request_id, override_input)`**:
   - Validates `requests.manage` and `status == 'pending'`.
   - Allows optional admin override of `quality_profile_id`, `target_library_id`, and `season_numbers`.
   - Marks request `approved`, records `reviewed_by`/`reviewed_at`, enqueues `NotificationEvent::RequestApproved` into `outbox_events`, then runs `fulfill_approved_request`.
4. **`fulfill_approved_request(request_id)`** *(Bridging into Catalog + Routing + Acquisition)*:
   - Evaluates `RoutingService::evaluate` with `(media_type, quality_profile_id, metadata_genres/languages/etc.)` (or uses admin's `target_library_id` override) to determine `library_id` + `root_folder_id`.
   - **If `media_item` does not exist yet:** calls `CatalogService` to add the media item + initial `version_target` with `quality_profile_id` and requested season monitoring (only requested seasons' episodes set to `monitored = true`; if `monitor_future_seasons = true`, sets future-season monitoring flag).
   - **If `media_item` exists, but no `version_target` with `quality_profile_id` exists:** creates a sibling `version_target` in the routed library/root folder with the requested seasons monitored.
   - **If `version_target` with `quality_profile_id` already exists (TV additive season request):** enables `monitored = true` on `version_target_episodes` for the newly requested `season_numbers`.
   - Links `media_item_id` and `version_target_id` on `media_requests`, transitions status to `processing` (or `available` if files already satisfy it), and—if `auto_search_on_approve` is enabled—enqueues a targeted search job in `JobEngine`.
   - On unexpected fulfillment error, sets `status = 'failed'` + `failure_reason` (never loses the request; admin can retry).
5. **Import Availability Sync Hook (`ImportService` → `RequestService::reconcile_for_target_tx`)**:
   - Inside the import commit transaction (or right after rollup recomputation for `version_target_id`), look up open requests (`approved` / `processing` / `partially_available`) linked to `version_target_id`:
     - **Movie:** If `version_target.file_count > 0`, transition request to `available` and insert `NotificationEvent::RequestAvailable` into `outbox_events`.
     - **TV/Anime:** For each row in `media_request_seasons`, check aired episodes for `(version_target_id, season_number)`:
       - All aired episodes have files → season `available`
       - Some aired episodes have files → season `partially_available`
       - Parent request becomes `available` when all requested seasons are `available`, or `partially_available` when at least one episode has landed. Emit `RequestAvailable` when transitioning to `available` (or first `partially_available` if configured).

### 5.2 `WatchlistService`

- **`list_watchlist(user_id, page)`** *(ReadDb)*:
  - Reads `user_watchlist_items` for `user_id` ordered by `added_at DESC`, deduplicating `(media_type, tmdb_id)` when an item exists in both `local` and `plex` (combining `sources: ["local", "plex"]`).
  - Cross-references `media_external_ids` + `version_targets` + `media_requests` to attach `in_library`, `media_item_id`, `available_profile_ids`, and `request_status`.
- **`add_local(user_id, input)` / `remove_local(user_id, media_type, tmdb_id)`**:
  - Upserts or deletes `source = 'local'` row in `user_watchlist_items` and broadcasts `watchlist.updated` SSE event to the user.
- **Phase 4 — `sync_plex_watchlist_for_user(user_id)` & `plex_watchlist_sync` scheduled job**:
  - Decrypts `user_identities.access_token_enc` for `provider = 'plex'`.
  - Calls `PlexWatchlistClient::fetch_watchlist` in `marquee-integrations` (paginated `GET https://discover.provider.plex.tv/library/sections/watchlist/all`).
  - Upserts `source = 'plex'` items and prunes items removed from Plex (without touching `source = 'local'` bookmarks).
  - If the user has `plex_auto_request_movies` / `plex_auto_request_tv` enabled + `requests.create` permission + a default granted profile, calls `RequestService::create_request` with `source = 'plex_watchlist'` for newly discovered items not already in library or requested.
  - On HTTP `401` from Plex, marks token stale (surfaces a subtle "Reconnect Plex" banner in Profile) instead of failing the global job.

---

## 6. REST API & SSE Contract (`marquee-server`)

All `/api/v1/*` routes are `utoipa`-annotated and synced to `ui/src/api/schema.d.ts`.

### 6.1 Request Endpoints
- `GET /api/v1/requests` — Paginated list (`mine=true|false`, `status`, `media_type`, `user_id`). Requires `requests.create` (forced to `mine=true` unless caller has `requests.manage`).
- `GET /api/v1/requests/summary` — Counts (`pending`, `processing`, `available`, `my_pending`, `my_total`) for sidebar badges & dashboard.
- `GET /api/v1/requests/quota` — Current user's live movie/TV quota usage, limits, remaining slots, and `resets_at`.
- `GET /api/v1/requests/options?media_type=movie|series|anime&tmdb_id=123` — Granted profiles, existing availability, per-season status, and active requests for the Request Modal.
- `POST /api/v1/requests` — Submit a request (`requests.create`). Returns `201 Created` with the created `MediaRequestView`.
- `POST /api/v1/requests/{id}/approve` — Approve pending request (`requests.manage`), optional `{ quality_profile_id, target_library_id, season_numbers }`.
- `POST /api/v1/requests/{id}/decline` — Decline pending request (`requests.manage`), `{ reason }`.
- `POST /api/v1/requests/{id}/retry` — Retry failed fulfillment (`requests.manage`).
- `DELETE /api/v1/requests/{id}` — Cancel own `pending` request (`requests.create`) or delete any request (`requests.manage`).

### 6.2 Watchlist Endpoints
- `GET /api/v1/watchlist` — Paginated unified Watchlist for current user (`library.view` OR `requests.create`).
- `POST /api/v1/watchlist` — Bookmark `{ media_type, tmdb_id }` (`library.view` OR `requests.create`).
- `DELETE /api/v1/watchlist/{media_type}/{tmdb_id}` — Remove local bookmark (`library.view` OR `requests.create`).
- `POST /api/v1/watchlist/sync` *(Phase 4)* — Trigger immediate Plex Watchlist sync for current user (`202 Accepted` `{ job_id }`).

### 6.3 Admin Configuration Endpoints
- `GET / PUT /api/v1/settings/requests` — Global `requests.settings` (`system.settings`).
- `GET / PUT /api/v1/iam/roles/{id}/request-policy` — Role profile grants + role quota defaults (`system.users`).
- `GET / PUT /api/v1/iam/users/{id}/request-policy` — Per-user profile grant overrides + quota overrides (`system.users`).
- `GET / PUT /api/v1/account/request-preferences` — Current user's Plex Watchlist auto-request toggles (`requests.create`).

### 6.4 Discover Enrichment
- Extend `DiscoverEntryView` ([discover_lookup.rs](file:///home/kevin/projects/marquee-v2/crates/marquee-core/src/read_models/discover_lookup.rs)) with:
  - `in_watchlist: bool`
  - `request_status: Option<RequestStatus>`
  - `available_profile_ids: Vec<QualityProfileId>`
- Add `"watchlist"` to `ALLOWED_DISCOVER_SHELVES` (served from `ReadDb` per authenticated user, bypassed from shared TMDB `discover_cache`).

---

## 7. Frontend Architecture & Requester-Only vs. Operator UI

### 7.1 Capability-Driven UI Mode

Rather than hardcoding role names, derive UI visibility from permissions in `useAuthStore()`:
- `canCreateRequests = hasPermission('requests.create') && canWrite`
- `canManageRequests = hasPermission('requests.manage') && canWrite`
- `isOperator = hasAnyPermission(['library.manage', 'queue.view', 'queue.manage', 'system.settings', 'system.users', 'system.audit', 'requests.manage'])`
- `isRequesterMode = canCreateRequests && !isOperator`

Because the built-in **`Requester`** role has `["library.view", "calendar.view", "requests.create"]`, a Requester **can** search, browse libraries, and open the full Hero Media page (`/media/:id`)—while `isRequesterMode` cleanly hides all operator clutter.

### 7.2 Surface-by-Surface Comparison

| Surface | Operator / Admin UI (Existing + New) | Requester Mode UI (`isRequesterMode`) |
| :--- | :--- | :--- |
| **Sidebar** ([SidebarMainNav.vue](file:///home/kevin/projects/marquee-v2/ui/src/components/shell/SidebarMainNav.vue)) | Dashboard, Search, Physical & Virtual Libraries, Activity (`Queue`, `Wanted`, `Unmatched`, **`Requests`** with pending count badge, `Calendar`, `Collections`, `Discover`), Settings gear | **Home (`/`)**, **Search (`/search`)**, **Discover (`/discover`)**, **Requests (`/requests`)** (My Requests), **Calendar (`/calendar`)**, and **Physical / Virtual Libraries** (to browse what's on the server). **Hidden:** Queue, Wanted, Unmatched, Collections (optional), Admin Settings gear. Bottom user menu keeps Profile & Appearance. |
| **Dashboard (`/`)** ([DashboardView.vue](file:///home/kevin/projects/marquee-v2/ui/src/views/dashboard/DashboardView.vue)) | Keeps all existing operator widgets + adds **`Your Watchlist`** (full-width shelf) and **`Requests`** (half-width pending approvals widget) to [dashboard.ts](file:///home/kevin/projects/marquee-v2/ui/src/stores/dashboard.ts). | Automatically renders a clean **Requester Home** layout (never calls `getWantedMissing`, `getWantedCutoff`, `getQueue`, `getDiskSpace`, or `listSchedules`):<br>1. **Quota & Request Status Strip** (Movie/TV remaining quota + My Pending / Available counts)<br>2. **Your Watchlist** poster shelf<br>3. **My Recent Requests** cards with status pills & decline reasons<br>4. **Trending / Discover** poster shelf<br>5. **Recently Added** poster shelf (links to Hero Media page) |
| **Discover (`/discover`)** ([DiscoverView.vue](file:///home/kevin/projects/marquee-v2/ui/src/views/discover/DiscoverView.vue)) | Adds **`Your Watchlist`** as the top shelf (auto-hidden if empty, toggleable in Customize Shelves) + Bookmark button on every card. | Same **`Your Watchlist`** + TMDB shelves + Bookmark toggle. Clicking a non-library card opens **`RequestMediaModal`** (instead of dead-ending when `!canManage`). Clicking an in-library card opens `/media/:id` (the Hero Media page). |
| **Hero Media Page (`/media/:id`)** ([MediaDetailView.vue](file:///home/kevin/projects/marquee-v2/ui/src/views/media/MediaDetailView.vue)) | Full operator workspace (`MediaHero`, `VersionTargetStrip`, `OwnedFilesLedger`, `SeasonEpisodeAccordion` with search/grab, `MediaActivityHistory`, Edit/Organize/Move/Delete drawers). | **Clean Viewer + Request Hero Page:**<br>• **Shown:** `MediaHero` (poster, backdrop, title, overview, ratings, clear availability badges like *"Available in 1080p"* or *"Seasons 1–2 Available"*), Watchlist bookmark toggle, **"Request 4K Version" / "Request Seasons"** CTA (when user has granted access to an unowned profile or missing seasons), `MediaMetadataRail`, `MediaCreditsStrip`, and a read-only `SeasonEpisodeAccordion` (showing which seasons/episodes are available, with a "Request Season" button on unowned seasons).<br>• **Hidden:** `OwnedFilesLedger` (disk paths/file sizes), `VersionTargetStrip` management controls, `MediaActivityHistory`, `InteractiveReleasePickerModal`, `EditMediaDrawer`, `OrganizeRenameDrawer`, `MoveTargetModal`, `FixMatchModal`, `DeleteMediaModal`, and manual search/grab/monitor toggles. |
| **Requests Page (`/requests`)** *(new)* | Tabs: **Pending Approval** (with one-click Approve + library/profile override, Decline with reason), **All Requests**, **My Requests**. | Shows **My Requests** (filterable by status, cancel own pending requests) + Quota summary header. |
| **Global Search (`GlobalSearch.vue`)** | Local catalog + TMDB + settings shortcuts. | Local catalog (opens Hero Media page) + TMDB results (opens `RequestMediaModal`); hides settings shortcuts. |
| **Account & Settings** | **Settings → Requests** (`/settings/requests`): dedicated, simplified 3-tab request policy console (**General & Defaults**, **Role Policies**, **User Overrides**) + **Settings → IAM** (`/settings/iam`) for low-level RBAC permissions & account management. | **Account → Profile**: view granted profiles & quotas + *(Phase 4)* Link/Unlink Plex account and toggle Plex Watchlist auto-request. |

### 7.5 Dedicated `Settings → Requests` vs. `Settings → IAM`

Keep the **same single RBAC & policy tables** underneath, while separating the admin UI cleanly by workflow:

- **`Settings → Requests` (`/settings/requests`, under `Access & Identity`, permission: `system.settings` or `requests.manage`):**
  - **Tab 1 — General & Defaults:** Enable/disable requests, default Movie/TV rolling-window quotas, TV quota mode (`per series` vs. `per season`), auto-search on approve, requester notes toggle, Plex Watchlist sync interval.
  - **Tab 2 — Role Policies:** Simplified matrix/cards per role (`Requester`, `User`, `Moderator`, custom roles) to pick requestable **Quality Profiles** (e.g., `1080p`, `4K`), toggle per-profile **Auto-Approve**, and set role-level Movie/TV quotas—without exposing low-level system/queue RBAC flags.
  - **Tab 3 — User Overrides:** Focused per-user table showing current role, live quota usage (`3/5 movies`), and quick overrides for extra/denied Quality Profiles (e.g., granting one household member `4K`), auto-approve, custom/unlimited quotas, and Plex Watchlist auto-request eligibility.
- **`Settings → IAM` (`/settings/iam`, permission: `system.users`):**
  - Remains the in-depth identity & RBAC page (user creation, passwords, disabling accounts, custom role creation, and all 13 granular permission checkboxes including the new `Requests` permission group).
  - Includes a compact **"Configure Request Profiles & Quotas →"** deep link to `/settings/requests` inside the user/role editors so the two areas stay seamlessly connected without duplicating UI.

### 7.3 `RequestMediaModal.vue` Design
- **Header:** Poster thumbnail, title, year, media type badge, Watchlist bookmark button.
- **Profile Selector:**
  - Lists only the user's granted profiles for that `media_type` (with badge if auto-approved vs. requires approval, and disabled state if already available/requested for Movies).
  - Auto-selected when only 1 profile is granted.
- **TV/Anime Season Picker:**
  - Quick presets: **All Seasons**, **Latest Season**, **Future Seasons**.
  - Individual season chips (`S01`, `S02`, …; Specials behind a toggle), color-coded for `Available`, `Partially Available`, `Requested`, or selectable.
- **Quota Footer:** Shows remaining quota (e.g., `3 of 5 movie requests remaining · resets in 4d`), optional requester note input, and primary CTA (**Request** or **Request & Auto-Approve**).

### 7.4 Strict Permission Gating on Shared Views (`MediaDetailView`, `MediaHero`, `LibraryView`)

Every view shared between Operators and Requesters must strictly hide (not merely leave clickable) actions the user lacks permissions for, backed by matching server-side RBAC enforcement:

- **`MediaHero.vue`:**
  - Hide `Refresh Metadata`, `Rescan Files`, `Fix Match`, `Organize / Rename`, `Edit`, and the overflow `...` management menu when `!canManage` (`library.manage`).
  - Hide `Delete` when `!canDelete` (`library.delete`).
  - Show `Watchlist` bookmark toggle (when `library.view` or `requests.create`) and `Request Version / Seasons` CTA (when `canCreateRequests` and at least one granted profile or TV season is unowned/unrequested).
- **`MediaDetailView.vue` & `SeasonEpisodeAccordion.vue`:**
  - Hide `OwnedFilesLedger` (disk paths, file sizes, codecs), `VersionTargetStrip` management controls (Add/Move/Remove target, toggle monitored, change quality profile), `MediaActivityHistory`, and all operator drawers/modals (`EditMediaDrawer`, `OrganizeRenameDrawer`, `MoveTargetModal`, `FixMatchModal`, `MediaManualImportModal`, `InteractiveReleasePickerModal`, `DeleteMediaModal`) when `!canManage`.
  - In `SeasonEpisodeAccordion.vue`, hide episode/season monitor toggles, manual/interactive search buttons, and grab controls when `!canManage` / `!canGrab`; show clean availability badges and a `Request Season` action on unowned seasons when `canCreateRequests`.
- **`LibraryView.vue`:**
  - Hide `Add Media`, `Scan Library`, `Mass Edit` / multi-select checkboxes, bulk search, and quick-inspector management mutations when `!canManage` / `!canGrab`.
  - Keep read-only browsing, search/genre/year filters, view-mode switching, and clicking any card to open its Hero Media Page (`/media/:id`).

---

## 8. Phased Implementation Plan

### Phase 1 — Domain, Database & Core Services
- Add request/watchlist IDs, enums, permissions (`requests.*`), and profile-grant/quota resolution logic in `marquee-domain` with unit tests.
- Add dual SQLite + PostgreSQL migration and SeaORM entities in `marquee-db` (`media_requests`, `media_request_seasons`, `role_request_profile_grants`, `user_request_profile_grants`, `role_request_quotas`, `user_request_quotas`, `user_watchlist_items`, `user_identities.access_token_enc`).
- Seed the built-in `Requester` role and update `Admin`/`Moderator`/`User` built-in role permissions in `seed.rs`.
- Implement `RequestService` (options, create, approve/decline/cancel/retry, `RoutingService` + `CatalogService` fulfillment, quota accounting, and `ImportService` availability hook) and local `WatchlistService` in `marquee-core`.
- Add integration tests on both SQLite and PostgreSQL.

### Phase 2 — Server API, Notifications & SSE
- Add `NotificationEvent::{RequestPending, RequestApproved, RequestDeclined, RequestAvailable}` in `marquee-integrations` and wire `NotificationService` + `outbox_events`.
- Add `/api/v1/requests/*`, `/api/v1/watchlist/*`, `/api/v1/settings/requests`, and IAM request-policy endpoints in `marquee-server` with full `utoipa` annotations and RBAC middleware.
- Enrich `DiscoverEntryView` and add `"watchlist"` to `discover_shelf`.
- Emit `request.created`, `request.updated`, `watchlist.updated` SSE events and regenerate `ui/src/api/schema.d.ts`.

### Phase 3 — Frontend (Requester Mode, Watchlist Shelves, Requests & Admin Settings)
- Add `ui/src/api/requests.ts` and `ui/src/api/watchlist.ts`.
- Build `RequestMediaModal.vue` (profile selector, TV season picker, quota meter, bookmark toggle).
- Build `RequestsView.vue` (`/requests`) with Pending Approval / All / My Requests tabs.
- Update `DiscoverView.vue`, `DashboardView.vue`, `DashboardMediaShelves.vue`, and `stores/dashboard.ts` with **Your Watchlist** shelf, **Requests** widget, and the clean **Requester Home** layout.
- Update `MediaDetailView.vue` and `SidebarMainNav.vue` for clean **Requester Mode** (full Hero Media Page + read-only season availability + "Request Version / Seasons" CTA, hiding file ledgers/paths/operator drawers).
- Add dedicated **Settings → Requests** (`/settings/requests`) 3-tab view (**General & Defaults**, **Role Policies**, **User Overrides**) and add the `Requests` permission group + deep link inside **Settings → IAM**.
- Verify responsive layouts (`390px` & `768px`) and add Vitest coverage.

### Phase 4 — Plex Watchlist Sync & Auto-Request
- Persist encrypted `X-Plex-Token` on `user_identities` during `ExternalAuthService::plex_poll` and add a **Link / Unlink Plex Account** flow on `ProfileView.vue` (so local/OIDC users can also sync their Plex Watchlist).
- Implement `PlexWatchlistClient` (`discover.provider.plex.tv`) in `marquee-integrations` using `HttpResilience`.
- Implement `WatchlistService::sync_plex_watchlist_for_user` and register the scheduled `plex_watchlist_sync` job in `JobEngine` + `seed.rs`.
- Add per-user Plex Watchlist auto-request toggles in `ProfileView.vue` and manual "Sync Now" button on the Watchlist shelf.
