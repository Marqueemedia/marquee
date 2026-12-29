# Marquee v3.0 — Lifecycle & Storage Retention Technical Specification (`retention/`)

> **Status:** Approved Design (Decisions Locked In — Milestone `v3.0-M3`)  
> **Parent Blueprint:** [`V3_DESIGN.md`](./V3_DESIGN.md) · **Baseline:** [`AGENTS.md`](../AGENTS.md) · [`EXTERNAL_API_REFERENCE.md`](./EXTERNAL_API_REFERENCE.md)

> [!IMPORTANT]
> **Goal:** Replace **Maintainerr + Janitorr** natively inside Marquee v3.0 as a strictly **1-way `retention/` sidecar**, eliminating 4-service HTTP polling races while unlocking capabilities neither tool can do cleanly: **multi-version 4K → 1080p tiered downgrades**, **disk-watermark auto-reclamation**, **active-seed & watchlist protection**, and **seamless re-request unlocking**.
>
> **Locked Product Decisions:**
> 1. **Direct Media Servers Only (No Tautulli in v3.0):** Poll direct **Plex, Jellyfin, Emby, and Silo** APIs out of the box (keeping `media_watch_state` source-agnostic so external history adapters remain easy if ever demanded in `v3.1+`).
> 2. **"Watchlist or Play = Rescue" (Zero Snooze Clutter):** Skip web-only user snooze buttons/quotas. Family members rescue a *Leaving Soon* item right from their TV remote by **playing it** or **adding it to their Watchlist** (Plex/Trakt/MDBList/Marquee), while Admins/Moderators get a 1-click **"Keep Permanently"** (`keep` tag) button.
> 3. **Ghost-Free Post-Prune Library State:** Pruning **Movies** (and **Ended TV** full-series prunes) moves files to the Recycle Bin, removes the `version_target` cleanly from the active Library (zero `"0-file / Missing"` ghost cards), logs `retention_history`, writes `import_exclusions` (`source = 'retention'`), and transitions fulfilled `media_requests` to `RequestStatus::Archived` so future re-requests work like new. For **Ongoing TV Series** (or partial season/rolling-window prunes), Marquee keeps the series target in the Library and unmonitors the pruned seasons/episodes.

---

## 1. End-to-End Lifecycle & Fail-Closed Safety Pipeline

```mermaid
flowchart TD
    SYNC["Watch Sync Job (Plex / Jellyfin / Emby / Silo)"] --> GATE{"5 Fail-Closed Safety Gates Pass?"}
    GATE -- "No (Stale Sync, Unmounted NAS, or Blast-Radius Trip)" --> HALT["Abort Run + Raise Health Warning (0 Deletions)"]
    GATE -- "Yes" --> EVAL["Evaluate Rules (Scheduled or Disk-Watermark Trigger)"]
    EVAL -- "dry_run = true" --> PREVIEW["ReadDb Preview Report Only"]
    EVAL -- "dry_run = false" --> STAGE["Stage into retention_candidates ('Leaving Soon' Grace Window)"]
    STAGE --> GRACE{"Played, Added to Watchlist, or Tagged 'keep' During Grace?"}
    GRACE -- "Yes" --> CLEAR["Auto-Rescue & Remove from Leaving Soon"]
    GRACE -- "No (Grace Expired)" --> ACT{"Rule Action Kind"}
    ACT -- "DowngradeToSibling" --> DOWN["Ensure 1080p Sibling Imported -> Retire 4K Target to Recycle Bin"]
    ACT -- "PruneTarget" --> PRUNE["Recycle Files + Remove Movie/Ended Target + Archive Request + Retention Exclusion"]
    ACT -- "RollingSeriesWindow" --> ROLL["Recycle Watched/Old Episodes & Unmonitor Pruned Seasons (Keep Ongoing Series)"]
```

---

## 2. External Watch-Activity & Active-Session APIs

Every media-server call stays strictly inside `crates/marquee-integrations/src/media_servers/` behind `MediaServerCapabilities::supports_watch_activity`, using `HttpClientFactory::get_or_build_no_redirects` and `HttpResilience`.

### 2.1 Direct Media Server Contracts & User Identity Mapping

| Server | Exact Endpoints & Query Strategy | Multi-User Mapping & Edge-Case Handling |
| :--- | :--- | :--- |
| **Plex Media Server (PMS)** | 1. **Live Sessions:** `GET /status/sessions` (`X-Plex-Token` header) → active `ratingKey` / `grandparentRatingKey` guard<br>2. **Multi-User History:** `GET /status/sessions/history/all?sort=viewedAt:desc&viewedAt>={watermark_epoch}` (stream/bounded parse stopping at `watermark_epoch`)<br>3. **Section Reconciliation (Daily):** `GET /library/sections/{id}/all?type={1\|2\|4}&includeGuids=1&X-Plex-Container-Start={n}&X-Plex-Container-Size=200` + `GET /accounts` | • `/status/sessions/history/all` captures plays for **all** shared & managed users (`accountID`, `viewedAt`), mapped to Marquee `UserId` via a read-only Core `ExternalAuthService::resolve_users_by_provider_identities` batch contract (never querying `user_identities` directly inside `retention/`) + PMS `/accounts` ID/username map.<br>• Daily section scan maps `ratingKey ↔ tmdb/tvdb/imdb` GUIDs and captures Admin `viewCount`/`viewOffset` (catching manual *"Mark as Played"* & in-progress `viewOffset > 0`).<br>• **Never Use:** `?X-Plex-Token=` in URL query strings or `emptyTrash` ([`EXTERNAL_API_REFERENCE.md`](./EXTERNAL_API_REFERENCE.md)). |
| **Jellyfin & Emby** | 1. **Live Sessions:** `GET /Sessions` (`NowPlayingItem`)<br>2. **Users:** `GET /Users` → active `jf_user_id` list<br>3. **Played & In-Progress Items:** `GET /Users/{jf_user_id}/Items?Recursive=true&IncludeItemTypes=Movie,Episode&Filters=IsPlayed&Fields=ProviderIds,Path,UserData&StartIndex={n}&Limit=500` + `Filters=IsResumable` | • Authenticates exclusively via `Authorization: MediaBrowser ...` ([`jellyfin.rs`](../crates/marquee-integrations/src/media_servers/jellyfin.rs)).<br>• `UserData.Played` + `LastPlayedDate` + `PlayedPercentage` natively covers **both** streamed plays and manual *"Mark Played"* ticks for **every** server user.<br>• Correlates `jf_user_id` → Marquee `UserId` via `ExternalAuthService::resolve_users_by_provider_identities` (`provider = 'jellyfin'`). |
| **Silo Media Server** | 1. **Live & Historical Watch State:** Native `:8090` `/api/v2/` playback/watch-history cursor endpoints (`X-API-Key: sa_...`) | • Targets primary `:8090` `/api/v2/` contract (`ExternalAuthService` `provider = 'silo'`); never `:8096` Jellyfin-compat port. |

---

## 3. Five Fail-Closed Anti-Purge Safety Gates

Maintainerr's #1 failure mode is an offline watch database or dropped NFS/SMB mount making every movie look "unwatched" and triggering a mass purge. Marquee enforces **5 non-bypassable runtime gates** before staging or deleting anything:

1. **Watch-Sync Freshness Gate:** Any rule referencing watch predicates (`unwatched`, `watched_by_*`, `days_since_last_watched`, `abandoned`) **refuses to run** unless *every* enabled watch-tracking server completed an un-truncated, error-free sync within `max_watch_sync_staleness_hours` (default `24h`).
2. **Root-Folder Mount & Read-Only Gate:** Verifies `read_only_mode == false` and probes the target's root folder on disk (must exist, be canonicalizable, and contain entries—matching `rc.30` scanner NAS-unmount protection).
3. **Active Stream & In-Progress Guard:** Never stages or prunes a movie (or any episode/season of a series) that is currently streaming (`GET /status/sessions` / `/Sessions`) or has an `in_progress = true` (`viewOffset > 0` / `IsResumable`) marker within the last `30` days.
4. **Seeding & H&R Protection Guard:** By default (`respect_active_seeding = true`), never deletes a `media_file` linked to an `ImportedSeeding` torrent (`tracked_downloads.state = 'imported_seeding'`) when hardlinked (`nlink == 1` non-hardlinked library copies are safe; `nlink > 1` hardlinks wait until seeding finishes or only unlink the library hardlink leaving the download-dir inode intact).
   - *POSIX hardlink accounting:* Unlinking a hardlinked library file (`nlink == 2 → 1`) frees `0` disk bytes while the torrent is still seeding, so `disk_watermark` rules skip `nlink > 1` files automatically when computing reclaimable disk bytes.
5. **Blast-Radius Circuit Breaker:** Caps newly staged/pruned targets per evaluation run (`max_candidates_per_run = 50`, `max_library_percent_per_run = 10%`). Exceeding the cap halts the rule, emits a `/system/health` alert + Admin notification, and touches **zero** files.

---

## 4. Rule Engine: 4 Smart Presets + Composable Conditions (`marquee-domain/src/retention/`)

### 4.1 One-Click Smart Presets (Simple Mode)
1. **Watched Request Cleanup:** Requested movies/seasons watched by their requester `>= 30` days ago, not on any other user's watchlist, `14-day` Leaving Soon grace.
2. **4K → 1080p Tiered Storage Downgrade *(Unique to Marquee)*:** `30` days after playback (or `90` days unwatched), retire the `4K` `version_target` while keeping (or auto-acquiring) a `1080p` sibling `version_target`.
3. **Stale Unwatched Backlog:** Imported `>= 180` days ago, `0` plays across all users, not requested in the last `90` days, not on any active watchlist.
4. **Rolling Ongoing / Daily Series Window:** For tagged talk/news/daily/reality shows, keep only the newest `N` episodes (or prune watched seasons `>= 14` days after completion).

### 4.2 Advanced Predicate Matrix & Disk-Watermark Trigger
- **Trigger Modes:**
  - `Scheduled` — Runs daily (default `03:30` local/UTC schedule).
  - `DiskWatermark` — Sleeps until a monitored root folder drops below `trigger_free_gb` (e.g., `< 200 GB free`), then stages/prunes matching candidates ordered by `(priority_weight, oldest_watched_first, reclaimable_bytes DESC)` just until projected free space reaches `target_free_gb` (e.g., `500 GB free`).
- **Predicates (AND/OR Condition Groups):**
  - *Scope:* `library_ids`, `media_types`, `quality_profile_ids`, `include_tag_ids`, `exclude_tag_ids` (built-in `keep` tag seeded/selectable).
  - *Watch:* `total_plays == 0`, `days_since_last_watch >= N`, `watched_by_requester` (`AllRequesters` | `AnyRequester` | `UnrequestedOnly`), `series_abandoned_days >= N` (user watched `>= 1` ep, `< 100%` complete, `0` plays in `N` days).
  - *Provenance & Metadata:* `imported_days_ago >= N`, `released_days_ago >= N`, `was_requested` (`bool`), `requested_by_role_ids`, `on_any_user_watchlist` (default `exclude`), `imdb_rating_below`, `size_gb_above`, `series_ended_only` (`bool`).

---

## 5. Execution Actions & Cross-Sidecar Seams

### 5.1 Multi-Version `DowngradeToSibling` (Zero-Gap Replacement)
- **Case A — Lower-Tier Sibling Already Exists (`file_count > 0`):** Once `grace_days` expires, moves only the high-tier `version_target` (e.g., `4K Remux`) files to [`recycle_bin.rs`](../crates/marquee-core/src/media_fs/recycle_bin.rs) and deletes/unmonitors the `4K` target. The `1080p` target remains untouched.
- **Case B — Auto-Acquire Lower Tier Before Retiring (`ensure_sibling_profile_id`):** When entering `leaving_soon` (or at grace expiry), creates a sibling `version_target` in the designated `1080p` library/profile and enqueues `target_search`, setting candidate state to `awaiting_downgrade_import`. **The 4K file is never deleted until `TargetLifecycleHook::on_target_changed_tx` confirms the 1080p sibling has `file_count > 0`.**

### 5.2 Zero-Coupling `requests/`, `watchlist/` & `import_lists/` Seams (`sidecar_boundaries.rs` Safe)
In [`requests/service/mod.rs`](../crates/marquee-core/src/requests/service/mod.rs), `ensure_no_conflict_or_already_available_tx` currently blocks new requests whenever an existing `media_requests` row has `status = 'available'`. To keep `retention/` a strictly 1-way sidecar with **zero sidecar-to-sidecar imports**:
- **`RequestStatus::Archived` via Existing `TargetLifecycleHook`:** Add `RequestStatus::Archived` (excluded from active duplicate checks in `ensure_no_conflict_or_already_available_tx` while preserving audit history), and extend `RequestService`'s existing `TargetLifecycleHook::before_target_deleted_tx` ([`requests/reconcile.rs`](../crates/marquee-core/src/requests/reconcile.rs)) so deleting a target transitions linked `available` / `partially_available` requests to `archived` whenever no remaining sibling target satisfies the requested profile.
  1. `retention/` simply calls Core `TargetService::delete_target` — `requests/` archives fulfilled requests automatically via `TargetLifecycleHook` (fixing re-requests after manual operator target deletions too, with zero `retention → requests` coupling).
  2. `retention/` optionally writes an `import_exclusions` row (`source = 'retention'`) via Core `CatalogService` / `LibraryService` so automated `import_lists` don't immediately re-download the pruned movie on the next hourly sync—while an explicit manual user request or manual target add clears `'retention'` exclusions.
- **Read-Only Watchlist Lookup Trait:** `on_any_user_watchlist` and Watchlist Rescue query watchlist presence through a narrow read-only `WatchlistLookup` trait injected at `AppRuntime` composition (never importing `user_watchlist_items` directly inside `retention/`).

### 5.3 "Leaving Soon" Experience & Watchlist Rescue
- **Native UI & Notification Digest:** Staged items appear in a **"Leaving Soon"** shelf on Marquee's Dashboard/Discover (with countdown badge *"Leaves in 6 days"*) plus optional requester/channel notifications—keeping Marquee strictly read + targeted-refresh against Plex/Jellyfin without mutating server collections.
- **TV-Remote-Friendly Rescue Policy (Zero Snooze State Machine):**
  - *Auto-Rescue on Play or Watchlist:* Starting playback or clicking **"Add to Watchlist"** in Plex, Jellyfin, Trakt, MDBList, or Marquee during the grace window automatically clears the item from `retention_candidates`. Once watched and removed from the watchlist later, normal lifecycle rules apply again.
  - *1-Click Admin Keep:* Staff holding `library.manage` (or `requests.manage`) can click **"Keep Permanently"** on any Leaving Soon card, atomically applying the `keep` exclusion tag and removing the candidate.
- **Ghost-Free Library Cleanup Semantics:**
  - **Movies & Full Ended Series (`prune_target` default):** Moves files to the Recycle Bin and **deletes the `version_target` row** from the active Library so users never accumulate hundreds of `"0 files / Missing"` ghost cards (with an optional advanced toggle `keep_unmonitored_target: bool`, default `false`).
  - **Ongoing TV Series & Season/Episode Rolling Windows:** Keeps the `version_target` in the Library so future seasons continue grabbing automatically, and simply **unmonitors** the pruned seasons/episodes after moving their files to the Recycle Bin.

---

## 6. Database Schema (Dual SQLite + PostgreSQL Parity — 5 Tables)

1. **`media_watch_state`**
   - `id` (`BIGINT` PK), `server_id` (FK `media_servers(id) ON DELETE CASCADE`), `media_item_id` (FK `media_items(id) ON DELETE CASCADE`), `episode_id` (nullable FK `episodes(id) ON DELETE CASCADE`), `episode_scope_key` (`BIGINT NOT NULL DEFAULT 0` — `0` for movies, `episode_id` for episodes so SQLite & PG `UNIQUE(server_id, external_account_key, media_item_id, episode_scope_key)` behaves identically without `NULL` uniqueness drift), `user_id` (nullable UUID FK `users(id) ON DELETE SET NULL`), `external_account_key` (`VARCHAR(128)`), `play_count` (`i32`), `in_progress` (`bool`), `last_watched_at` (`TIMESTAMPTZ`), `updated_at` (`TIMESTAMPTZ`).
2. **`media_watch_sync_cursors`**
   - `source_key` (`VARCHAR(128)` PK, e.g. `"server:1"`, kept source-agnostic for future extensibility), `last_history_epoch` (`Option<i64>`), `last_full_reconcile_at` (`Option<TIMESTAMPTZ>`), `last_sync_at` (`Option<TIMESTAMPTZ>`), `last_sync_ok` (`bool`), `last_error` (`Option<TEXT>`).
3. **`retention_rules`**
   - `id`, `name` (UNIQUE), `enabled`, `dry_run` (default `true`), `priority`, `trigger_mode` (`CHECK IN ('scheduled','disk_watermark')`), `trigger_free_gb`, `target_free_gb`, `grace_days` (`0..=90`, default `14`), `scope_json`, `conditions_json`, `action_kind` (`CHECK IN ('prune_target','downgrade_to_sibling','rolling_series_window')`), `keep_unmonitored_target` (`bool`, default `false`), `action_config_json`, `add_import_exclusion` (`bool`, default `true`), `respect_active_seeding` (`bool`, default `true`), `created_at`, `updated_at`.
4. **`retention_candidates`**
   - `id`, `rule_id` (FK CASCADE), `media_item_id` (FK CASCADE), `version_target_id` (FK CASCADE), `season_number` (nullable `i32`), `episode_id` (nullable FK CASCADE), `state` (`CHECK IN ('leaving_soon','awaiting_downgrade_import','executing')`), `matched_reason_json`, `reclaimable_bytes` (`i64`), `hardlinked_seeding` (`bool`), `staged_at`, `scheduled_action_at`, `replacement_target_id` (nullable FK `version_targets(id) ON DELETE SET NULL`).
5. **`retention_history`**
   - `id`, `rule_id` (nullable FK `ON DELETE SET NULL`), `rule_name`, `media_item_id` (nullable FK `ON DELETE SET NULL`), `title`, `media_type`, `action_kind`, `freed_bytes` (`i64`), `files_recycled` (`i32`), `details_json`, `executed_at`.

- **Config Backup & Slice Manifest Parity:** Register `retention/` in `SIDECAR_DIRS`, its 5 tables in `SIDECAR_ENTITIES`, `retention_rules` in [`system/backups/`](../crates/marquee-core/src/system/backups/mod.rs) (`archive.rs`, `config_restore.rs`, `validation/mod.rs`), and all new files in `scripts/audit-slices.tsv`.

---

## 7. RBAC, Jobs & 3-Wave Vertical Rollout (`<= 1,500` Non-Test Prod Lines per Wave)

### RBAC & Session Guards
- **Create / Edit / Toggle Live Retention Rules:** `AuthPolicy::SessionAll(&[Permission::SystemSettings, Permission::LibraryDelete])` — API keys rejected; a user without `library.delete` can **never** author or enable an automated file-deletion rule.
- **Dry-Run Preview & History View:** `RequireAll(&[Permission::LibraryView, Permission::SystemSettings])` (`ReadDb` only).
- **Leaving Soon Shelf View:** `RequireAll(&[Permission::LibraryView])`; 1-click **"Keep Permanently"** (`keep` tag) requires `RequireAny(&[Permission::LibraryManage, Permission::RequestsManage])`.

### 3-Wave Implementation Plan
- **Wave R1 (`W6`) — Direct Media Server Watch-Activity Adapters, Cursors & Schema:**
  - `MediaServerClient::fetch_watch_activity` & `fetch_active_sessions` across Plex (`/status/sessions/history/all` + section reconciliation), Jellyfin/Emby (`/Users/{id}/Items`), and Silo (`/api/v2/`).
  - Dual SQLite/PG migration (`media_watch_state`, `media_watch_sync_cursors`, `retention_rules`, `retention_candidates`, `retention_history`) + `watch_activity_sync` scheduled job (`6h`).
- **Wave R2 (`W7`) — Domain Rule Engine, 5 Safety Gates & `ReadDb` Dry-Run Simulator:**
  - `marquee-domain::retention` (4 one-click presets, composable AND/OR evaluator, `nlink` hardlink byte accounting, disk-watermark ranker, blast-radius cap).
  - `retention/` sidecar CRUD, `SessionAll(&[SystemSettings, LibraryDelete])` RBAC guards, and live dry-run preview API.
- **Wave R3 (`W8`) — Leaving Soon Grace Workflow, `DowngradeToSibling`, Ghost-Free Prune & UI:**
  - `retention_evaluate` & `retention_execute` jobs, Recycle Bin execution, ghost-free Movie target removal vs. Ongoing TV season unmonitoring, `RequestStatus::Archived` re-request unlock, `TargetLifecycleHook` zero-gap `awaiting_downgrade_import` handoff, Settings → Retention Rule Builder UI, and Dashboard/Discover **"Leaving Soon"** shelf.
