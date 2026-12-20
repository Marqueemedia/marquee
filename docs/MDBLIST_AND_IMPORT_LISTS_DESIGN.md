# Marquee v2.0 — MDBList Integration & Generic Import Lists Design

> **Status:** Design Proposal  
> **Scope:** MDBList API Client, Generic Import Lists Engine, Custom Discover Shelves, Aggregated Multi-Source Ratings, and Per-User MDBList Watchlist Sync  
> **Target Crate DAG:** `marquee-domain` → `marquee-db` / `marquee-integrations` → `marquee-core` → `marquee-server` → `ui/`

---

## 1. Goals & Architectural Summary

This document specifies how to add **MDBList** integration to Marquee v2 while introducing a **provider-agnostic Import Lists engine** so future list sources (TMDb Lists, Trakt, Letterboxd, Custom JSON, IMDb Lists) can plug in without schema or service rewrites.

### Key Capabilities
1. **MDBList API Client & Settings:** Instance-wide API key (encrypted via ChaCha20-Poly1305) with connection testing, quota introspection (`GET /user`), and `HttpResilience` rate limiting.
2. **Generic Import Lists Engine:** Scheduled & manual syncing of external lists into libraries (or into `media_requests`), honoring `import_exclusions`, library routing rules, quality profiles, tags, and per-run safety caps.
3. **Custom Discover Shelves:** Any configured Import List (including browse-only lists with auto-add disabled) can be surfaced as a shelf on `DiscoverView.vue`, served strictly from `ReadDb` with zero live HTTP calls on `GET`.
4. **Aggregated Multi-Source Ratings:** Enrich catalog items with Rotten Tomatoes (Tomatometer & Audience), Metacritic, Letterboxd, Trakt, and MyAnimeList ratings alongside existing TMDb and IMDb scores, protected by strict TTL caching and a daily quota budget guard.
5. **Per-User MDBList Watchlist Sync:** Optional per-user MDBList API key stored encrypted in `user_identities`, syncing personal MDBList watchlists into `user_watchlist_items` with optional auto-request (mirroring `plex_sync.rs`).

### Hybrid API Key Ownership Model
Because MDBList uses a single personal API key per account (no OAuth 2.0) that simultaneously identifies the user and accounts against their daily quota (1,000 req/day Free; 10,000+ Supporter):

| Tier | Storage | Who Configures | Powers |
| :--- | :--- | :--- | :--- |
| **Instance Key** | `CONFIG_KEY_METADATA_SECRETS` (`mdblist_api_key`, ChaCha20-Poly1305) | Admin (`system.settings`) | Aggregated ratings, public & admin-owned Import Lists (`/lists/user`, `/lists/top`), global Discover shelves |
| **Per-List Override Key** *(optional)* | `import_lists.secret_enc` (ChaCha20-Poly1305, AAD-bound to `import_list_id`) | Admin (`system.settings` / `library.manage`) | Pulling a private list owned by a different MDBList account (or credentials for future providers like Trakt) |
| **Per-User Key** *(optional)* | `user_identities` (`provider = 'mdblist'`, `access_token_enc` AAD-bound to `user_id`) | Any authenticated user in `Account` | Personal MDBList Watchlist sync (`/watchlist/items`) + optional auto-request |

### Hard Invariants Preserved
- **100% `rustls`:** `MdbListClient` uses `HttpClientFactory` exclusively.
- **Dual SQLite + PostgreSQL:** Every new table, index, `CHECK` constraint, and `OnConflict` upsert works identically on both engines. Widening existing `CHECK` constraints (`user_watchlist_items.source`, `media_requests.source`) uses `sqlite_rebuild` on SQLite and `ALTER TABLE` on PostgreSQL.
- **Compile-Time `ReadDb` / `WriteDb` Separation:** All `GET` routes (including Discover custom shelves and media ratings) read exclusively from `ReadDb`. All remote HTTP syncs run in `JobEngine` jobs and never hold write transactions across network calls.
- **Zero `OnceLock`:** Rate-limit buckets, quota counters, and caches live in instance-owned `AppRuntime` (`HttpResilience` + `http_metadata_cache` + DB tables).
- **No Plaintext Secret Leakage:** API keys are passed via URL/header inside `marquee-integrations`, never logged, and scrubbed by `redact_urls_in_text`. Changing `mdblist_base_url` origin requires re-supplying or explicitly clearing `mdblist_api_key` (matching TMDb/TVDB origin-change protection in `settings/metadata.rs`).

---

## 2. Domain Types (`marquee-domain`)

### 2.1 New Enums (`crates/marquee-domain/src/enums.rs`)
- **`ImportListProviderType`:**
  - `mdblist` (Phase 2)
  - *(Reserved for future providers: `tmdb_list`, `trakt`, `letterboxd`, `custom_json`)*
- **`ImportListAction`:** What happens to newly discovered items during a list sync:
  - `browse_only` — Cache items for Discover shelves only; never add to libraries or create requests.
  - `add_to_library` — Resolve target library (explicit or via Library Routing Rules), create `media_item` + `version_target` (monitored/unmonitored per list config), and optionally trigger search.
  - `create_request` — Create a `media_request` (`source = 'import_list'`) attributed to a configured owner user, flowing through the standard approval/fulfillment pipeline.
- **`ImportListMediaFilter`:** `all` | `movie` | `series` | `anime`
- **`RatingSource`:**
  - `rotten_tomatoes_critics` (`rt_critics`, 0–100)
  - `rotten_tomatoes_audience` (`rt_audience`, 0–100)
  - `metacritic` (`metacritic`, 0–100)
  - `letterboxd` (`letterboxd`, 0–5 or normalized 0–100)
  - `trakt` (`trakt`, 0–100)
  - `mal` (`mal`, 0–10)
  - `rogerebert` (`rogerebert`, 0–4)
  - `mdblist` (`mdblist`, 0–100 aggregate score)

### 2.2 Extensions to Existing Enums
- **`WatchlistSource`:** Add `MdbList` (`"mdblist"`) alongside `Local` (`"local"`) and `Plex` (`"plex"`).
- **`RequestSource`:** Add `MdbListWatchlist` (`"mdblist_watchlist"`) and `ImportList` (`"import_list"`) alongside `Manual` (`"manual"`) and `PlexWatchlist` (`"plex_watchlist"`).
- **Typed IDs (`crates/marquee-domain/src/ids.rs`):** Add `ImportListId(pub i64)`.

### 2.3 Permissions (`crates/marquee-domain/src/permissions.rs`)
No new canonical permissions are required—existing permissions cover every surface cleanly:
- Managing MDBList instance settings & ratings sync: `system.settings`
- Managing Import Lists & triggering list syncs: `library.manage` (or `system.settings` for global settings)
- Viewing custom Discover shelves & ratings: `library.view` (or any authenticated user on Discover, matching existing `/discover/shelves`)
- Managing own MDBList Watchlist link & sync: any authenticated user (self-scoped, matching `/account/plex/*`)

---

## 3. Database Schema & Migration (`marquee-db`)

New migration: `m20261229_000016_import_lists_and_mdblist.rs` (registered in `crates/marquee-db/src/migration/mod.rs`).

### 3.1 `import_lists`
Stores provider-agnostic list subscriptions.

| Column | Type | Constraints / Notes |
| :--- | :--- | :--- |
| `id` | `BIGINT` PK | Auto-increment |
| `name` | `TEXT` | `NOT NULL`, user-facing label (also used as Discover shelf title) |
| `provider` | `TEXT` | `NOT NULL`, `CHECK (provider IN ('mdblist'))` |
| `enabled` | `BOOLEAN` | `NOT NULL DEFAULT true` |
| `action` | `TEXT` | `NOT NULL`, `CHECK (action IN ('browse_only', 'add_to_library', 'create_request'))` |
| `media_filter` | `TEXT` | `NOT NULL DEFAULT 'all'`, `CHECK (media_filter IN ('all', 'movie', 'series', 'anime'))` |
| `config_json` | `TEXT` | `NOT NULL`, provider-specific JSON (for MDBList: `{ "list_id": 12345, "username": "...", "slug": "...", "url": "...", "sort": "rank", "order": "asc", "limit": 200 }`) |
| `secret_enc` | `TEXT` | `NULL`, optional ChaCha20-Poly1305 encrypted override credentials (AAD: `import_list:<id>:secret`) |
| `show_on_discover` | `BOOLEAN` | `NOT NULL DEFAULT false` |
| `discover_sort_order` | `INTEGER` | `NOT NULL DEFAULT 100` |
| `target_library_id` | `BIGINT` | `NULL` FK → `libraries(id)` `ON DELETE SET NULL` (`NULL` = use Library Routing Rules) |
| `quality_profile_id` | `BIGINT` | `NULL` FK → `quality_profiles(id)` `ON DELETE SET NULL` |
| `root_folder_id` | `BIGINT` | `NULL` FK → `root_folders(id)` `ON DELETE SET NULL` |
| `monitored` | `BOOLEAN` | `NOT NULL DEFAULT true` |
| `search_on_add` | `BOOLEAN` | `NOT NULL DEFAULT false` |
| `min_rating` | `DOUBLE` | `NULL`, optional filter (0–100 normalized score or provider rating floor) |
| `min_year` | `INTEGER` | `NULL`, optional year floor |
| `max_items_per_sync` | `INTEGER` | `NOT NULL DEFAULT 50`, `CHECK (max_items_per_sync >= 1 AND max_items_per_sync <= 500)` — safety cap against runaway dynamic lists |
| `sync_interval_minutes` | `INTEGER` | `NOT NULL DEFAULT 720`, `CHECK (sync_interval_minutes >= 60)` (default 12h) |
| `request_user_id` | `TEXT` | `NULL` FK → `users(id)` `ON DELETE SET NULL` (used when `action = 'create_request'`) |
| `last_synced_at` | `TIMESTAMPTZ` | `NULL` |
| `last_sync_status` | `TEXT` | `NULL`, `CHECK (last_sync_status IS NULL OR last_sync_status IN ('ok', 'partial', 'error'))` |
| `last_sync_error` | `TEXT` | `NULL` |
| `last_item_count` | `INTEGER` | `NOT NULL DEFAULT 0` |
| `created_at` | `TIMESTAMPTZ` | `NOT NULL` |
| `updated_at` | `TIMESTAMPTZ` | `NOT NULL` |

### 3.2 `import_list_tags`
Join table attaching first-class tags to media added by an Import List (mirrors `library_default_tags`).
- `import_list_id` (`BIGINT` FK → `import_lists(id)` `ON DELETE CASCADE`)
- `tag_id` (`BIGINT` FK → `tags(id)` `ON DELETE CASCADE`)
- Primary key: `(import_list_id, tag_id)`

### 3.3 `import_list_items`
Cached snapshot of the latest synced items for each Import List. Powers:
- Zero-network `ReadDb` Discover shelves (`shelf = "list:<id>"`)
- Diffing / deduplication across sync runs without re-querying TMDb for unchanged rows

| Column | Type | Constraints / Notes |
| :--- | :--- | :--- |
| `id` | `BIGINT` PK | Auto-increment |
| `import_list_id` | `BIGINT` | `NOT NULL` FK → `import_lists(id)` `ON DELETE CASCADE` |
| `rank` | `INTEGER` | `NOT NULL` (list ordering position) |
| `media_type` | `TEXT` | `NOT NULL`, `CHECK (media_type IN ('movie', 'series', 'anime'))` |
| `tmdb_id` | `INTEGER` | `NOT NULL` |
| `imdb_id` | `TEXT` | `NULL` |
| `tvdb_id` | `INTEGER` | `NULL` |
| `title` | `TEXT` | `NOT NULL` |
| `year` | `INTEGER` | `NULL` |
| `poster_url` | `TEXT` | `NULL` |
| `overview` | `TEXT` | `NULL` |
| `vote_average` | `DOUBLE` | `NULL` |
| `synced_at` | `TIMESTAMPTZ` | `NOT NULL` |

- **Unique index:** `uq_import_list_items_list_media` on `(import_list_id, media_type, tmdb_id)`
- **Read index:** `idx_import_list_items_list_rank` on `(import_list_id, rank)`

### 3.4 `media_ratings`
Normalized child table for multi-source ratings (keeps `media_items` lean and extensible without repeated `ALTER TABLE` migrations for each new rating provider). Existing `media_items.tmdb_rating` / `imdb_rating` remain untouched for backwards compatibility and fast browse sorting.

| Column | Type | Constraints / Notes |
| :--- | :--- | :--- |
| `id` | `BIGINT` PK | Auto-increment |
| `media_item_id` | `BIGINT` | `NOT NULL` FK → `media_items(id)` `ON DELETE CASCADE` |
| `source` | `TEXT` | `NOT NULL`, `CHECK (source IN ('rt_critics', 'rt_audience', 'metacritic', 'letterboxd', 'trakt', 'mal', 'rogerebert', 'mdblist'))` |
| `score` | `DOUBLE` | `NOT NULL` (raw provider scale, e.g. `88.0` for RT, `4.1` for Letterboxd) |
| `normalized_score` | `INTEGER` | `NOT NULL`, `CHECK (normalized_score >= 0 AND normalized_score <= 100)` (unified 0–100 scale for sorting/filtering) |
| `votes` | `INTEGER` | `NULL`, `CHECK (votes IS NULL OR votes >= 0)` |
| `url` | `TEXT` | `NULL` (optional deep link if returned) |
| `fetched_at` | `TIMESTAMPTZ` | `NOT NULL` |

- **Unique index:** `uq_media_ratings_item_source` on `(media_item_id, source)`
- **Index:** `idx_media_ratings_fetched_at` on `(fetched_at)` (for finding stale/unrated items during trickle sync)

### 3.5 Widening Existing `CHECK` Constraints (SQLite + PostgreSQL Parity)
- `user_watchlist_items.source`: widen from `('local', 'plex')` → `('local', 'plex', 'mdblist')`
- `media_requests.source`: widen from `('manual', 'plex_watchlist')` → `('manual', 'plex_watchlist', 'mdblist_watchlist', 'import_list')`
- On **SQLite**, perform table rebuild via `crates/marquee-db/src/migration/sqlite_rebuild.rs` preserving all rows, indexes, and foreign keys.
- On **PostgreSQL**, drop and re-add the `CHECK` constraints cleanly in-place.
- `user_identities` already has `provider`, `provider_subject`, `metadata_json`, `access_token_enc`, `token_updated_at` with no restrictive `CHECK` on `provider` — `"mdblist"` works directly.

---

## 4. Integrations Layer (`marquee-integrations`)

### 4.1 `MdbListClient` (`crates/marquee-integrations/src/metadata/mdblist.rs`)
- **Base URL:** `DEFAULT_MDBLIST_BASE_URL = "https://api.mdblist.com"` (overridable for wiremock tests; validated via `reject_cloud_metadata_url`).
- **Rate Limiting:** Add `"mdblist" => 1` to `metadata_provider_rps()` in `crates/marquee-integrations/src/metadata/mod.rs` (safe for Free tier; respects `429` + `Retry-After` via `HttpResilience`).
- **Auth:** Passes `apikey` query parameter (redacted by `redact_urls_in_text` on any error path).
- **Methods:**
  - `get_user_info(&self) -> Result<MdbListUserInfo>` — `GET /user` (returns `user_id`, `username`, `api_requests`, `api_requests_count`, `patron_status` / supporter flag). Used for Test Connection and quota budgeting.
  - `list_user_lists(&self) -> Result<Vec<MdbListSummary>>` — `GET /lists/user` (returns admin's own public + private lists for the UI picker).
  - `list_top_lists(&self) -> Result<Vec<MdbListSummary>>` — `GET /lists/top` (popular community lists for discovery/picker).
  - `fetch_list_items(&self, target: &MdbListTarget, limit: u32, offset: u32) -> Result<MdbListItemsPage>` — supports fetching by `list_id` (`GET /lists/{id}/items`) or `username/slug` (`GET /lists/{username}/{slug}/items`) with `unified=true` (merges movies & shows in ranked order).
  - `get_media_info(&self, media_type: MediaType, tmdb_id: i32) -> Result<Option<MdbListMediaInfo>>` — `GET /tmdb/{movie|show}/{tmdb_id}` returning normalized ratings array (`source`, `value`, `score`, `votes`).
  - `get_watchlist_items(&self, limit: u32, offset: u32) -> Result<MdbListItemsPage>` — `GET /watchlist/items?unified=1`.

### 4.2 Generic `ImportListProvider` Trait (`crates/marquee-integrations/src/lists/mod.rs`)
```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalListItem {
    pub rank: i32,
    pub media_type: MediaType,
    pub tmdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub tvdb_id: Option<i32>,
    pub title: String,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
    pub overview: Option<String>,
    pub score: Option<f64>, // 0-100 normalized if available
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalListSummary {
    pub external_id: String,
    pub name: String,
    pub description: Option<String>,
    pub item_count: Option<i32>,
    pub media_type: Option<String>, // "movie", "show", "mixed"
    pub is_private: bool,
    pub url: Option<String>,
}

#[async_trait]
pub trait ImportListProvider: Send + Sync {
    fn provider_type(&self) -> ImportListProviderType;
    async fn fetch_items(&self, max_items: usize) -> Result<Vec<ExternalListItem>>;
    async fn test_connection(&self) -> Result<()>;
}
```
`MdbListImportListProvider` implements `ImportListProvider` wrapping `MdbListClient` + parsed `MdbListListConfig`. Future providers (`TmdbListProvider`, `TraktListProvider`, `CustomJsonListProvider`) implement the exact same trait.

---

## 5. Core Services & Background Jobs (`marquee-core`)

### 5.1 Metadata Settings & Quota Budgeting (`crates/marquee-core/src/settings/metadata.rs`)
Extend `MetadataSettings` and `MetadataSecrets`:
- `MetadataSettings`:
  - `mdblist_base_url: String` (default empty → `https://api.mdblist.com`)
  - `mdblist_ratings_sync_enabled: bool` (default `false`)
  - `mdblist_daily_request_budget: i32` (default `500`, clamped `50..=50_000`) — soft daily cap for background ratings enrichment so free-tier keys (1,000/day) always retain headroom for Import Lists & interactive tests.
  - `mdblist_ratings_ttl_days: i32` (default `14`, clamped `1..=90`)
- `MetadataSecrets`:
  - `mdblist_api_key: Option<String>` (encrypted in `CONFIG_KEY_METADATA_SECRETS`, zeroized on drop)
- `MetadataSettingsView`:
  - `has_mdblist_api_key: bool`
- Add `SettingsService::test_mdblist_connection()` calling `GET /user` and returning `{ ok, latency_ms, username, is_supporter, daily_limit, requests_used_today }`.

### 5.2 `ImportListService` (`crates/marquee-core/src/import_lists/`)
New service owned by `AppRuntime`:
- **CRUD & Exclusions:**
  - `list()`, `get(id)`, `create(input)`, `update(id, input)`, `delete(id)`
  - `test_list(id_or_draft)` — validates provider config & fetches a small preview sample (e.g., first 5 items) without writing to catalog.
  - `browse_provider_lists(provider, scope: "user" | "top")` — lets the UI present a one-click picker of the admin's MDBList lists or top community lists.
  - Exclusions management (exposing the existing `import_exclusions` table): `list_exclusions()`, `add_exclusion()`, `delete_exclusion()`.
- **Sync Execution (`sync_list(id, cancel_token)` / `sync_due_lists(cancel_token)`):**
  1. Load `import_list` config & decrypt optional override secret (falling back to instance key).
  2. **Outside any DB write tx:** Fetch items via `ImportListProvider::fetch_items(...)`. Resolve missing `tmdb_id` (if only `imdb_id` is returned) via `media_external_ids` first, then `TmdbClient::find_by_external_id` (capped).
  3. **Write tx 1:** Replace `import_list_items` snapshot for `import_list_id` (so Discover shelves immediately reflect the latest list).
  4. If `action == BrowseOnly`, update `last_synced_at` / `last_sync_status = 'ok'` and return.
  5. Filter candidates:
     - Apply `media_filter`, `min_year`, `min_rating`.
     - Exclude anything in `import_exclusions` (`(media_type, tmdb_id)`).
     - Exclude anything already in `media_external_ids` (already in catalog) — or for `create_request`, already having an active `media_request`.
     - Enforce `max_items_per_sync` cap (and check `cancel_token.is_cancelled()` between items).
  6. For each remaining candidate:
     - If `action == AddToLibrary`: resolve library (explicit `target_library_id` or `RoutingService::evaluate(...)`), call `CatalogService::add_media(...)` with `quality_profile_id`, `root_folder_id`, `monitored`, `tags`, and optionally enqueue search if `search_on_add`.
     - If `action == CreateRequest`: call `RequestService::create_request(...)` with `source = RequestSource::ImportList`.
  7. Update `last_synced_at`, `last_sync_status`, `last_item_count`, emit SSE event `import_list.synced`.

### 5.3 Discover Shelves Integration (`crates/marquee-core/src/read_models/discover_lookup.rs`)
- Add `ReadModelService::list_discover_shelves_catalog()` returning built-in shelves + all enabled `import_lists` where `show_on_discover = true` (ordered by `discover_sort_order`, `name`).
- Extend `discover_shelf_for_user(user_id, shelf, page)`:
  - Recognize `"list:<id>"` prefix.
  - Query `import_list_items` for that `import_list_id` (paginated by `rank`, 20/page) from **`ReadDb` only** — zero live MDBList HTTP calls during Discover browsing.
  - Enrich each entry with local library ownership, `media_item_id`, request status, and watchlist status using the exact same enrichment pipeline as TMDb shelves.

### 5.4 Aggregated Ratings Enrichment (`crates/marquee-core/src/catalog/mdblist_ratings.rs`)
- **Job:** `JOB_MDBLIST_RATINGS_SYNC = "mdblist_ratings_sync"` (scheduled daily via `job_schedules`, plus manual trigger).
- **Quota-Safe Trickle Strategy:**
  1. Skip immediately if `!mdblist_ratings_sync_enabled` or no instance `mdblist_api_key`.
  2. Call `GET /user` once at job start to check real remaining daily quota; compute `effective_budget = min(mdblist_daily_request_budget, remaining_quota.saturating_sub(100))` (always keeping a 100-request safety buffer for Import Lists & interactive actions).
  3. Query `ReadDb` for catalog items (`media_items` with a TMDb ID) ordered by priority:
     - Unrated items first (newest `created_at` first), then
     - Items whose `media_ratings.fetched_at < now - mdblist_ratings_ttl_days` (oldest first),
     - Limited to `effective_budget`.
  4. Loop with `cancel_token` check: fetch `MdbListClient::get_media_info(...)`, upsert normalized ratings into `media_ratings` in short write transactions (never holding a tx across HTTP). Stop gracefully on `429` without failing the whole job (`status = partial`).
- **Read Path:**
  - Include `ratings: Vec<MediaRatingView>` (`source`, `score`, `normalized_score`, `votes`) on Media Detail responses (from `media_ratings` via `ReadDb`).
  - Optionally enrich `DiscoverDetailView` with cached MDBList ratings (stored in `http_metadata_cache` with 14-day TTL; never written during `GET` — if not cached, omit or fetch only when explicitly enabled via background/async path, keeping `GET` strictly `ReadDb`).

### 5.5 Per-User MDBList Watchlist Sync (`crates/marquee-core/src/watchlist/mdblist_sync.rs`)
Mirrors `crates/marquee-core/src/watchlist/plex_sync.rs` almost 1:1:
- **Account Linking:**
  - User enters their personal MDBList API key in `Account → Connected Services`.
  - Backend validates it via `GET /user` (getting `user_id` & `username`), encrypts the key with ChaCha20-Poly1305 (AAD: `user_identity:<user_id>:mdblist`), and upserts `user_identities` (`provider = 'mdblist'`, `provider_subject = mdblist_user_id`, `metadata_json = { "username": "...", "auto_request_enabled": false }`).
- **Job:** `JOB_MDBLIST_WATCHLIST_SYNC = "mdblist_watchlist_sync"` (scheduled every 30–60 minutes, plus manual user-triggered sync).
  - Iterates users with a `user_identities` row where `provider = 'mdblist'` and `access_token_enc IS NOT NULL`.
  - Fetches `GET /watchlist/items?unified=1` (paginated), upserts into `user_watchlist_items` with `source = 'mdblist'`, prunes removed items for `source = 'mdblist'` only (leaving `local` and `plex` rows untouched).
  - If user has auto-request enabled (and holds `requests.create`), creates `media_requests` with `source = RequestSource::MdbListWatchlist`, honoring all existing quota & profile-grant rules.
  - On `401`/`403`, marks `token_stale: true` in `user_identities.metadata_json` (same pattern as Plex) so the UI prompts the user to update their key.

---

## 6. REST API Contract (`marquee-server`, `utoipa` OpenAPI 3.1)

### 6.1 Metadata Settings (existing `/api/v1/settings/metadata`)
- Extend `GET/PUT /api/v1/settings/metadata` with `mdblist_base_url`, `mdblist_ratings_sync_enabled`, `mdblist_daily_request_budget`, `mdblist_ratings_ttl_days`, `has_mdblist_api_key`, and write-only `mdblist_api_key`.
- `POST /api/v1/settings/metadata/test-mdblist` (`system.settings`) → tests key via `/user` and returns tier + daily quota status.
- `POST /api/v1/settings/metadata/sync-mdblist-ratings` (`system.settings`) → enqueues `mdblist_ratings_sync` (`202 Accepted` `{ job_id }`).

### 6.2 Import Lists (`/api/v1/import-lists/*`)
- `GET /api/v1/import-lists` (`library.manage`) — list all configured import lists with sync status.
- `POST /api/v1/import-lists` (`library.manage`) — create import list.
- `GET /api/v1/import-lists/{id}` (`library.manage`) — get single list.
- `PUT /api/v1/import-lists/{id}` (`library.manage`) — update list.
- `DELETE /api/v1/import-lists/{id}` (`library.manage`) — delete list (cascades `import_list_items` & `import_list_tags`).
- `POST /api/v1/import-lists/test` (`library.manage`) — validate draft/saved list config and return preview count + first 5 titles.
- `POST /api/v1/import-lists/{id}/sync` (`library.manage`) — enqueue immediate sync (`202 Accepted` `{ job_id }`).
- `POST /api/v1/import-lists/sync-all` (`library.manage`) — enqueue sync for all enabled lists (`202 Accepted` `{ job_id }`).
- `GET /api/v1/import-lists/providers/mdblist/browse?scope=user|top` (`library.manage`) — list picker for UI (admin's own lists or top public lists).
- `GET /api/v1/import-exclusions` / `POST /api/v1/import-exclusions` / `DELETE /api/v1/import-exclusions/{id}` (`library.manage`) — manage exclusions UI.

### 6.3 Discover Shelves
- `GET /api/v1/discover/shelves/catalog` (authenticated) — returns built-in shelves + enabled `show_on_discover` Import Lists (`id: "list:<id>"`, `label`, `provider`, `last_synced_at`).
- `GET /api/v1/discover/shelves?shelf=list:<id>&page=1` (authenticated) — serves cached items from `import_list_items` (`ReadDb`) with ownership/request/watchlist badges.

### 6.4 Per-User MDBList Account & Watchlist
- `GET /api/v1/account/mdblist` (authenticated) — link status (`linked`, `username`, `token_stale`, `auto_request_enabled`, `last_synced_at`).
- `PUT /api/v1/account/mdblist` (authenticated) — save/test personal API key & toggle `auto_request_enabled`.
- `DELETE /api/v1/account/mdblist` (authenticated) — unlink account and clear encrypted key.
- `POST /api/v1/account/mdblist/sync` (authenticated) — enqueue personal watchlist sync (`202 Accepted` `{ job_id }`).

---

## 7. Frontend UX (`ui/`)

All views maintain Marquee v2's mobile-first invariants (`390px` & `768px`, zero horizontal overflow, `text-base sm:text-sm` on inputs/selects, `dvh`, no hover-only actions) and use regenerated `ui/src/api/schema.d.ts`:

1. **`Settings → Metadata` (`MetadataSettingsView.vue`):**
   - New **MDBList** card: API key input (masked/preserve-on-blank), **Test Connection** button showing account username, Supporter/Free badge, and `used / daily_limit` requests, plus Ratings Enrichment toggle, daily budget slider/input, TTL days, and **Sync Ratings Now** button.
2. **`Settings → Import Lists` (new `ImportListsSettingsView.vue`):**
   - List of configured Import Lists with provider badge, action badge (`Browse Only` / `Add to Library` / `Create Request`), Discover toggle, last sync status/count, and **Sync Now** / Edit / Delete actions.
   - **Add MDBList Modal:** Two tabs — *"Pick from My Lists / Top Lists"* (powered by `/browse`) and *"Paste MDBList URL or Slug"*. Configure Action, Library/Routing, Quality Profile, Tags, `max_items_per_sync`, and `Show on Discover`.
   - **Import Exclusions** tab/drawer to view and remove excluded titles.
3. **`DiscoverView.vue`:**
   - Dynamically loads custom shelves from `/discover/shelves/catalog` and merges them into the Customize Shelves drawer alongside built-in shelves.
4. **`MediaDetailView.vue`:**
   - Displays rating pills for available `media_ratings` (RT Critics, RT Audience, Metacritic, Letterboxd, Trakt) alongside existing TMDb and IMDb scores.
5. **`Account` (`AccountView.vue`):**
   - New **MDBList Watchlist** card right next to Plex Watchlist: paste personal API key, test/link, toggle auto-request (if permitted), and trigger manual sync.

---

## 8. Phased Implementation Plan

| Phase | Deliverables | Verification |
| :--- | :--- | :--- |
| **Phase 1: MDBList Client & Settings** | `MdbListClient` (`marquee-integrations`), `MetadataSettings`/`Secrets` extension, `test-mdblist` endpoint, `MetadataSettingsView.vue` card | Wiremock unit tests (auth, 429 retry, URL redaction, origin-change guard), `cargo test` |
| **Phase 2: Generic Import Lists + MDBList Provider** | Migration `m20261229_000016` (tables + SQLite/PG `CHECK` parity), `ImportListProvider` trait + `MdbListImportListProvider`, `ImportListService`, scheduled job, `/api/v1/import-lists/*` & `/api/v1/import-exclusions/*`, `ImportListsSettingsView.vue` | SQLite + PostgreSQL migration & roundtrip tests, sync dedup/exclusion/cap tests, OpenAPI schema sync + `npm run build` |
| **Phase 3: Custom Discover Shelves** | `/discover/shelves/catalog` + `shelf=list:<id>` `ReadDb` path in `discover_lookup.rs`, dynamic shelves in `DiscoverView.vue` | `ReadDb`-only verification, UI responsive check (`390px`/`768px`) |
| **Phase 4: Aggregated Ratings Enrichment** | `media_ratings` backfill job (`mdblist_ratings_sync`) with daily quota budget guard & TTL, Media Detail response & rating pills UI | Quota-budget & 429 graceful-stop unit tests, Media Detail UI verification |
| **Phase 5: Per-User MDBList Watchlist Sync** | `WatchlistSource::MdbList`, `RequestSource::MdbListWatchlist`, `mdblist_sync.rs`, `/api/v1/account/mdblist/*`, `AccountView.vue` card | Watchlist sync + auto-request + stale-token tests mirroring `plex_sync.rs` |
