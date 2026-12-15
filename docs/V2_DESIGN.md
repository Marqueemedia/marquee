# Marquee v2.0 — Architecture & Schema Blueprint

> **Status:** Authoritative Design Specification (Clean Break from Marquee v1)
> **Scope:** Backend Workspace, Database Schema (SQLite + PostgreSQL), Core Services, Arr v3 Compatibility Bridge, Clean `/api/v1` Contract, and Frontend Rewire Pipeline.

---

## 1. Executive Summary & v1 Diagnosis

Marquee v1 proved the product thesis: replacing the fragmented **Sonarr + Radarr + Prowlarr** stack with a single self-contained Rust binary featuring first-class **Multi-Version Targets**, native **Simple + Advanced Quality Profiles** (TRaSH Guides / Profilarr / SeaDex), **Anime cross-IDs & scene ordering**, **Delay Profiles**, **autonomous queue hygiene**, **community-grade Auth/IAM**, and **Arr v3 compatibility**.

However, because v1 evolved rapidly from a Phase 0 auth/proxy foundation into a full media automation suite, structural friction accumulated in the spine of the application:

| Area | v1 Friction / Structural Seam | v2.0 Solution |
| :--- | :--- | :--- |
| **Route Layer** | `src/routes/libraries.rs` grew to 6,762 lines; `src/routes/arr_v3*.rs` spans 6,770 lines with duplicated business rules and cross-route imports (`native_api.rs` importing from `arr_v3_write.rs`). | 6-crate Cargo workspace with `marquee-core` services as the **single source of truth**. Both `/api/v1` and `/api/v3` are thin DTO adapters. |
| **Primary Keys & Arr IDs** | Random `VARCHAR(36)` UUIDv4 PKs across high-row tables; Arr v3 uses `uuid_to_arr_id()` SHA-256 31-bit hashes (73 call sites) forcing O(N) table scans on lookups and carrying collision risk. | Monotonic **`BIGINT` (`i64`) PKs** everywhere in catalog/library/acquisition tables. String-serialized (`"42"`) in `/api/v1` and raw integer (`42`) in `/api/v3` for O(1) indexed Arr lookups. |
| **Denormalized JSON Blobs** | `tags_json` duplicated across 7 tables + `SETTING_ARR_CUSTOM_TAGS` in `settings` (`mutate_tag_everywhere` missed `delay_profiles` and `release_profiles`); `episode_ids_json`, `aliases_json`, `parts_json`, `genres` prevent SQL joins/indexes. | First-class **`tags` + typed tag join tables**, **`media_aliases`**, **`media_external_ids`**, **`media_file_episodes`**, **`tracked_download_episodes`**, **`collection_parts`**, and **`genres`**. |
| **Referential Integrity** | Missing FKs on ~10 tables (`tracked_downloads`, `pending_delayed_grabs`, `activity_history`, `collections`, `release_profiles`, `indexers.download_client_id`, `version_targets.quality_profile_id`); no unique constraint on external IDs. | Strict FKs (`CASCADE` / `SET NULL` / `RESTRICT`), `UNIQUE(provider, external_id)` on `media_external_ids`, `CHECK` constraints on all enums. |
| **Multi-Episode Files** | `media_files.episode_id` is a single nullable column; multi-episode files (`S01E01-E02.mkv`) cannot cleanly satisfy multiple episodes. | Dedicated **`media_file_episodes`** many-to-many join table. |
| **Read Performance & Lazy Writes** | `GET /dashboard` and `GET /library/browse` load entire tables into Rust and invoke `ensure_cutoff_met_populated()` (mutating the DB during HTTP `GET`). `paginate_vec()` slices full result sets in RAM. | **Maintained rollup columns** on `version_targets` + per-episode `cutoff_met` on `version_target_episodes`, SQL `LIMIT/OFFSET` & keyset pagination, and compile-time **`ReadDb`** separation. |
| **Global Mutable State** | 10+ `OnceLock` statics (6 route-level `moka` caches, `LIBRARY_SCAN_LOCKS`, `INDEXER_RATE_LIMITER`, `HEALTH_ISSUE_COOLDOWNS`, 2 unbounded `REGEX_CACHE` maps); `EventBus::publish()` calls upward into 6 `routes::*` modules. | **Zero mutable globals.** All caches, semaphores, rate limiters, and locks live in instance-owned `AppRuntime`. One-way `DomainEvent` bus. |
| **Tasks, Concurrency & Shutdown** | `TaskRegistry` and `ScanJobStore` live only in memory (lost on restart); no `CancellationToken` drain on `SIGTERM`; single 5-conn SQLite pool risks `SQLITE_BUSY` on deferred read-to-write upgrades. | Persistent **`jobs`** + **`job_schedules`** with crash-safe leases, bounded queue classes, cooperative `SIGTERM` drain, and **SQLite R/W pool split** (`max=1` `BEGIN IMMEDIATE` writer + `max=8` read-only reader). |
| **Inline Side Effects & Grab Races** | `cdh.rs` (2,049 lines) triggers Plex/Jellyfin/Discord/Cross-Seed inline during queue polling; RSS/Sweep/Delay/Manual grabs check active downloads non-atomically. | Pure **`TrackedDownload` state machine**, **`active_download_claims`** DB lock preventing double-grabs, and **`outbox_events`** with folder-debounced media server refreshes. |

---

## 2. Core Architectural Decisions & Hard Invariants

1. **Clean Break Backend + Rewired Existing Vue UI:**
   - Marquee v2.0 is a **clean break** at the database and backend API layers—no v1-to-v2 in-place DB migration and no v1 route/DTO shims.
   - The existing `ui/src/` (~120 files, ~55.7k lines including i18n, themes, responsive layouts, and shadcn-vue components) is **preserved and rewired** against v2's `utoipa` OpenAPI 3.1 spec via `openapi-typescript` (`ui/src/api/schema.d.ts` + typed `ui/src/api/*` clients).
   - Configuration portability is handled via a schema-versioned v2 **Config Backup & Restore bundle** (`settings`, users/roles, libraries/root folders, profiles, indexers, download clients, media servers, notification channels); media catalogs reconcile cleanly via non-destructive disk scan.
2. **Database Engines:** Single-instance **dual SQLite + PostgreSQL** support, tested against both engines in CI from Phase 1. All dialect details are isolated inside `marquee-db`.
3. **`BIGINT` (`i64`) PKs + Typed Newtypes:**
   - Every catalog, library, quality, acquisition, and job entity uses monotonic `BIGINT` PKs wrapped in Rust newtypes (`MediaItemId(i64)`, `VersionTargetId(i64)`, `EpisodeId(i64)`, `LibraryId(i64)`, `TagId(i64)`, `JobId(i64)`, etc.).
   - In `/api/v1/*` JSON, ID newtypes serialize as **strings** (`"42"`) and deserialize from either string or integer—preventing JS `Number.MAX_SAFE_INTEGER` precision bugs and keeping `ui/src/` types seamless.
   - In `/api/v3/*` (Arr shim), the exact same `i64` IDs serialize as raw JSON integers (`42`).
   - Security-sensitive or unguessable identifiers keep opaque random strings (`users.id` UUIDv7, `sessions.id` UUIDv4, `api_keys.key_hash`, `release_tokens`).
4. **First-Class Arr v3 Ecosystem Compatibility:**
   - Preserved in an isolated `marquee-arr-v3` crate calling `marquee-core` services, upgraded with native O(1) integer IDs, persistent `/command/{id}` via `jobs`, and **`ArrScope::Library(LibraryId)`** (`/arr/library/{library_id}/api/v3/*`) so external tools (Seerr/Overseerr, Bazarr, Maintainerr) can bind to individual 1080p/4K libraries without running multiple containers.
5. **v2.0 Scope Discipline:**
   - Perfect the existing core feature set first; defer **User Requests/Issues** (`SPEC.md` §9) and **Import Lists** (`SPEC.md` §10) to v2.1 while keeping clean schema hooks (`version_targets.source_kind`, normalized `role_permissions`).

---

## 3. Workspace Architecture (6-Crate DAG)

```text
                    ┌──────────────────────┐
                    │    marquee-domain    │  Pure types, ID newtypes, enums,
                    │  (no DB/HTTP/tokio)  │  release parser, quality scorer,
                    └──────────┬───────────┘  naming engine, state machines
                               │
              ┌────────────────┴────────────────┐
              ▼                                 ▼
   ┌────────────────────┐           ┌───────────────────────┐
   │     marquee-db     │           │  marquee-integrations │
   │  Squashed migrations│           │  Traits + adapters:   │
   │  SeaORM entities,  │           │  DownloadClient,      │
   │  DbPools (R/W),    │           │  IndexerClient,       │
   │  Repositories,     │           │  MetadataProvider,    │
   │  Rollup engine     │           │  MediaServerClient,   │
   └─────────┬──────────┘           │  NotificationChannel, │
             │                      │  HttpResilience       │
             └───────────┬──────────┘
                         ▼
              ┌────────────────────┐
              │    marquee-core    │  Application Services (single source of truth):
              │  AuthService       │  ConfigStore, LibraryService, CatalogService,
              │  TargetService     │  TagService, QualityService, ScannerService,
              │  ImportService     │  AcquisitionService, IntegrationService,
              │  JobEngine         │  OutboxDispatcher, HealthService
              └────┬──────────┬────┘
                   │          │
                   ▼          ▼
     ┌──────────────────┐  ┌─────────────────────┐
     │  marquee-arr-v3  │  │   marquee-server    │  Thin binary:
     │ Pure DTO bridge  │─▶│   Axum /api/v1,     │  CLI, middleware, SSE,
     │ (/api/v3,        │  │   OpenAPI (utoipa), │  embedded ui/dist/
     │  /radarr,        │  │   wires AppRuntime  │
     │  /sonarr,        │  └─────────────────────┘
     │  /arr/library/*) │
     └──────────────────┘
```

### Crate Responsibilities & Forbidden Dependencies

| Crate | Allowed Internal Deps | Forbidden Dependencies |
| :--- | :--- | :--- |
| `marquee-domain` | None | `sea-orm`, `sqlx`, `axum`, `tokio`, `reqwest` |
| `marquee-db` | `marquee-domain` | `axum`, `reqwest`, `marquee-integrations`, `marquee-core` |
| `marquee-integrations` | `marquee-domain` | `sea-orm`, `sqlx`, `axum`, `marquee-db`, `marquee-core` |
| `marquee-core` | `marquee-domain`, `marquee-db`, `marquee-integrations` | `axum`, `tower`, `utoipa`, `marquee-arr-v3`, `marquee-server` |
| `marquee-arr-v3` | `marquee-domain`, `marquee-core` | `sea-orm`, `sqlx`, `marquee-db` |
| `marquee-server` | All workspace crates | Direct `sea-orm` queries in HTTP handlers (must go via `marquee-core`) |

---

## 4. Complete Database Schema Specification (61 Tables)

### Dual SQLite + PostgreSQL Dialect Conventions
- **Auto-increment `BIGINT` PKs:** `big_integer().auto_increment().primary_key()` (`INTEGER PRIMARY KEY AUTOINCREMENT` on SQLite, `BIGSERIAL PRIMARY KEY` on Postgres).
- **String Enums:** `VARCHAR(32)` + SQL `CHECK (col IN (...))` + SeaORM `DeriveActiveEnum`. Zero Postgres-only `CREATE TYPE` statements.
- **Timestamps:** `TIMESTAMP WITH TIME ZONE` stored strictly in UTC so range predicates (`<`, `>`, `BETWEEN`) use indexes cleanly on both SQLite and Postgres.
- **Partial Unique Indexes:** Simple `WHERE` clauses (`WHERE dedup_key IS NOT NULL AND state IN ('queued', 'running')`), natively supported by both SQLite ≥ 3.8 and Postgres.
- **JSON Columns:** Restricted exclusively to opaque or schema-versioned payload blobs (`media_info_json`, `conditions_json`, `config_json`, `details_json`, `payload_json`, `preferences_json`, `simple_config_json`, `rules_json`). Every queryable or cross-referenced relationship is normalized.

---

### Group A — Identity, RBAC, Sessions & Configuration (10 tables)

1. **`users`**
   - `id CHAR(36) PK` (UUIDv7), `username VARCHAR(128) NOT NULL UNIQUE`, `email VARCHAR(255) UNIQUE`, `password_hash TEXT`, `disabled BOOLEAN NOT NULL DEFAULT false`, `preferences_json TEXT NOT NULL DEFAULT '{}'`, `created_at TIMESTAMPTZ NOT NULL`, `updated_at TIMESTAMPTZ NOT NULL`
2. **`roles`**
   - `id BIGINT PK`, `name VARCHAR(64) NOT NULL UNIQUE`, `description TEXT NOT NULL DEFAULT ''`, `is_system BOOLEAN NOT NULL DEFAULT false`, `created_at TIMESTAMPTZ NOT NULL`, `updated_at TIMESTAMPTZ NOT NULL`
3. **`role_permissions`**
   - `role_id BIGINT NOT NULL FK → roles(id) ON DELETE CASCADE`, `permission VARCHAR(64) NOT NULL`, `PRIMARY KEY (role_id, permission)`
4. **`user_roles`**
   - `user_id CHAR(36) NOT NULL FK → users(id) ON DELETE CASCADE`, `role_id BIGINT NOT NULL FK → roles(id) ON DELETE CASCADE`, `source VARCHAR(32) NOT NULL DEFAULT 'local'`, `PRIMARY KEY (user_id, role_id, source)`
   - Indexes: `(role_id)`
5. **`user_permission_overrides`**
   - `user_id CHAR(36) NOT NULL FK → users(id) ON DELETE CASCADE`, `permission VARCHAR(64) NOT NULL`, `effect VARCHAR(16) NOT NULL CHECK (effect IN ('grant', 'deny'))`, `PRIMARY KEY (user_id, permission)`
6. **`user_identities`**
   - `id BIGINT PK`, `user_id CHAR(36) NOT NULL FK → users(id) ON DELETE CASCADE`, `provider VARCHAR(32) NOT NULL`, `provider_subject VARCHAR(255) NOT NULL`, `metadata_json TEXT`, `created_at TIMESTAMPTZ NOT NULL`, `updated_at TIMESTAMPTZ NOT NULL`
   - Constraints & Indexes: `UNIQUE (provider, provider_subject)`, `INDEX (user_id)`
7. **`sessions`**
   - `id CHAR(36) PK` (UUIDv4), `user_id CHAR(36) NOT NULL FK → users(id) ON DELETE CASCADE`, `token_hash VARCHAR(64) NOT NULL UNIQUE`, `user_agent TEXT`, `ip_address VARCHAR(64)`, `expires_at TIMESTAMPTZ NOT NULL`, `created_at TIMESTAMPTZ NOT NULL`
   - Indexes: `(user_id)`, `(expires_at)`
8. **`api_keys`**
   - `id BIGINT PK`, `user_id CHAR(36) NOT NULL FK → users(id) ON DELETE CASCADE`, `name VARCHAR(128) NOT NULL`, `key_prefix VARCHAR(16) NOT NULL`, `key_hash VARCHAR(64) NOT NULL UNIQUE`, `scopes_json TEXT`, `last_used_at TIMESTAMPTZ`, `created_at TIMESTAMPTZ NOT NULL`
   - Indexes: `(user_id)`
9. **`settings`**
   - `key VARCHAR(128) PK`, `schema_version INT NOT NULL DEFAULT 1`, `value_text TEXT NOT NULL`, `encrypted BOOLEAN NOT NULL DEFAULT false`, `updated_at TIMESTAMPTZ NOT NULL`
10. **`audit_logs`**
    - `id BIGINT PK`, `user_id CHAR(36) FK → users(id) ON DELETE SET NULL`, `event_type VARCHAR(64) NOT NULL`, `provider VARCHAR(32)`, `ip_address VARCHAR(64)`, `user_agent TEXT`, `details_json TEXT`, `created_at TIMESTAMPTZ NOT NULL`
    - Indexes: `(created_at DESC)`, `(user_id, created_at DESC)`, `(event_type, created_at DESC)`

---

### Group B — Canonical Media Catalog (12 tables)

11. **`collections`**
    - `id BIGINT PK`, `tmdb_id INT NOT NULL UNIQUE`, `title VARCHAR(255) NOT NULL`, `overview TEXT`, `poster_url TEXT`, `backdrop_url TEXT`, `monitored BOOLEAN NOT NULL DEFAULT false`, `library_id BIGINT FK → libraries(id) ON DELETE SET NULL`, `root_folder_id BIGINT FK → root_folders(id) ON DELETE SET NULL`, `quality_profile_id BIGINT FK → quality_profiles(id) ON DELETE SET NULL`, `minimum_availability VARCHAR(32) NOT NULL DEFAULT 'released' CHECK (minimum_availability IN ('announced', 'in_cinemas', 'released'))`, `search_on_add BOOLEAN NOT NULL DEFAULT false`, `last_synced_at TIMESTAMPTZ`, `created_at TIMESTAMPTZ NOT NULL`, `updated_at TIMESTAMPTZ NOT NULL`
12. **`collection_parts`**
    - `collection_id BIGINT NOT NULL FK → collections(id) ON DELETE CASCADE`, `tmdb_movie_id INT NOT NULL`, `title VARCHAR(255) NOT NULL`, `year INT`, `poster_url TEXT`, `release_date VARCHAR(32)`, `media_item_id BIGINT FK → media_items(id) ON DELETE SET NULL`, `PRIMARY KEY (collection_id, tmdb_movie_id)`
    - Indexes: `(media_item_id)`
13. **`media_items`** *(pure catalog identity — no user/library settings)*
    - `id BIGINT PK`, `media_type VARCHAR(16) NOT NULL CHECK (media_type IN ('movie', 'series', 'anime'))`, `title VARCHAR(255) NOT NULL`, `sort_title VARCHAR(255) NOT NULL`, `year INT`, `overview TEXT`, `status VARCHAR(32) NOT NULL DEFAULT 'unknown'`, `poster_url TEXT`, `backdrop_url TEXT`, `runtime_mins INT`, `content_rating VARCHAR(32)`, `original_language VARCHAR(32)`, `collection_id BIGINT FK → collections(id) ON DELETE SET NULL`, `last_metadata_sync_at TIMESTAMPTZ`, `created_at TIMESTAMPTZ NOT NULL`, `updated_at TIMESTAMPTZ NOT NULL`
    - Indexes: `(media_type, sort_title)`, `(sort_title)`, `(year)`, `(collection_id)`, `(created_at DESC)`
14. **`movie_details`**
    - `media_item_id BIGINT PK FK → media_items(id) ON DELETE CASCADE`, `in_cinemas_date VARCHAR(32)`, `digital_release_date VARCHAR(32)`, `physical_release_date VARCHAR(32)`
    - Indexes: `(in_cinemas_date)`, `(digital_release_date)`, `(physical_release_date)`
15. **`series_details`**
    - `media_item_id BIGINT PK FK → media_items(id) ON DELETE CASCADE`, `series_type VARCHAR(16) NOT NULL DEFAULT 'standard' CHECK (series_type IN ('standard', 'daily', 'anime'))`, `broadcast_type VARCHAR(32)`, `network_name VARCHAR(128)`, `episode_ordering VARCHAR(32) NOT NULL DEFAULT 'tmdb_aired' CHECK (episode_ordering IN ('tmdb_aired', 'tmdb_episode_group', 'absolute', 'tvdb_aired'))`, `tmdb_episode_group_id VARCHAR(64)`
16. **`media_external_ids`**
    - `id BIGINT PK`, `media_item_id BIGINT NOT NULL FK → media_items(id) ON DELETE CASCADE`, `provider VARCHAR(32) NOT NULL CHECK (provider IN ('tmdb_movie', 'tmdb_tv', 'tvdb', 'imdb', 'tvmaze', 'anilist', 'anidb', 'mal'))`, `external_id VARCHAR(64) NOT NULL`
    - Constraints & Indexes: `UNIQUE (provider, external_id)`, `UNIQUE (media_item_id, provider)`, `INDEX (media_item_id)`
17. **`media_aliases`**
    - `id BIGINT PK`, `media_item_id BIGINT NOT NULL FK → media_items(id) ON DELETE CASCADE`, `alias VARCHAR(255) NOT NULL`, `normalized_alias VARCHAR(255) NOT NULL`, `language VARCHAR(32)`, `source VARCHAR(32) NOT NULL DEFAULT 'metadata'`
    - Indexes: `(normalized_alias)`, `(media_item_id)`
18. **`genres`**
    - `id BIGINT PK`, `name VARCHAR(64) NOT NULL UNIQUE`
19. **`media_item_genres`**
    - `media_item_id BIGINT NOT NULL FK → media_items(id) ON DELETE CASCADE`, `genre_id BIGINT NOT NULL FK → genres(id) ON DELETE CASCADE`, `PRIMARY KEY (media_item_id, genre_id)`
    - Indexes: `(genre_id, media_item_id)`
20. **`seasons`**
    - `id BIGINT PK`, `media_item_id BIGINT NOT NULL FK → media_items(id) ON DELETE CASCADE`, `season_number INT NOT NULL`, `name VARCHAR(255)`, `overview TEXT`, `poster_url TEXT`, `air_date VARCHAR(32)`
    - Constraints: `UNIQUE (media_item_id, season_number)`
21. **`episodes`**
    - `id BIGINT PK`, `media_item_id BIGINT NOT NULL FK → media_items(id) ON DELETE CASCADE`, `season_id BIGINT NOT NULL FK → seasons(id) ON DELETE CASCADE`, `season_number INT NOT NULL`, `episode_number INT NOT NULL`, `absolute_number INT`, `scene_season_number INT`, `scene_episode_number INT`, `scene_absolute_number INT`, `title VARCHAR(255)`, `overview TEXT`, `air_date VARCHAR(32)`, `air_timestamp TIMESTAMPTZ`, `runtime_mins INT`
    - Constraints & Indexes: `UNIQUE (media_item_id, season_number, episode_number)`, `INDEX (season_id)`, `INDEX (air_date)`, `INDEX (air_timestamp)`, `INDEX (media_item_id, absolute_number)`
22. **`anime_id_mappings`**
    - `id BIGINT PK`, `anilist_id INT`, `anidb_id INT`, `mal_id INT`, `tmdb_id INT`, `tvdb_id INT`, `imdb_id VARCHAR(32)`, `media_type VARCHAR(32) NOT NULL`, `season_tmdb INT`, `season_tvdb INT`, `source VARCHAR(32) NOT NULL`, `updated_at TIMESTAMPTZ NOT NULL`
    - Indexes: `(anilist_id)`, `(anidb_id)`, `(mal_id)`, `(tmdb_id)`, `(tvdb_id)`

---

### Group C — Libraries, Multi-Version Targets, Rollups & Files (8 tables)

23. **`libraries`**
    - `id BIGINT PK`, `name VARCHAR(128) NOT NULL UNIQUE`, `media_type VARCHAR(16) NOT NULL CHECK (media_type IN ('movie', 'series', 'anime'))`, `default_quality_profile_id BIGINT FK → quality_profiles(id) ON DELETE SET NULL`, `scan_quality_profile_mode VARCHAR(32) NOT NULL DEFAULT 'none' CHECK (scan_quality_profile_mode IN ('none', 'library_default', 'explicit'))`, `scan_quality_profile_id BIGINT FK → quality_profiles(id) ON DELETE SET NULL`, `default_monitor_preset VARCHAR(32) NOT NULL DEFAULT 'all'`, `default_minimum_availability VARCHAR(32) NOT NULL DEFAULT 'released'`, `default_use_season_folders BOOLEAN NOT NULL DEFAULT true`, `monitor_on_scan BOOLEAN NOT NULL DEFAULT false`, `enabled BOOLEAN NOT NULL DEFAULT true`, `created_at TIMESTAMPTZ NOT NULL`, `updated_at TIMESTAMPTZ NOT NULL`
24. **`root_folders`**
    - `id BIGINT PK`, `library_id BIGINT NOT NULL FK → libraries(id) ON DELETE CASCADE`, `path VARCHAR(512) NOT NULL UNIQUE`, `is_default BOOLEAN NOT NULL DEFAULT false`, `created_at TIMESTAMPTZ NOT NULL`
    - Indexes: `(library_id)`
25. **`virtual_libraries`**
    - `id BIGINT PK`, `name VARCHAR(128) NOT NULL UNIQUE`, `media_type VARCHAR(16) NOT NULL CHECK (media_type IN ('any', 'movie', 'series', 'anime'))`, `rules_json TEXT NOT NULL`, `enabled BOOLEAN NOT NULL DEFAULT true`, `created_at TIMESTAMPTZ NOT NULL`, `updated_at TIMESTAMPTZ NOT NULL`
26. **`version_targets`** *(user intent + maintained rollups)*
    - `id BIGINT PK`, `media_item_id BIGINT NOT NULL FK → media_items(id) ON DELETE CASCADE`, `library_id BIGINT NOT NULL FK → libraries(id) ON DELETE CASCADE`, `root_folder_id BIGINT NOT NULL FK → root_folders(id) ON DELETE RESTRICT`, `label VARCHAR(64) NOT NULL`, `folder_path VARCHAR(512) NOT NULL`, `quality_profile_id BIGINT FK → quality_profiles(id) ON DELETE SET NULL`, `monitored BOOLEAN NOT NULL DEFAULT true`, `monitor_preset VARCHAR(32) NOT NULL DEFAULT 'all'`, `edition VARCHAR(128)`, `minimum_availability VARCHAR(32) NOT NULL DEFAULT 'released'`, `use_season_folders BOOLEAN NOT NULL DEFAULT true`, `source_kind VARCHAR(32) NOT NULL DEFAULT 'manual' CHECK (source_kind IN ('manual', 'scan', 'collection', 'arr_api'))`,
    - **Maintained rollup columns:** `file_count INT NOT NULL DEFAULT 0`, `total_size_bytes BIGINT NOT NULL DEFAULT 0`, `monitored_episode_count INT NOT NULL DEFAULT 0`, `available_episode_count INT NOT NULL DEFAULT 0`, `missing_monitored_count INT NOT NULL DEFAULT 0`, `best_resolution VARCHAR(32)`, `best_hdr VARCHAR(32)`, `cutoff_met BOOLEAN NOT NULL DEFAULT false`, `created_at TIMESTAMPTZ NOT NULL`, `updated_at TIMESTAMPTZ NOT NULL`
    - Indexes: `(library_id, media_item_id)`, `(media_item_id)`, `(root_folder_id)`, `(quality_profile_id)`, `(monitored, missing_monitored_count)`, `(monitored, cutoff_met, file_count)`
27. **`version_target_episodes`**
    - `version_target_id BIGINT NOT NULL FK → version_targets(id) ON DELETE CASCADE`, `episode_id BIGINT NOT NULL FK → episodes(id) ON DELETE CASCADE`, `monitored BOOLEAN NOT NULL DEFAULT true`, `has_file BOOLEAN NOT NULL DEFAULT false`, `cutoff_met BOOLEAN NOT NULL DEFAULT false`, `PRIMARY KEY (version_target_id, episode_id)`
    - Indexes: `(version_target_id, monitored, has_file)`, `(version_target_id, monitored, cutoff_met)`, `(episode_id)`
28. **`media_files`**
    - `id BIGINT PK`, `version_target_id BIGINT NOT NULL FK → version_targets(id) ON DELETE CASCADE`, `relative_path VARCHAR(512) NOT NULL`, `size_bytes BIGINT NOT NULL DEFAULT 0`, `part_number INT`, `resolution VARCHAR(32)`, `video_codec VARCHAR(32)`, `hdr_format VARCHAR(32)`, `audio_codec VARCHAR(32)`, `audio_channels VARCHAR(16)`, `audio_languages VARCHAR(255)`, `subtitle_languages VARCHAR(255)`, `release_group VARCHAR(64)`, `quality_source VARCHAR(32)`, `quality_tier VARCHAR(64)`, `custom_format_score INT`, `edition VARCHAR(128)`, `original_filename VARCHAR(512)`, `media_info_json TEXT`, `discovered_at TIMESTAMPTZ NOT NULL`
    - Constraints: `UNIQUE (version_target_id, relative_path)`
29. **`media_file_episodes`** *(supports multi-episode files like `S01E01-E02.mkv` natively)*
    - `media_file_id BIGINT NOT NULL FK → media_files(id) ON DELETE CASCADE`, `episode_id BIGINT NOT NULL FK → episodes(id) ON DELETE CASCADE`, `PRIMARY KEY (media_file_id, episode_id)`
    - Indexes: `(episode_id)`
30. **`import_exclusions`**
    - `id BIGINT PK`, `media_type VARCHAR(16) NOT NULL CHECK (media_type IN ('movie', 'series', 'anime'))`, `tmdb_id INT NOT NULL`, `title VARCHAR(255) NOT NULL`, `year INT`, `created_at TIMESTAMPTZ NOT NULL`
    - Constraints: `UNIQUE (media_type, tmdb_id)`

---

### Group D — First-Class Tags (7 tables)

31. **`tags`**
    - `id BIGINT PK`, `name VARCHAR(64) NOT NULL UNIQUE` (normalized ASCII lowercase), `created_at TIMESTAMPTZ NOT NULL`
32–37. **Typed Tag Join Tables** — each `(entity_id, tag_id)` composite PK + `INDEX(tag_id)` with `ON DELETE CASCADE` on both FKs:
    - `version_target_tags (version_target_id, tag_id)`
    - `library_default_tags (library_id, tag_id)`
    - `indexer_tags (indexer_id, tag_id)`
    - `download_client_tags (download_client_id, tag_id)`
    - `delay_profile_tags (delay_profile_id, tag_id)`
    - `release_profile_tags (release_profile_id, tag_id)`

---

### Group E — Quality, Scoring & Policies (8 tables)

38. **`quality_definitions`**
    - `id BIGINT PK`, `quality_name VARCHAR(64) NOT NULL UNIQUE`, `title VARCHAR(64) NOT NULL`, `min_mb_per_min DOUBLE PRECISION NOT NULL`, `max_mb_per_min DOUBLE PRECISION`, `preferred_mb_per_min DOUBLE PRECISION`
39. **`quality_profiles`**
    - `id BIGINT PK`, `name VARCHAR(128) NOT NULL UNIQUE`, `media_type VARCHAR(16) NOT NULL CHECK (media_type IN ('any', 'movie', 'series', 'anime'))`, `mode VARCHAR(16) NOT NULL DEFAULT 'advanced' CHECK (mode IN ('simple', 'advanced'))`, `upgrade_allowed BOOLEAN NOT NULL DEFAULT true`, `cutoff_quality VARCHAR(64) NOT NULL`, `min_format_score INT NOT NULL DEFAULT 0`, `cutoff_format_score INT NOT NULL DEFAULT 0`, `min_upgrade_increment INT NOT NULL DEFAULT 1`, `simple_config_json TEXT`, `source VARCHAR(32) NOT NULL DEFAULT 'custom'`, `external_id VARCHAR(128)`, `created_at TIMESTAMPTZ NOT NULL`, `updated_at TIMESTAMPTZ NOT NULL`
40. **`quality_profile_items`**
    - `id BIGINT PK`, `quality_profile_id BIGINT NOT NULL FK → quality_profiles(id) ON DELETE CASCADE`, `position INT NOT NULL`, `quality_name VARCHAR(64) NOT NULL`, `group_name VARCHAR(64)`, `allowed BOOLEAN NOT NULL DEFAULT true`, `min_mb_per_min DOUBLE PRECISION`, `max_mb_per_min DOUBLE PRECISION`
    - Constraints & Indexes: `UNIQUE (quality_profile_id, quality_name)`, `INDEX (quality_profile_id, position)`
41. **`custom_formats`**
    - `id BIGINT PK`, `name VARCHAR(128) NOT NULL UNIQUE`, `description TEXT`, `include_when_renaming BOOLEAN NOT NULL DEFAULT false`, `conditions_json TEXT NOT NULL`, `source VARCHAR(32) NOT NULL DEFAULT 'custom'`, `external_id VARCHAR(128)`, `created_at TIMESTAMPTZ NOT NULL`, `updated_at TIMESTAMPTZ NOT NULL`
42. **`quality_profile_format_scores`**
    - `quality_profile_id BIGINT NOT NULL FK → quality_profiles(id) ON DELETE CASCADE`, `custom_format_id BIGINT NOT NULL FK → custom_formats(id) ON DELETE CASCADE`, `score INT NOT NULL`, `PRIMARY KEY (quality_profile_id, custom_format_id)`
43. **`profile_sync_sources`**
    - `id BIGINT PK`, `name VARCHAR(128) NOT NULL`, `kind VARCHAR(32) NOT NULL`, `repo_url VARCHAR(512) NOT NULL`, `branch VARCHAR(64) NOT NULL`, `media_type VARCHAR(16) NOT NULL`, `enabled BOOLEAN NOT NULL DEFAULT true`, `last_synced_at TIMESTAMPTZ`, `last_status VARCHAR(32)`, `last_error TEXT`, `created_at TIMESTAMPTZ NOT NULL`, `updated_at TIMESTAMPTZ NOT NULL`
44. **`delay_profiles`**
    - `id BIGINT PK`, `name VARCHAR(128) NOT NULL`, `priority INT NOT NULL DEFAULT 50`, `enabled BOOLEAN NOT NULL DEFAULT true`, `is_default BOOLEAN NOT NULL DEFAULT false`, `preferred_protocol VARCHAR(16) NOT NULL CHECK (preferred_protocol IN ('usenet', 'torrent', 'none'))`, `usenet_delay_mins INT NOT NULL DEFAULT 0`, `torrent_delay_mins INT NOT NULL DEFAULT 0`, `fallback_protocol_delay_mins INT NOT NULL DEFAULT 0`, `min_usenet_age_mins INT NOT NULL DEFAULT 0`, `bypass_if_highest_quality BOOLEAN NOT NULL DEFAULT false`, `bypass_if_above_cf_score INT`, `created_at TIMESTAMPTZ NOT NULL`, `updated_at TIMESTAMPTZ NOT NULL`
45. **`release_profiles`**
    - `id BIGINT PK`, `name VARCHAR(128) NOT NULL`, `enabled BOOLEAN NOT NULL DEFAULT true`, `required_json TEXT NOT NULL DEFAULT '[]'`, `ignored_json TEXT NOT NULL DEFAULT '[]'`, `indexer_id BIGINT FK → indexers(id) ON DELETE SET NULL`, `created_at TIMESTAMPTZ NOT NULL`, `updated_at TIMESTAMPTZ NOT NULL`

---

### Group F — Indexers, Download Clients, Acquisition & History (10 tables)

46. **`download_clients`**
    - `id BIGINT PK`, `name VARCHAR(128) NOT NULL UNIQUE`, `client_type VARCHAR(32) NOT NULL CHECK (client_type IN ('qbittorrent', 'transmission', 'deluge', 'rtorrent', 'sabnzbd', 'nzbget', 'torrent_blackhole', 'usenet_blackhole'))`, `protocol VARCHAR(16) NOT NULL CHECK (protocol IN ('torrent', 'usenet'))`, `base_url VARCHAR(512) NOT NULL`, `username VARCHAR(128)`, `secret_enc TEXT`, `category_movies VARCHAR(64) NOT NULL DEFAULT 'movies'`, `category_tv VARCHAR(64) NOT NULL DEFAULT 'tv'`, `category_anime VARCHAR(64) NOT NULL DEFAULT 'anime'`, `priority INT NOT NULL DEFAULT 1`, `enabled BOOLEAN NOT NULL DEFAULT true`, `remove_completed BOOLEAN NOT NULL DEFAULT true`, `remove_failed BOOLEAN NOT NULL DEFAULT true`, `add_paused BOOLEAN NOT NULL DEFAULT false`, `ignore_tls_errors BOOLEAN NOT NULL DEFAULT false`, `seed_relocate_path VARCHAR(512)`, `last_error TEXT`, `last_checked_at TIMESTAMPTZ`, `created_at TIMESTAMPTZ NOT NULL`, `updated_at TIMESTAMPTZ NOT NULL`
47. **`remote_path_mappings`**
    - `id BIGINT PK`, `host VARCHAR(255) NOT NULL`, `remote_path VARCHAR(512) NOT NULL`, `local_path VARCHAR(512) NOT NULL`, `created_at TIMESTAMPTZ NOT NULL`, `updated_at TIMESTAMPTZ NOT NULL`
48. **`indexers`**
    - `id BIGINT PK`, `name VARCHAR(128) NOT NULL UNIQUE`, `protocol VARCHAR(16) NOT NULL CHECK (protocol IN ('newznab', 'torznab', 'torrent_rss'))`, `base_url VARCHAR(512) NOT NULL`, `api_key_enc TEXT`, `categories_json TEXT NOT NULL DEFAULT '[]'`, `enabled BOOLEAN NOT NULL DEFAULT true`, `enable_rss BOOLEAN NOT NULL DEFAULT true`, `enable_interactive_search BOOLEAN NOT NULL DEFAULT true`, `enable_automatic_search BOOLEAN NOT NULL DEFAULT true`, `priority INT NOT NULL DEFAULT 25`, `rate_limit_per_min INT NOT NULL DEFAULT 60`, `minimum_seeders INT NOT NULL DEFAULT 0`, `use_proxy BOOLEAN NOT NULL DEFAULT false`, `download_client_id BIGINT FK → download_clients(id) ON DELETE SET NULL`, `api_path VARCHAR(128) NOT NULL DEFAULT '/api'`, `additional_params TEXT`, `retention_days INT`, `allow_insecure_tls BOOLEAN NOT NULL DEFAULT false`, `total_queries BIGINT NOT NULL DEFAULT 0`, `total_failures BIGINT NOT NULL DEFAULT 0`, `consecutive_failures INT NOT NULL DEFAULT 0`, `avg_response_ms INT NOT NULL DEFAULT 0`, `last_error TEXT`, `backoff_until TIMESTAMPTZ`, `last_checked_at TIMESTAMPTZ`, `seed_ratio_limit DOUBLE PRECISION`, `seed_time_limit_mins INT`, `season_pack_seed_time_mins INT`, `freeleech_mode VARCHAR(16) NOT NULL DEFAULT 'none' CHECK (freeleech_mode IN ('none', 'prefer', 'only'))`, `skip_stalled_strikes BOOLEAN NOT NULL DEFAULT false`, `last_rss_guid TEXT`, `last_rss_pub_date TIMESTAMPTZ`, `created_at TIMESTAMPTZ NOT NULL`, `updated_at TIMESTAMPTZ NOT NULL`
49. **`tracked_downloads`**
    - `id BIGINT PK`, `client_id BIGINT NOT NULL FK → download_clients(id) ON DELETE RESTRICT`, `external_id VARCHAR(255)`, `protocol VARCHAR(16) NOT NULL CHECK (protocol IN ('torrent', 'usenet'))`, `category VARCHAR(64)`, `release_title VARCHAR(512) NOT NULL`, `indexer_id BIGINT FK → indexers(id) ON DELETE SET NULL`, `indexer_name VARCHAR(128)`, `media_item_id BIGINT FK → media_items(id) ON DELETE SET NULL`, `version_target_id BIGINT FK → version_targets(id) ON DELETE SET NULL`, `quality VARCHAR(64)`, `custom_format_score INT`, `size_bytes BIGINT`, `state VARCHAR(32) NOT NULL CHECK (state IN ('submitting', 'queued', 'downloading', 'relocating', 'importing', 'imported_seeding', 'imported', 'needs_manual_import', 'failed', 'removed'))`, `status_message TEXT`, `retry_count INT NOT NULL DEFAULT 0`, `fallback_triggered BOOLEAN NOT NULL DEFAULT false`, `files_checked BOOLEAN NOT NULL DEFAULT false`, `stalled_since TIMESTAMPTZ`, `grabbed_at TIMESTAMPTZ NOT NULL`, `imported_at TIMESTAMPTZ`, `updated_at TIMESTAMPTZ NOT NULL`
    - Indexes: `(state)`, `(client_id, external_id)`, `(version_target_id)`, `(media_item_id)`
50. **`tracked_download_episodes`**
    - `tracked_download_id BIGINT NOT NULL FK → tracked_downloads(id) ON DELETE CASCADE`, `episode_id BIGINT NOT NULL FK → episodes(id) ON DELETE CASCADE`, `PRIMARY KEY (tracked_download_id, episode_id)`
51. **`active_download_claims`** *(DB-enforced atomic anti-double-grab lock)*
    - `claim_key VARCHAR(128) PK` (e.g. `vt:42:movie` or `vt:42:ep:901`), `tracked_download_id BIGINT NOT NULL FK → tracked_downloads(id) ON DELETE CASCADE`, `created_at TIMESTAMPTZ NOT NULL`
    - Indexes: `(tracked_download_id)`
52. **`pending_delayed_grabs`**
    - `id BIGINT PK`, `delay_profile_id BIGINT FK → delay_profiles(id) ON DELETE SET NULL`, `media_item_id BIGINT NOT NULL FK → media_items(id) ON DELETE CASCADE`, `version_target_id BIGINT NOT NULL FK → version_targets(id) ON DELETE CASCADE`, `indexer_id BIGINT FK → indexers(id) ON DELETE SET NULL`, `indexer_name VARCHAR(128)`, `protocol VARCHAR(16) NOT NULL CHECK (protocol IN ('torrent', 'usenet'))`, `release_title VARCHAR(512) NOT NULL`, `download_url_enc TEXT NOT NULL`, `quality VARCHAR(64)`, `custom_format_score INT`, `size_bytes BIGINT`, `reason TEXT NOT NULL`, `published_at TIMESTAMPTZ NOT NULL`, `grab_after_at TIMESTAMPTZ NOT NULL`, `state VARCHAR(16) NOT NULL CHECK (state IN ('pending', 'grabbed', 'superseded', 'cancelled'))`, `created_at TIMESTAMPTZ NOT NULL`, `updated_at TIMESTAMPTZ NOT NULL`
    - Indexes: `(state, grab_after_at)`, `(version_target_id)`
53. **`pending_delayed_grab_episodes`**
    - `pending_grab_id BIGINT NOT NULL FK → pending_delayed_grabs(id) ON DELETE CASCADE`, `episode_id BIGINT NOT NULL FK → episodes(id) ON DELETE CASCADE`, `PRIMARY KEY (pending_grab_id, episode_id)`
54. **`download_blocklist`**
    - `id BIGINT PK`, `media_item_id BIGINT FK → media_items(id) ON DELETE SET NULL`, `indexer_name VARCHAR(128)`, `protocol VARCHAR(16) NOT NULL`, `release_title VARCHAR(512) NOT NULL`, `download_id VARCHAR(255)`, `reason TEXT NOT NULL`, `created_at TIMESTAMPTZ NOT NULL`
    - Indexes: `(media_item_id)`, `(created_at DESC)`
55. **`activity_history`**
    - `id BIGINT PK`, `event_type VARCHAR(32) NOT NULL CHECK (event_type IN ('grabbed', 'imported', 'upgraded', 'failed', 'blocklisted', 'import_failed', 'relocated', 'deleted'))`, `media_item_id BIGINT FK → media_items(id) ON DELETE SET NULL`, `version_target_id BIGINT FK → version_targets(id) ON DELETE SET NULL`, `episode_id BIGINT FK → episodes(id) ON DELETE SET NULL`, `tracked_download_id BIGINT FK → tracked_downloads(id) ON DELETE SET NULL`, `source_title VARCHAR(512) NOT NULL`, `quality VARCHAR(64)`, `custom_format_score INT`, `protocol VARCHAR(16)`, `indexer_name VARCHAR(128)`, `download_client_name VARCHAR(128)`, `details_json TEXT NOT NULL DEFAULT '{}'`, `created_at TIMESTAMPTZ NOT NULL`
    - Indexes: `(created_at DESC)`, `(media_item_id, created_at DESC)`, `(event_type, created_at DESC)`

---

### Group G — Integrations, Persistent Jobs, Outbox & Metadata Cache (6 tables)

56. **`media_servers`**
    - `id BIGINT PK`, `name VARCHAR(128) NOT NULL UNIQUE`, `server_type VARCHAR(16) NOT NULL CHECK (server_type IN ('plex', 'jellyfin', 'emby'))`, `base_url VARCHAR(512) NOT NULL`, `api_token_enc TEXT`, `allow_insecure_tls BOOLEAN NOT NULL DEFAULT false`, `enabled BOOLEAN NOT NULL DEFAULT true`, `notify_on_import BOOLEAN NOT NULL DEFAULT true`, `notify_on_upgrade BOOLEAN NOT NULL DEFAULT true`, `notify_on_rename BOOLEAN NOT NULL DEFAULT true`, `notify_on_delete BOOLEAN NOT NULL DEFAULT true`, `path_mappings_json TEXT NOT NULL DEFAULT '[]'`, `server_name VARCHAR(128)`, `server_version VARCHAR(64)`, `last_status VARCHAR(32)`, `last_error TEXT`, `last_synced_at TIMESTAMPTZ`, `created_at TIMESTAMPTZ NOT NULL`, `updated_at TIMESTAMPTZ NOT NULL`
57. **`notification_channels`**
    - `id BIGINT PK`, `name VARCHAR(128) NOT NULL UNIQUE`, `channel_type VARCHAR(32) NOT NULL CHECK (channel_type IN ('discord', 'ntfy', 'gotify', 'pushover', 'telegram', 'webhook'))`, `enabled BOOLEAN NOT NULL DEFAULT true`, `allow_insecure_tls BOOLEAN NOT NULL DEFAULT false`, `on_grab BOOLEAN NOT NULL DEFAULT false`, `on_import BOOLEAN NOT NULL DEFAULT true`, `on_upgrade BOOLEAN NOT NULL DEFAULT true`, `on_rename BOOLEAN NOT NULL DEFAULT false`, `on_delete BOOLEAN NOT NULL DEFAULT false`, `on_download_failed BOOLEAN NOT NULL DEFAULT true`, `on_health_issue BOOLEAN NOT NULL DEFAULT true`, `config_json TEXT NOT NULL DEFAULT '{}'`, `secret_config_enc TEXT`, `last_status VARCHAR(32)`, `last_error TEXT`, `last_sent_at TIMESTAMPTZ`, `created_at TIMESTAMPTZ NOT NULL`, `updated_at TIMESTAMPTZ NOT NULL`
58. **`job_schedules`**
    - `task_key VARCHAR(64) PK`, `enabled BOOLEAN NOT NULL DEFAULT true`, `interval_secs INT NOT NULL`, `last_run_at TIMESTAMPTZ`, `next_run_at TIMESTAMPTZ NOT NULL`, `last_status VARCHAR(16)`, `last_message TEXT`, `last_duration_ms BIGINT`
59. **`jobs`** *(replaces `ScanJobStore`, `TaskRegistry`, and backs Arr `/command/{id}`)*
    - `id BIGINT PK`, `kind VARCHAR(64) NOT NULL`, `queue_class VARCHAR(16) NOT NULL CHECK (queue_class IN ('disk_io', 'external_api', 'fast'))`, `dedup_key VARCHAR(128)`, `priority INT NOT NULL DEFAULT 0`, `payload_json TEXT NOT NULL DEFAULT '{}'`, `state VARCHAR(16) NOT NULL CHECK (state IN ('queued', 'running', 'succeeded', 'failed', 'cancelled'))`, `progress_current INT NOT NULL DEFAULT 0`, `progress_total INT NOT NULL DEFAULT 0`, `progress_message TEXT`, `result_json TEXT`, `error_message TEXT`, `attempts INT NOT NULL DEFAULT 0`, `max_attempts INT NOT NULL DEFAULT 1`, `run_after TIMESTAMPTZ NOT NULL`, `leased_until TIMESTAMPTZ`, `created_by_user_id CHAR(36) FK → users(id) ON DELETE SET NULL`, `created_at TIMESTAMPTZ NOT NULL`, `started_at TIMESTAMPTZ`, `finished_at TIMESTAMPTZ`
    - Indexes: `UNIQUE INDEX idx_jobs_active_dedup ON jobs(dedup_key) WHERE dedup_key IS NOT NULL AND state IN ('queued', 'running')`, `INDEX (state, queue_class, priority DESC, run_after)`, `INDEX (created_at DESC)`
60. **`outbox_events`**
    - `id BIGINT PK`, `topic VARCHAR(64) NOT NULL`, `dedup_key VARCHAR(255)`, `payload_json TEXT NOT NULL`, `state VARCHAR(16) NOT NULL CHECK (state IN ('pending', 'processing', 'sent', 'dead'))`, `attempts INT NOT NULL DEFAULT 0`, `next_attempt_at TIMESTAMPTZ NOT NULL`, `last_error TEXT`, `created_at TIMESTAMPTZ NOT NULL`
    - Indexes: `(state, next_attempt_at)`, `(dedup_key, state)`
61. **`http_metadata_cache`**
    - `cache_key VARCHAR(255) PK`, `etag VARCHAR(255)`, `payload_json TEXT NOT NULL`, `expires_at TIMESTAMPTZ NOT NULL`, `updated_at TIMESTAMPTZ NOT NULL`
    - Indexes: `(expires_at)`

### Forward-Compatibility Hooks for v2.1 (Zero Bloat Now)
- `version_targets.source_kind` (`manual | scan | collection | arr_api`) is ready for `request | import_list` in v2.1 without altering existing workflows.
- `role_permissions` normalizes RBAC so scoped library/profile permissions (`user_library_scopes`) drop in cleanly in v2.1.
- User Requests/Issues (`SPEC.md` §9) and Import Lists (`SPEC.md` §10) tables are deferred until their v2.1 UI is built.

---

## 5. `marquee-db`: Dual-Engine Runtime, Pool Split & Rollups

### `DbPools` Design
```rust
#[derive(Clone)]
pub struct DbPools {
    reader: DatabaseConnection, // SQLite: max=8, read_only(true), WAL, mmap_size | Postgres: shared pool
    writer: DatabaseConnection, // SQLite: max=1, WAL, busy_timeout(15s)       | Postgres: shared pool
    engine: DbEngine,
}

pub struct ReadDb<'a>(&'a DatabaseConnection);
```
- **SQLite Writer Pool (`max=1`):** Every write transaction opens with `BEGIN IMMEDIATE` so SQLite never hits a deferred read-to-write lock upgrade (`SQLITE_BUSY`).
- **SQLite Reader Pool (`max=8`, `read_only(true)`):** UI browse, dashboard, calendar, and SSE queries execute concurrently without stalling behind disk scans or batch imports.
- **PostgreSQL Pool:** Both `reader` and `writer` share the Postgres connection pool behind the exact same `ReadDb` / `write_tx` API.
- **Compile-Time Read Purity:** Repository read functions take `ReadDb`; `GET` handlers only borrow `DbPools::read()`.

### Atomic Rollup Maintenance
`marquee_db::rollups::recompute_target_rollups(tx, version_target_id, ruleset)`:
1. Evaluates `media_files` + `media_file_episodes` + `version_target_episodes` for that single `version_target_id` inside the active write transaction.
2. Updates `version_target_episodes.(has_file, cutoff_met)`.
3. Updates `version_targets.(file_count, total_size_bytes, monitored_episode_count, available_episode_count, missing_monitored_count, best_resolution, best_hdr, cutoff_met)`.
4. When a `QualityProfile` or `CustomFormat` changes, `QualityService` enqueues a deduplicated `recompute_profile_cutoffs` job rather than blocking the HTTP `PUT` request.

---

## 6. `marquee-core`: Application Services & Core Workflows

### Service Ownership Map (14 Services)

| Service | Owns Tables | Primary Responsibilities |
| :--- | :--- | :--- |
| `AuthService` | `users`, `roles`, `role_permissions`, `user_roles`, `user_permission_overrides`, `user_identities`, `sessions`, `api_keys`, `audit_logs` | Auth flows (Local, OIDC, Plex, Jellyfin, Forward-Auth), `SessionStore`, debounced API key touch, RBAC evaluation, last-Admin guard, audit logging |
| `ConfigStore` | `settings` | Typed, schema-versioned config structs (`AutomationConfig`, `MediaManagementConfig`, `ProxyConfig`, `MetadataConfig`), ChaCha20-Poly1305 encryption, `moka` cache invalidated on write |
| `LibraryService` | `libraries`, `root_folders`, `virtual_libraries` | Library & root folder CRUD, path browsing, disk space inspection, SQL virtual library compilation |
| `CatalogService` | `media_items`, `movie_details`, `series_details`, `media_external_ids`, `media_aliases`, `genres`, `media_item_genres`, `seasons`, `episodes`, `collections`, `collection_parts`, `anime_id_mappings` | Metadata enrichment (TMDB/TVMaze/TVDB/AniList/Fribb/TheXEM), idempotent upserts by `media_external_ids`, episode ordering, collection sync |
| `TargetService` | `version_targets`, `version_target_episodes`, `media_files`, `media_file_episodes`, `import_exclusions` | Add/edit/delete version targets, bulk edit / Season Pass, monitoring presets, fix-match, file delete + recycle bin, rollup updates |
| `TagService` | `tags`, `*_tags` | First-class tag CRUD, 1-row rename, `GROUP BY` usage counts, bulk attach/detach |
| `QualityService` | `quality_definitions`, `quality_profiles`, `quality_profile_items`, `custom_formats`, `quality_profile_format_scores`, `profile_sync_sources`, `delay_profiles`, `release_profiles` | Profile/CF/delay/release-profile CRUD, TRaSH/Profilarr sync, bad-groups feed, `Arc<CompiledRuleset>` snapshot cache |
| `ScannerService` | *(orchestrates `CatalogService` + `TargetService`)* | Non-destructive disk scans, filename parsing, bounded `ffprobe` inspection, unmatched discovery, missing file pruning |
| `ImportService` | *(orchestrates FS + `TargetService`)* | Hardlink/move/copy transfer, naming rendering, multi-version disambiguation, sidecars, organize preview/apply, recycle bin |
| `AcquisitionService` | `indexers`, `download_clients`, `remote_path_mappings`, `tracked_downloads`, `tracked_download_episodes`, `active_download_claims`, `pending_delayed_grabs`, `pending_delayed_grab_episodes`, `download_blocklist`, `activity_history` | Interactive/automatic search, scoring, unified `grab_release()`, RSS sync, missing/upgrade sweep, delay holds, CDH state machine |
| `IntegrationService` | `media_servers`, `notification_channels` | CRUD, tests, Plex discovery, outbox consumers for media server refresh & notifications |
| `JobEngine` | `jobs`, `job_schedules` | Persistent cron/interval schedules, deduplicated job queue, bounded worker pools, lease recovery, Arr `/command/{id}`, SSE progress |
| `OutboxDispatcher` | `outbox_events` | Reliable delivery with exponential backoff, dead-letter surfacing, folder-debounced media server refresh coalescing |
| `HealthService` | *(read-only aggregator)* | Runs `HealthCheck` probes (root folders, mounts, download clients, indexers, media servers, `ffprobe`, read-only mode, dead outbox alerts) |

### Key Workflow Guarantees

#### A. Unified Acquisition Pipeline & State Machine
Every grab path (`rss_sync`, `missing_upgrade_sweep`, `delay.process_due`, interactive grab, Arr search) calls `AcquisitionService::grab_release()`:
1. **Atomic claim lock (`write_tx`):** Insert `tracked_downloads(state='submitting')`, `tracked_download_episodes`, and `active_download_claims(claim_key)`. A PK collision immediately rejects concurrent double-grabs.
2. **Client submit (outside DB tx):** Call `DownloadClient::add(...)`.
3. **Finalize (`write_tx`):** On success → `queued`, record `external_id`, append `activity_history(grabbed)`, enqueue `outbox_events(notify:grab)`. On failure → delete `active_download_claims` + mark `failed`.

```text
submitting ──▶ queued ──▶ downloading ──▶ relocating ──▶ importing ──▶ imported_seeding ──▶ imported
    │            │             │              │              │                 │
    └────────────┴─────────────┴──────────────┴──────────────┴─────────────────┴──► failed / removed
                                                             │
                                                             └──► needs_manual_import ──► importing
```
Transition logic is a pure function `DownloadState::transition(event) -> Result<DownloadState>` unit-tested in `marquee-domain`. Claims are deleted on entry to `imported_seeding`, `imported`, `failed`, or `removed`.

#### B. Crash-Safe Import + Transactional Outbox
1. **Plan (`ReadDb`):** Resolve target, episodes, naming template, collision/disambiguation, sidecars.
2. **Probe & Transfer (outside DB tx):** Run `ffprobe` (via `AppRuntime.ffprobe_semaphore`), hardlink/atomic move/copy via `.marquee-tmp` → final path, recycle superseded file only after new file succeeds.
3. **Commit (`write_tx`, <5ms):** Upsert `media_files` + `media_file_episodes`, run `recompute_target_rollups`, update `tracked_downloads`, release `active_download_claims`, append `activity_history`, and insert `outbox_events` (`media_server.refresh_path`, `notification.dispatch`, `webhook.cross_seed`).
4. **Debounced Outbox Dispatch:** Coalesces `media_server.refresh_path` events by `(media_server_id, folder_path)` over a 5-second window so importing a 24-episode season pack triggers **1 targeted Plex/Jellyfin refresh**.

#### C. Persistent `JobEngine` & Cooperative Drain
- **Bounded Queue Classes:** `disk_io` (2 workers), `external_api` (4 workers), `fast` (8 workers).
- **Deduplication:** `UNIQUE(dedup_key) WHERE state IN ('queued', 'running')` returns the active `job_id` instead of spawning overlapping scans/syncs.
- **Leases & Recovery:** Workers renew `leased_until = now + 60s` every 20s; expired `running` jobs are cleanly requeued or failed on startup.
- **Graceful `SIGTERM` Drain:** `CancellationToken` stops HTTP & job intake, signals active jobs to checkpoint, and allows up to 15s for in-flight file transfers/commits before closing `DbPools`.

---

## 7. `marquee-integrations`: Trait Contracts & `HttpResilience`

Protocol implementations are trait objects managed by `IntegrationRegistry` (eliminating `match client_type` switches):

```rust
#[async_trait]
pub trait DownloadClient: Send + Sync {
    async fn test(&self) -> Result<ClientTestResult>;
    async fn list_queue(&self) -> Result<Vec<QueueItem>>;
    async fn add(&self, req: &AddDownloadRequest) -> Result<AddDownloadResult>;
    async fn remove(&self, external_id: &str, delete_files: bool) -> Result<()>;
    async fn list_files(&self, external_id: &str) -> Result<Vec<TorrentFileEntry>>;
    async fn relocate(&self, external_id: &str, target_path: &str) -> Result<()>;
    async fn set_seed_limits(&self, external_id: &str, ratio: Option<f64>, mins: Option<i32>) -> Result<()>;
}

#[async_trait]
pub trait IndexerClient: Send + Sync {
    async fn capabilities(&self) -> Result<IndexerCapabilities>;
    async fn search(&self, query: &SearchQueryParams) -> Result<Vec<RawRelease>>;
    async fn rss(&self, categories: &[i32]) -> Result<Vec<RawRelease>>;
}

#[async_trait]
pub trait MetadataProvider: Send + Sync { /* TMDB, TVDB, TVMaze, AniList */ }

#[async_trait]
pub trait MediaServerClient: Send + Sync {
    async fn test(&self) -> Result<MediaServerTestResult>;
    async fn refresh_path(&self, path: &str) -> Result<()>;
    async fn refresh_all(&self) -> Result<()>;
}

#[async_trait]
pub trait NotificationChannel: Send + Sync {
    async fn send(&self, payload: &NotificationPayload) -> Result<()>;
}
```

**`HttpResilience` (instance-owned on `AppRuntime`):**
- Per-host token-bucket rate limiter (replaces static `INDEXER_RATE_LIMITER`)
- Retry with exponential backoff + jitter on transient `429`/`5xx`/timeouts
- Persistent `http_metadata_cache` (`ETag` / `If-None-Match` + TTL) for TMDB, TVMaze, AniList, SeaDex, and Fribb mappings
- SSRF/cloud-metadata URL guards + custom CA trust from `$CONFIG_DIR/certs/`

---

## 8. `marquee-arr-v3`: Ecosystem Compatibility Bridge

Mounted at `/api/v3/*`, `/radarr/api/v3/*`, `/sonarr/api/v3/*`, and **library-scoped** `/arr/library/{library_id}/api/v3/*`:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrScope {
    Unified,
    Radarr,
    Sonarr,
    Library(LibraryId),
}
```

- **Auth:** `ArrAuth` extractor supporting `X-Api-Key` header and `?apikey=` query parameter, with `/api`, `/radarr/api`, `/sonarr/api`, and `/arr/library/{library_id}/api` version discovery payloads.
- **Native O(1) Integer IDs:** Arr movie/series `{id}` maps directly to `version_targets.id` (`i64`) across all scopes—unambiguous for multi-version targets, zero SHA-256 hashing, direct PK queries.
- **Library-Scoped Multi-Version Support:** Pointing Seerr/Overseerr, Bazarr, or Maintainerr at `/arr/library/{id}/api/v3` scopes `GET /movie`, `GET /series`, `GET /rootfolder`, `POST /movie`, `POST /series`, and `DELETE` strictly to that library's `version_targets`, letting one Marquee container act as separate 1080p and 4K instances.
- **Persistent `/command`:** `POST /command` enqueues a `jobs` row via `JobEngine` and returns `{ id: job.id }`; `GET /command/{id}` reads real job state/progress across restarts.
- **Full Parity Surface:** `/system/status`, `/health`, `/diskspace`, `/tag`, `/rootfolder`, `/qualityprofile`, `/qualitydefinition`, `/customformat`, `/delayprofile`, `/releaseprofile`, `/movie`, `/movie/lookup`, `/moviefile`, `/series`, `/series/lookup`, `/episode`, `/episode/monitor`, `/episodefile`, `/command`, `/queue`, `/queue/details`, `/queue/status`, `/calendar`, `/history`, `/wanted/missing`, `/wanted/cutoff`, `/language`, `/languageprofile`, `/config/naming`, `/config/mediamanagement`, `/parse`.

---

## 9. Clean `/api/v1/*` REST Contract & UI Rewire Pipeline

### Global API Envelopes
1. **IDs:** Serialized as strings (`"42"`) in `/api/v1/*`, accepted as string or integer on request payloads.
2. **Pagination Envelope:**
   ```json
   {
     "items": [],
     "page": 1,
     "page_size": 50,
     "total": 1240,
     "has_more": true,
     "next_cursor": "eyJpZCI6MTIwMH0"
   }
   ```
3. **Async Job Envelope (`202 Accepted`):**
   ```json
   { "job_id": "184", "kind": "library_scan", "state": "queued", "deduplicated": false }
   ```
4. **Error Envelope (always includes `request_id`):**
   ```json
   { "error": "...", "code": "validation_error", "request_id": "req_...", "details": { "fields": {} } }
   ```
5. **Unified SSE (`GET /api/v1/events`):** `job.started`, `job.progress`, `job.completed`, `job.failed`, `media.updated`, `queue.updated`, `download.imported`, `download.failed`, `health.updated`.

### Clean v2 Route Map

| Prefix | Endpoints | Notes |
| :--- | :--- | :--- |
| `/api/v1` | `GET /health`, `GET /dashboard`, `GET /events`, `GET /openapi.json` | SQL-backed dashboard (`ReadDb`); 100% `utoipa` coverage |
| `/api/v1/auth` | `/status`, `/setup`, `/setup/backups`, `/setup/restore`, `/onboarding`, `/login`, `/logout`, `/me`, `/me/preferences`, `/identities`, `/oidc/*`, `/plex/*`, `/jellyfin/*` | Preserves existing setup/login/provider flows cleanly |
| `/api/v1/iam`, `/api/v1/security` | `/iam/users`, `/iam/roles`, `/security/sessions`, `/security/api-keys`, `/security/audit-logs` | SQL-paginated `audit-logs` |
| `/api/v1/libraries` | CRUD, `POST /{id}/root-folders`, `PATCH/DELETE /root-folders/{id}`, `POST /{id}/scan` (`202`), `POST /scan-all` (`202`), `/virtual` CRUD | Scans return `202` job IDs; virtual libs query via SQL |
| `/api/v1/media`, `/api/v1/targets`, `/api/v1/files`, `/api/v1/episodes` | `GET /media` (`?view=browse\|full`), `POST /media`, `GET/PATCH/DELETE /media/{id}`, `POST /media/bulk-edit`, `GET /media/search`, `GET /media/lookup`, `GET /media/unmatched`, `POST /media/{id}/match`, `POST /media/{id}/refresh` (`202`), `POST /media/{id}/rescan` (`202`), `GET /media/{id}/episodes`, `GET /media/{id}/episode-groups`, `PATCH /media/{id}/episode-ordering`, `POST /media/{id}/anime-enrich`, `GET /media/{id}/anime-relations`, `GET /media/{id}/seadex`, `POST /media/{id}/targets`, `PATCH/DELETE /targets/{id}`, `PATCH /targets/{id}/monitoring`, `PATCH /episodes/monitoring`, `GET /files`, `PATCH/DELETE /files/{id}` | Replaces v1's split `/libraries/*` + `/library/*` routes with clean top-level resources |
| `/api/v1/wanted`, `/api/v1/calendar`, `/api/v1/collections`, `/api/v1/discover`, `/api/v1/tags` | `/wanted/missing`, `/wanted/cutoff`, `/calendar`, `/calendar/feed.ics`, `/collections` (+ `/{id}/sync` `202`, `/{id}/add-missing`), `/discover/shelves`, `/tags` (CRUD by `TagId`) | All SQL-paginated and rollup-backed |
| `/api/v1/quality` | `/tiers`, `/definitions` + `/definitions/preset`, `/anime-presets`, `/profiles` CRUD, `/formats` CRUD, `/delay-profiles` CRUD, `/release-profiles` CRUD, `/bad-groups` + `/refresh`, `/simulate`, `/evaluate`, `/import`, `/catalog`, `/sync-sources` CRUD + `/{id}/run` (`202`) | Consolidates all quality, delay, and release profile policies under `/quality` |
| `/api/v1/indexers` | CRUD, `/presets`, `/test`, `/{id}/reset-health`, `/search`, `/auto-search`, `/prowlarr/test`, `/prowlarr/sync` (`202`) | Dedicated to indexers & release searching |
| `/api/v1/downloads` | `/clients` CRUD + `/test`, `/mappings` CRUD, `/queue` + `DELETE /{client_id}/{external_id}`, `/grab`, `/tracked` (+ `/candidates`, `/retry-import`, `/manual-import`, `/dismiss`), `/delayed` (+ `/grab-now`, `DELETE`), `/history`, `/blocklist` | Backed by `AcquisitionService` + `active_download_claims` |
| `/api/v1/media-management` | `/config`, `/naming/preview`, `/organize/preview`, `/organize/apply` (`202`), `/import`, `/probe`, `/exclusions` | Long organize runs become async `202` jobs |
| `/api/v1/media-servers`, `/api/v1/notifications` | Media servers CRUD + `/test` + `/{id}/refresh` + `/refresh-all` + `/plex/pin`; Notifications CRUD + `/test` | Outbox-backed delivery |
| `/api/v1/settings` | `/general`, `/auth/*`, `/automation`, `/metadata` (+ `/tmdb/test`, `/tvmaze/test`, `/tvdb/test`, `/anime/sync-mappings` `202`) | Cached typed config domains via `ConfigStore` |
| `/api/v1/jobs`, `/api/v1/schedules`, `/api/v1/system`, `/api/v1/logs` | `/jobs` + `/{id}` + `/{id}/cancel`, `/schedules` + `/{task_key}/run` (`202`), `/system/status`, `/system/health`, `/system/diskspace`, `/system/diagnostics`, `/system/fs/browse`, `/system/backups/*` (`POST` `202`), `/logs/*` | Unifies background tasks, scan jobs, and commands |

### Frontend Rewire Pipeline (`ui/`)
1. Copy `ui/` into `marquee-v2/ui/` preserving all views, components, stores, i18n (`en.json`), themes, and responsive mobile-first design.
2. Add `openapi-typescript` to `ui/package.json` (`npm --prefix ui run api:gen`) generating `ui/src/api/schema.d.ts` from `/api/v1/openapi.json`.
3. Extract the ~250 inline `apiFetch("/api/v1/...")` calls into typed client modules in `ui/src/api/` (`auth.ts`, `libraries.ts`, `media.ts`, `quality.ts`, `indexers.ts`, `downloads.ts`, `jobs.ts`, `settings.ts`, `system.ts`).
4. Let `npm --prefix ui run typecheck` (`vue-tsc`) validate every route path, query parameter, and response field at compile time.

---

## 10. Port vs. Rewrite Inventory (From Marquee v1)

### Bucket 1 — Direct Port (Pure Leaves & Security Primitives)
Keep hard-won parsing, scoring, crypto, and HTTP hardening logic intact:
- **Into `marquee-domain`:**
  - `src/library/parser.rs` (fansub/batch/CRC32/Dual Audio/Hi10P/NCOP/NCED/daily parsing)
  - `src/library/naming.rs` (TRaSH/Plex/Jellyfin token rendering & cross-platform sanitization)
  - `src/automation/hygiene.rs` (malware/blocked-extension & `.rar`-safe archive checks)
  - `src/auth/permissions.rs` (canonical permissions & override evaluation)
  - `src/quality/scorer.rs` & `src/quality/simple.rs` *(strip `OnceLock` `REGEX_CACHE`; pass pre-compiled `CompiledRuleset`)*
- **Into `marquee-integrations`:**
  - `src/downloads/clients/*` (`qbittorrent.rs`, `transmission.rs`, `deluge.rs`, `rtorrent.rs`, `blackhole.rs`, `sabnzbd.rs`, `nzbget.rs`) wrapped in `DownloadClient` trait
  - `src/media_servers/client.rs` & `plex_discovery.rs`
  - `src/notifications/client.rs` (Discord, ntfy, Gotify, Pushover, Telegram, HMAC webhook)
  - `src/http_client.rs` (custom CAs, SOCKS5/HTTP proxy, SSRF checks)
  - `src/library/mediainfo.rs` (`ffprobe` wrapper, taking injected `Semaphore` from `AppRuntime`)
- **Into `marquee-server` / `auth`:**
  - `src/crypto.rs`, `src/config.rs`, `src/logging.rs`, `src/diagnostics.rs`
  - `src/middleware/*` (`proxy.rs`, `security.rs`, `rate_limit.rs`, `request_id.rs`)
  - `src/auth/{oidc,plex,jellyfin,forward_auth,provisioning,recovery}.rs` *(rewired onto `AuthService` + `ConfigStore`)*

### Bucket 2 — Split-Port (Keep Wire Protocol/Parsers, Strip DB & Settings Coupling)
These v1 modules contain valuable external API logic mixed with direct `sea_orm`/`settings_store` calls. Extract pure HTTP clients into `marquee-integrations`; let `marquee-core` own persistence and caching:
- `src/library/tmdb.rs` → `TmdbClient` in `marquee-integrations`; enrichment/DB upserts in `CatalogService`
- `src/library/tvdb.rs`, `src/library/tvmaze.rs` → `TvdbClient`, `TvmazeClient`
- `src/library/anime.rs` → `AniListClient`, `FribbFetcher`, `TheXemClient` in `marquee-integrations`; mapping persistence & ordering application in `CatalogService`
- `src/quality/seadex.rs`, `src/quality/sync.rs` → `SeaDexClient` + TRaSH/Profilarr repo parser in `marquee-integrations`; sync persistence in `QualityService`
- `src/indexers/client.rs`, `src/indexers/prowlarr.rs` → `NewznabTorznabClient` + `ProwlarrClient` in `marquee-integrations`; search orchestration & rate-limit state in `AcquisitionService` / `HttpResilience`

### Bucket 3 — Clean Rewrite From Scratch (The Spine)
- **`marquee-db`:** Squashed v2 migration, 61 SeaORM entities, `DbPools` (SQLite R/W split + Postgres), rollup maintenance, SQL query/pagination repositories
- **`marquee-core`:** All 14 application services, `JobEngine`, `OutboxDispatcher`, `TrackedDownload` state machine, `AppRuntime`
- **`marquee-arr-v3`:** `ArrScope`-aware DTO bridge delegating 100% to `marquee-core`
- **`marquee-server`:** Thin `/api/v1` routers + full `utoipa` OpenAPI + SSE event streamer

---

## 11. Phased Implementation Roadmap

1. **Phase 1 — Workspace & Database Vertical Slice**
   - Scaffold 6-crate Cargo workspace + CI workflow testing **both SQLite and PostgreSQL** from commit #1.
   - Implement `marquee-db` squashed v2 baseline migration (all 61 tables), `DbPools` R/W split, `JobEngine`, `OutboxDispatcher`, `ConfigStore`, `AuthService`, `LibraryService`, and `TagService`.
   - Stand up `marquee-server` with `/health`, `/auth/*`, `/libraries/*`, `/tags/*`, `/jobs/*`, `/openapi.json`, and `AppRuntime` (zero `OnceLock`).
2. **Phase 2 — Domain Leaves & Integration Adapters**
   - Port Bucket 1 leaves into `marquee-domain` with fast pure-Rust unit test suites (no DB).
   - Port & split Bucket 2 clients into `marquee-integrations` behind async traits + `HttpResilience` + `http_metadata_cache`.
3. **Phase 3 — Catalog, Quality, Scanner, Importer & Acquisition Core**
   - Implement `CatalogService`, `TargetService` (with atomic rollups), `QualityService` (`CompiledRuleset`), `ScannerService`, `ImportService`, and `AcquisitionService` (`active_download_claims` + state machine + CDH + RSS + Sweep + Delay Profiles).
   - Add core integration tests covering both SQLite and PostgreSQL.
4. **Phase 4 — Thin `/api/v1` Completion & `marquee-arr-v3`**
   - Complete all `/api/v1/*` handlers with 100% `utoipa` OpenAPI annotations.
   - Build `marquee-arr-v3` with `ArrScope::{Unified, Radarr, Sonarr, Library(LibraryId)}` and port/expand Arr integration tests (Recyclarr, Profilarr, Seerr, Bazarr, Maintainerr).
5. **Phase 5 — Rewire `ui/src/` & End-to-End Verification**
   - Port `ui/` into `marquee-v2`, generate `ui/src/api/schema.d.ts`, extract `ui/src/api/*` clients, rewire the ~250 API call sites.
   - Pass full verification: `i18n:check`, `typecheck`, `ui test`, `ui build`, `cargo clippy --all-targets -- -D warnings`, and `cargo test` (SQLite + PostgreSQL).
