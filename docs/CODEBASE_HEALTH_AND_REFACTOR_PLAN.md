# Marquee v2.0 — Codebase Health Audit & Methodical Refactoring Plan

**Audit Date:** 2026-12-20  
**Baseline Commit:** `b59e59a` (`develop`)  
**Total Tracked Source:** ~309,266 LOC (`crates/*/src`: 182,969 LOC · `ui/src` non-test: 70,473 LOC · tests: ~55,824 LOC)

---

## 1. Guiding Principles (How We Execute Each Stage)

This is **not** a mechanical file-splitting exercise. Every stage follows a slow, methodical 5-step loop:

1. **Audit & Trace:** Read the target files end-to-end before touching anything. Identify patched-on workarounds, duplicated logic, subtle bugs, race conditions, DB transaction boundaries held across I/O, RBAC/security edge cases, and dead code.
2. **Refactor & Split:** Break monoliths along clean domain/feature seams (small, cohesive modules/components with clear ownership).
3. **Rewrite & Harden:** Clean up inefficient or repeatedly patched logic rather than blindly copying messy code into smaller files. Verify all `AGENTS.md` invariants:
   - Strict 6-crate DAG (`marquee-domain` → `marquee-db`/`marquee-integrations` → `marquee-core` → `marquee-arr-v3` → `marquee-server`).
   - Compile-time `ReadDb` vs `WriteDb` separation; no write transactions held across HTTP or slow disk I/O.
   - Dual SQLite + PostgreSQL compatibility.
   - Zero mutable global state (`OnceLock`); all state owned by `AppRuntime`.
   - `utoipa` OpenAPI + `ui/src/api/schema.d.ts` sync on any API change; mobile-first UI invariants (`390px` & `768px`, no hover-only actions, `text-base sm:text-sm`).
4. **Cover & Verify:** Write or tighten targeted unit/integration tests for every refactored path and every bug discovered. Run full checks (`cargo test`, `cargo clippy`, `npm run typecheck`, `vitest`).
5. **Log & Advance:** Record findings, bugs fixed, and line-count reductions in the **Progress Tracker** below before starting the next stage.

---

## 2. Stage Progress Tracker

| Stage | Focus Area | Status | Bugs Found / Fixed | Notes |
|---|---|---|---|---|
| **Stage 1A** | Requests & Policies (Backend + `routes/requests/` split) | `[x]` Done | **6 fixed** | Split `routes/requests.rs` (2,031 L) into 7 files; extracted `options.rs`; fixed N+1 in `list_user_policies`, double scan in `summary`, multi-target Series availability, `retry_request` season reset, `fulfill.rs` lock/error propagation, and `/account/mdblist/sync` link guard |
| **Stage 1B** | Invites & Plex Onboarding (`invites/service.rs` + `external_auth/grants.rs`) | `[x]` Done | **5 fixed** | Split `invites/service.rs` (1,325 L) → `service.rs` + `redeem.rs` and `external_auth/grants.rs` (1,067 L) → `discovery.rs` + `grants.rs`; fixed `revoke_invite` anti-escalation gap, OAuth token leak on identity reassignment, per-invite advisory locks, `updated_at` on Plex-targeted local signup, and 3→1 discovery settings query |
| **Stage 2** | Requests & Auth Settings (Frontend) | `[x]` Done | **5 fixed** | Split `RequestsSettingsView.vue` (1,389 L → 451 L) into 6 modules and `AuthSettingsView.vue` (855 L → 319 L) + `useAuthSettings.ts`; fixed 5× per-row profile recompute, partial-failure Add User modal lockup, missing `:disabled` on defaults checkboxes, write-permission button guards, and OIDC/Forward-Auth failed-save rollback |
| **Stage 3** | Acquisition CDH (`cdh/cycle.rs`) | `[x]` Done | **4 fixed** | Split `cdh/cycle.rs` (4,037 L) into 5 prod modules (284–664 L) + `cycle_tests.rs`; unified 8× duplicated failed-download client removal, optimized `has_non_terminal_sibling_for_external_id` to `select_only`, reduced `record_client_poll_status` from 2 queries to 1, eliminated duplicate client adapter builds |
| **Stage 4** | Search, Target CRUD & Relocation | `[x]` Done | **7 fixed** | Split `target_search.rs` (+ `query_and_rank.rs`), `targets/crud.rs` (+ `bulk.rs`, `delete.rs`), and `targets/relocation.rs` (+ `relocation_disk.rs`); fixed Stage 1 spiderweb bug (`DomainEvent::RequestUpdated` on `ReplaceExisting`), batched N×M tag ops & deduped events in `bulk_update_targets`, eliminated double routing eval in `update_target`, replaced N+1 `find_by_id`+`update` in `commit_move_tx`, deduplicated fallback searches & disk rollback/backup staging |
| **Stage 5** | Arr v3 Activity Bridge (`marquee-arr-v3/src/activity.rs`) | `[x]` Done | **5 fixed** | Split `activity.rs` (3,216 L) into 8 modules under `activity/`; decomposed 607 L `run_command` by command family; fixed `scoped_library_id` bypass in 6 search/refresh commands, `rename_preview` `movieId=0` parsing bug, Radarr `episodeIds` 20-page history scan, O(N×M) `delete_queue_bulk` lookup, and 8× duplicated command enqueue boilerplate |
| **Stage 6A** | Catalog Refresh, Media Items & `routes/media/catalog.rs` | `[x]` Done | **5 fixed** | Split `catalog/refresh.rs` (1,684 L, 1,100 L fn) into 4 files under `refresh/`; split `media_items.rs` (+ `media_queries.rs`) and `routes/media/catalog.rs` into 4 files; fixed `request_media` wrong-media-type & `is_default` library fallback + blank `folder_path`, batched N+1 `apply_imdb_ratings` & `list_imdb_rating_targets`, replaced per-row `collection_parts` updates with `update_many`, unified rematch merge & media field updates |
| **Stage 6B** | Library Scanner (`scanner/library_scan.rs`) & Browse Read Models (`read_models/browse.rs`) | `[x]` Done | **5 optimized / hardened** | Split `read_models/browse.rs` (1,534 L, 761 L `browse`) into `browse/{mod,filters,facets}.rs`; split `scanner/library_scan.rs` (2,343 L) into `library_scan.rs` + `scan_indexing.rs` + `tmdb_match.rs`; parallelized 7 facet queries via `tokio::try_join!`, parallelized TMDB season episode fetching (6-way semaphore), hoisted `default_episode_ordering` into scan context, converted 6 full-model scanner queries to `select_only`, and deduplicated browse filter normalization/intersection |
| **Checkpoint 1–6** | Spiderweb Resolution & `AGENTS.md` Section 3 Doc Backfill | `[x]` Done | **3 fixed, 2 verified** | Batched N+1 lookups in `watchlist/mdblist_sync.rs`, extracted shared Plex PIN/user helpers in `external_auth/plex.rs` reused by `invites/redeem.rs`, emitted `DomainEvent::RequestUpdated` on `targets/delete.rs`, verified `discover_lookup.rs` & `cdh/{manual_import,queue}.rs`, and backfilled `//!`/`///` + JSDoc headers across Stages 1–6 |
| **Stage 7A** | Metadata Providers (`tmdb.rs` + `anime.rs`) | `[x]` Done | **4 unified / hardened** | Split `tmdb.rs` (2,562 L) into `tmdb/{mod,dto,movies,tv,discover}.rs` and `anime.rs` (1,757 L) into `anime/{mod,dto,correlate,sources}.rs` with `AGENTS.md` Section 3 `//!`/`///` docs; unified 6× 404-tolerant GETs into `get_json_opt`, unified 3× `/find` lookups & 3× compact-search merges, unified AniList GraphQL POSTs, and added specials correlation regression test |
| **Stage 7B** | Quality Sync Pipeline (`integrations/quality_sync/sync.rs` + `core/quality/sync.rs`) | `[x]` Done | **2 unified / hardened** | Split `integrations/quality_sync/sync.rs` (2,431 L) into `sync/{mod,dto,fetch,mapper}.rs` and `core/quality/sync.rs` (1,728 L) into `sync/{mod,prefilter,apply}.rs` with `AGENTS.md` Section 3 `//!`/`///` docs; unified duplicated GitHub HEAD ETag probing (`check_or_fetch_github_head_etag`) and chunked `collect_recompute_profile_ids_in_tx` (`500` + `select_only`) |
| **Stage 7C** | Indexers & Download Payloads (`indexers/client.rs` + `downloads/mod.rs` + 7 client headers) | `[x]` Done | **2 unified / migrated** | Split `indexers/client.rs` (1,638 L) into `client/{mod,query,xml}.rs` and `downloads/mod.rs` (1,439 L) into `mod.rs` + `{payload,infohash,path_mapping}.rs`; unified torrent/NZB prefetch (`prefetch_payload_bytes`), migrated all `acquisition/` `is_blackhole` branches to `ClientCapabilities` & `client_external_ids_match`, and added `//!` API/quirk headers to all 7 client adapters |
| **Stage 8** | Remaining Frontend Monoliths (`GlobalSearch`, `MassEdit`, `Discover`, `MediaDetail`, `useAddMediaRouting`, `Dashboard`) | `[x]` Done | **2 hardened / deduped** | Split all 6 remaining frontend monoliths into focused composables & subcomponents (`useGlobalSearch.ts`, `GlobalSearchResultsDropdown.vue`, `useMassEditRouting.ts`, `MassEditRoutingPreview.vue`, `useDiscoverShelves.ts`, `DiscoverPosterCard.vue`, `DiscoverShelfSection.vue`, `addMediaRoutingHelpers.ts`, `useMediaWatchlist.ts`, `MediaDetailStatusBanners.vue`, `useDashboardData.ts`) with `AGENTS.md` Section 3 JSDoc headers; hardened `GlobalSearch` against stale route-transition requests & unified Discover grid/rail cards |
| **Stage 9** | Oversized Integration Test Suites | `[x]` Done | **8 suites split** | Split all 6 oversized Rust integration suites (24.9k L → 16 domain submodules + 6 shared fixture `mod.rs` files within existing Cargo binaries) and both oversized UI specs (`library-view.spec.ts` → +`mass-edit-and-inspector.spec.ts`, `media-detail-view.spec.ts` → +`media-detail-tv-and-actions.spec.ts`); verified 111/111 `marquee-core` + 10/10 `arr_v3_ecosystem` + 22/22 UI specs (170/170 tests) + `clippy -D warnings` (0 warnings) |

---

## 3. Baseline Audit Findings

### 3.1 Largest Rust Production Files

| Total LOC | Prod LOC | Inline Tests | Fns | Largest Fn (LOC) | File |
|---:|---:|---:|---:|---:|---|
| 4,037 | 2,457 | 1,580 | 23 | 637 (`import_completed_tracked_download`) | `crates/marquee-core/src/acquisition/cdh/cycle.rs` |
| 3,279 | 3,279 | 0 | — | — | `crates/marquee-db/src/migration/m20260101_000001_v2_initial.rs` *(squashed migration — leave as-is)* |
| 3,216 | 3,152 | 64 | 55 | 607 (`run_command`) | `crates/marquee-arr-v3/src/activity.rs` |
| 2,562 | 2,382 | 180 | 49 | 282 (`episode_group_type_label`) | `crates/marquee-integrations/src/metadata/tmdb.rs` |
| 2,431 | 2,222 | 209 | 43 | 319 (`fetch_sync_bundle`) | `crates/marquee-integrations/src/quality_sync/sync.rs` |
| 2,343 | 2,098 | 245 | 31 | 232 (`scan_library_with_progress`) | `crates/marquee-core/src/scanner/library_scan.rs` |
| 2,031 | 2,031 | 0 | 62 | 85 (`from`) | `crates/marquee-server/src/routes/requests.rs` |
| 1,879 | 1,608 | 271 | 17 | 283 (`bulk_update_targets`) | `crates/marquee-core/src/targets/crud.rs` |
| 1,757 | 1,480 | 277 | 41 | 243 (`correlate_anime_episodes_detailed`) | `crates/marquee-integrations/src/metadata/anime.rs` |
| 1,728 | 1,433 | 295 | 28 | 352 (`prefilter_sync_bundle_on_read`) | `crates/marquee-core/src/quality/sync.rs` |
| 1,684 | 1,365 | 319 | 9 | **1,100** (`refresh_or_rematch_inner`) | `crates/marquee-core/src/catalog/refresh.rs` |
| 1,638 | 1,538 | 100 | 34 | 289 (`search_indexer_inner`) | `crates/marquee-integrations/src/indexers/client.rs` |
| 1,581 | 1,365 | 216 | 12 | 251 (`list_items`) | `crates/marquee-core/src/catalog/media_items.rs` |
| 1,538 | 1,538 | 0 | 16 | 406 (`create_request`) | `crates/marquee-core/src/requests/service.rs` |
| 1,534 | 1,479 | 55 | 13 | **761** (`browse`) | `crates/marquee-core/src/read_models/browse.rs` |
| 1,519 | 1,457 | 62 | 16 | 311 (`transfer_target_files_on_disk`) | `crates/marquee-core/src/targets/relocation.rs` |
| 1,501 | 1,501 | 0 | 28 | 253 (`request_media`) | `crates/marquee-server/src/routes/media/catalog.rs` |
| 1,477 | 1,340 | 137 | 20 | 244 (`apply_backup_snapshot`) | `crates/marquee-core/src/system/backups.rs` |
| 1,439 | 1,345 | 94 | 46 | 138 (`resolve_torrent_payload_with_proxy`) | `crates/marquee-integrations/src/downloads/mod.rs` |
| 1,416 | 1,021 | 395 | 17 | 244 (`evaluate_routing_rules`) | `crates/marquee-domain/src/routing.rs` |
| 1,409 | 1,409 | 0 | 26 | 162 (`compute_user_quota_conn`) | `crates/marquee-core/src/requests/policy.rs` |
| 1,358 | 1,358 | 0 | 42 | 80 | `crates/marquee-server/src/routes/dashboard.rs` |
| 1,356 | 1,117 | 239 | 7 | 274 (`search_target_with_query`) | `crates/marquee-core/src/acquisition/search/target_search.rs` |
| 1,325 | 1,325 | 0 | 16 | 308 (`create_invite`) | `crates/marquee-core/src/invites/service.rs` |
| 1,067 | 1,053 | 14 | 10 | 254 (`grant_external_user_access`) | `crates/marquee-core/src/external_auth/grants.rs` |

### 3.2 Largest Frontend Production Files

| Total LOC | `<script>` LOC | File |
|---:|---:|---|
| 1,389 | 632 | `ui/src/views/settings/RequestsSettingsView.vue` |
| 987 | 575 | `ui/src/components/shell/GlobalSearch.vue` |
| 870 | 407 | `ui/src/components/library/MassEditModal.vue` |
| 868 | 454 | `ui/src/views/discover/DiscoverView.vue` |
| 855 | 646 | `ui/src/views/settings/AuthSettingsView.vue` |
| 841 | 385 | `ui/src/views/media/MediaDetailView.vue` |
| 804 | — | `ui/src/components/media/add-media/useAddMediaRouting.ts` |
| 791 | 448 | `ui/src/views/dashboard/DashboardView.vue` |
| 778 | 387 | `ui/src/views/settings/QualitySettingsView.vue` |
| 771 | 397 | `ui/src/views/settings/SecuritySettingsView.vue` |
| 755 | 401 | `ui/src/views/settings/SystemSettingsView.vue` |
| 743 | 446 | `ui/src/views/library/LibraryView.vue` |

### 3.3 Highest-Churn / Repeatedly Patched Files (Last 60 Commits)

| Edits | Churn (+/-) | Fix/Security Commits | File | Patch Pattern |
|---:|---|---:|---|---|
| 9 | +1,023 / -155 | 4 | `ui/src/views/discover/DiscoverView.vue` | Carousels, hero click, bookmark overlap, watchlist, import lists |
| 8 | +2,061 / -672 | 5 | `ui/src/views/settings/RequestsSettingsView.vue` | Rewritten repeatedly for requester scoping, Plex import, invites, RBAC |
| 8 | +2,061 / -30 | 3 | `crates/marquee-server/src/routes/requests.rs` | New endpoints bolted on across 6 distinct domains |
| 7 | +1,421 / -65 | 4 | `crates/marquee-core/src/acquisition/search/target_search.rs` | Query sanitization, language handling, season packs, delay profiles |
| 6 | +1,910 / -31 | 2 | `crates/marquee-core/src/targets/crud.rs` | Default libraries, custom labels, routing/audit fixes |
| 6 | +1,556 / -37 | 2 | `crates/marquee-core/src/targets/relocation.rs` | Seed relocation, delay profiles, empty directory pruning |
| 6 | +1,451 / -42 | 3 | `crates/marquee-core/src/requests/policy.rs` | Policy boundaries, anti-escalation, quota enforcement |
| 6 | +1,351 / -26 | 4 | `crates/marquee-core/src/invites/service.rs` | Repeated RBAC/anti-escalation hardening, Plex-targeted invites |
| 6 | +1,177 / -110 | 4 | `crates/marquee-core/src/external_auth/grants.rs` | Plex Auth vs Media Server token isolation, discovery client ID, Home users |
| 6 | +1,224 / -66 | 4 | `crates/marquee-server/src/routes/media_management.rs` | Bulk organize, naming, audit fixes |

### 3.4 Oversized Test Files

| LOC | Recent Edits | File |
|---:|---:|---|
| 6,322 | 8 | `crates/marquee-core/tests/integration/acquisition.rs` |
| 4,555 | — | `crates/marquee-core/tests/integration/catalog_quality_targets.rs` |
| 4,181 | 8 | `crates/marquee-core/tests/integration/services_and_read_models.rs` |
| 3,501 | — | `crates/marquee-core/tests/integration/scanner_and_importer.rs` |
| 3,379 | — | `crates/marquee-server/tests/integration/arr_v3_ecosystem.rs` |
| 2,613 | 10 | `crates/marquee-core/tests/integration/requests_and_watchlist.rs` |
| 1,832 | 8 | `ui/src/__tests__/library-view.spec.ts` |
| 1,832 | — | `ui/src/__tests__/media-detail-view.spec.ts` |

---

## 4. Detailed Stage-by-Stage Plan

### Stage 1A — Requests & Policies (Backend) — ✅ Completed
**Completed Changes:**
- Split `crates/marquee-server/src/routes/requests.rs` (2,031 L) into `crates/marquee-server/src/routes/requests/`: `mod.rs` (122 L), `dto.rs` (729 L), `handlers.rs` (409 L), `policies.rs` (366 L), `account_links.rs` (259 L), `watchlist.rs` (158 L), `invites.rs` (113 L).
- Extracted `crates/marquee-core/src/requests/options.rs` (328 L) out of `service.rs` (reduced from 1,538 L → 1,301 L).
- Deduplicated `validate_and_dedup_role_grants` / `validate_and_dedup_user_overrides`, `update_settings` quota checks, `update_request_seasons_status_tx`, `validate_target_library_tx`, and extracted `ensure_actor_can_grant_policy_privileges` (ready for Stage 1B).

**Bugs & Performance Issues Fixed:**
- [x] **N+1 query explosion in `list_user_policies` (`policy.rs`):** Replaced per-user `load_principal_conn` + `compute_user_quota_conn` loop (~6N queries) with O(1) batched `ReadDb` queries sharing the pure `compute_quota_usage_from_recent` helper.
- [x] **Double full-table scan in `GET /requests/summary` (`service.rs`):** Replaced two full-row `media_requests` scans with a single `select_only((status, user_id))` query in `summary_with_mine`.
- [x] **Multi-target Series/Anime availability bug (`options.rs` & `service.rs`):** Replaced `.find(...)` / `.one(tx)` with checking **all** `version_targets` matching `quality_profile_id` so availability on a secondary target is accurately detected and blocks duplicate requests.
- [x] **Swallowed error & missing concurrency guard in `fulfill.rs`:** Propagated `?` from `sync_seasons_and_episodes` instead of `let _ = ...`; added `marquee:req:id:{id}` advisory lock and status guard in both step 4 and the `Failed` catch-all so concurrently cancelled/declined requests cannot be resurrected or overwritten.
- [x] **Unreset season status in `retry_request` (`service.rs`):** Reset `media_request_seasons.status` back to `Approved` alongside the parent request.
- [x] **Missing link guard on `POST /account/mdblist/sync` (`account_links.rs`):** Now checks `link.linked` and returns `400 Bad Request` if MDBList is not linked.
- [x] **Coverage:** Added `stage1a_multi_target_availability_batched_policies_and_summary_parity`; verified 11/11 core tests, HTTP RBAC/CSRF tests, 3/3 OpenAPI tests, and `cargo clippy --tests -- -D warnings`.

---

### Stage 1B — Invites & Plex Onboarding (Backend) — ✅ Completed
**Completed Changes:**
- Split `crates/marquee-core/src/invites/service.rs` (1,325 L) into `service.rs` (678 L, management & preview) + `redeem.rs` (690 L, local & Plex redemption).
- Split `crates/marquee-core/src/external_auth/grants.rs` (1,067 L) into `discovery.rs` (658 L, Plex/Jellyfin user discovery & persisted credentials) + `grants.rs` (392 L, grant/reassign/revoke access).
- Unified anti-escalation across `requests::policy` and `invites` via `ensure_actor_can_grant_policy_privileges` + `actor_can_manage_invite_privileges`; deduplicated `upsert_setting_tx` and `ensure_not_last_admin_if_sole_identity_tx`.

**Bugs & Performance Issues Fixed:**
- [x] **RBAC anti-escalation gap in `revoke_invite` (`invites/service.rs`):** Previously only checked role permissions and skipped `auto_approve` / `unlimited` quota overrides; now enforces full privilege ceiling consistently across `list_invites`, `create_invite`, and `revoke_invite`.
- [x] **OAuth token leak on external identity reassignment (`external_auth/grants.rs`):** Reassigning a `user_identities` row from User A to User B via `mode: "link"` now clears `access_token_enc` and `token_updated_at` so User B never inherits User A's encrypted Plex OAuth token.
- [x] **Per-invite PostgreSQL advisory locks (`invites/service.rs` & `invites/redeem.rs`):** Added `marquee:invite:{id}` advisory locking in `consume_invite_slot_tx` (with re-read) and `revoke_invite` to serialize concurrent redemptions/revocations.
- [x] **Explicit `updated_at` on Plex-targeted local invite signup (`invites/redeem.rs`):** Set `updated_at: Set(now)` and `token_updated_at: Set(None)` consistently with `plex_invite_poll`.
- [x] **Batched Plex discovery credential read (`external_auth/discovery.rs`):** Replaced 3 separate `settings::find_by_id` queries with a single `IN (...)` query.
- [x] **Coverage:** Added `stage1b_revoke_invite_anti_escalation_and_reassignment_clears_oauth_token`; verified 12/12 core requests/invites tests, HTTP tests, unit tests, and `cargo clippy --tests -- -D warnings`.

#### Stage 1 Spiderweb Follow-Up Notes (Cross-Cutting Callers to Review in Later Stages)
Mapped every file outside `requests/`, `invites/`, `external_auth/{discovery,grants}`, and `routes/requests/` that touches Stage 1 tables/invariants:
- **`crates/marquee-core/src/watchlist/mdblist_sync.rs`** *(6 hits)* & **`plex_sync.rs`** *(11 hits)* & **`service.rs`** *(5 hits)*:
  - `mdblist_sync.rs:515` runs an N+1 `media_requests::find().one()` per watchlisted item (whereas `plex_sync.rs:559` batches with `is_in(tmdb_ints)`). Worth batching and aligning with `plex_sync.rs`.
- **`crates/marquee-core/src/external_auth/plex.rs`** *(4 hits)* vs **`invites/redeem.rs`**:
  - Both duplicate Plex OAuth PIN start / poll / `/api/v2/user` HTTP plumbing (`with_plex_headers`, `PlexPinResponseBody`, `PlexPinPollBody`, `PlexUser`). Good candidate to extract a small shared `external_auth/plex_oauth.rs` helper.
- ~~**`crates/marquee-core/src/targets/relocation.rs`** *(5 hits — review in **Stage 4**)*:~~ ✅ **Resolved in Stage 4**
  - `commit_move_tx` now returns reconciled `(MediaRequestId, UserId, RequestStatus)` tuples and `move_target` publishes `DomainEvent::RequestUpdated` for each after commit.
- **`crates/marquee-core/src/read_models/discover_lookup.rs`** *(8 hits — review in **Stage 6**)*:
  - Directly queries `media_requests` for Discover card request badges; verify multi-target availability & status precedence match `requests/options.rs`.
- **`crates/marquee-server/src/routes/auth.rs`** *(4 hits)*:
  - Hosts public invite redemption (`/auth/invites/{code}*`) and Plex/Jellyfin user grant routes; keep in sync with `routes/requests/invites.rs` and `external_auth/{discovery,grants}`.
- **`crates/marquee-core/src/iam/roles.rs`** *(4 hits)*, **`catalog/merge.rs`** *(3 hits)*, **`scanner/target_scan.rs`** *(2 hits)*, **`importer/import_flow.rs`** *(1 hit)*:
  - Cleanly cascade/reconcile `media_requests` and `role_request_*` on role/media lifecycle events; double-check during Stage 6.

---

### Stage 2 — Requests & Auth Settings (Frontend) — ✅ Completed
**Completed Changes:**
- Decomposed `ui/src/views/settings/RequestsSettingsView.vue` (1,389 L → 451 L) into:
  - `ui/src/components/settings/requests/policyHelpers.ts` (149 L)
  - `ui/src/components/settings/requests/RequesterUsersTab.vue` (356 L)
  - `ui/src/components/settings/requests/RequestDefaultsAndRolesTab.vue` (233 L)
  - `ui/src/components/settings/requests/AddRequesterUserModal.vue` (241 L)
  - `ui/src/components/settings/requests/RolePolicyEditorModal.vue` (129 L)
  - `ui/src/components/settings/requests/UserRequestPolicyModal.vue` (190 L)
- Extracted `ui/src/components/settings/auth/useAuthSettings.ts` (710 L) out of `ui/src/views/settings/AuthSettingsView.vue` (855 L → 319 L).

**Bugs & Performance Issues Fixed:**
- [x] **5× redundant `summarizeEffectiveProfiles` per user row (`RequesterUsersTab.vue`):** Precomputed once per visible user via `effectiveProfilesByUserId` computed map instead of rebuilding Maps/Arrays 5× per row per render.
- [x] **Partial-failure lockup in `AddRequesterUserModal.vue`:** When `createUser` succeeds but `putUserRequestPolicy` fails, the modal now closes, refreshes the roster, and surfaces a clear warning instead of leaving the user stuck on a duplicate-username error.
- [x] **Missing `:disabled="!canEditSettings"` on Global Request Defaults checkboxes (`RequestDefaultsAndRolesTab.vue`):** All 4 checkboxes now honor `canEditSettings`.
- [x] **Missing write-permission guards on Edit Access / Edit Policy buttons (`RequesterUsersTab.vue` & `RequestDefaultsAndRolesTab.vue`):** Now gated by `canWritePolicies`.
- [x] **Missing failed-save rollback in `handleSaveOidc` / `handleSaveForward` (`useAuthSettings.ts`):** Now snapshots and restores prior `form` state if `save()` fails, matching `handleSavePlex` and `confirmRemoveSso`.
- [x] **Verification:** `npm run typecheck` (all 3 tsconfigs) passed with 0 errors; **33/33** Vitest tests passed (`requests-and-watchlist.spec.ts`, `settings-system-and-security.spec.ts`, `confirm-dialogs.spec.ts`).

#### Stage 2 Spiderweb Follow-Up Notes
- **`ui/src/components/settings/auth/SsoProviderModal.vue`** (736 L) and **`PlexAuthModal.vue`** (~580 L): Still fairly large modals; worth revisiting in Stage 8 if needed.
- **`ui/src/views/settings/MetadataSettingsView.vue` / `TmdbConfigModal.vue`:** Vitest run noted an unrelated pre-existing prop warning (`initialBaseUrl` undefined on `TmdbConfigModal`) — keep in mind for later UI polish.

---

### Stage 3 — Acquisition CDH (`cdh/cycle.rs`) — ✅ Completed
**Completed Changes:**
- Split `crates/marquee-core/src/acquisition/cdh/cycle.rs` (4,037 L) into 6 focused files under `crates/marquee-core/src/acquisition/cdh/`:
  - `cycle.rs` (597 L — main `process_completed_downloads` orchestrator)
  - `polling.rs` (284 L — queue polling, external ID matching, vanish grace)
  - `hygiene.rs` (314 L — stall/slow classification, active torrent hygiene, packed archive handling)
  - `transitions.rs` (664 L — CAS state transitions, sibling checks, unified failed removal, claim heartbeats, unpack wait, import retry, fallback search)
  - `import_exec.rs` (657 L — pre-import relocation helper, output discovery, import loop, post-import seeding/cross-seed)
  - `cycle_tests.rs` (1,584 L — all 13 unit tests)

**Inefficiencies & Cleanup Items Fixed:**
- [x] **Eliminated 8× copy-pasted failed-download client removal block (`transitions.rs`):** Unified into `try_remove_failed_from_client` enforcing Read-Only Safe Mode, `remove_failed`, and sibling protection in one place, and reusing an already-built `DownloadClient` adapter where available.
- [x] **Optimized `has_non_terminal_sibling_for_external_id` (`transitions.rs`):** Switched from loading full `tracked_downloads::Model` rows to `select_only().column(Column::ExternalId)`.
- [x] **Optimized `record_client_poll_status` (`polling.rs`):** Replaced 2-query `find_by_id` + `update` with a single `update_many`.
- [x] **Extracted `maybe_relocate_before_import` and `heartbeat_and_release_claims` (`import_exec.rs`, `transitions.rs`):** Removed duplicated heartbeat transactions inside the multi-file import loop.
- [x] **Verification:** **13/13** CDH unit tests passed, **25/25** acquisition integration tests passed, and `cargo clippy -p marquee-core --tests -- -D warnings` passed with 0 warnings.

#### Stage 3 Spiderweb Follow-Up Notes
- **`crates/marquee-core/src/acquisition/cdh/manual_import.rs`** (~950 L) & **`queue.rs`** (~800 L): Share `tracked_downloads` transition/sibling helpers (`transition_simple`, `has_non_terminal_sibling_for_external_id`); worth checking if manual-import cleanup can also reuse `try_remove_failed_from_client`.
- **`crates/marquee-core/src/acquisition/cdh/transitions.rs::try_trigger_fallback_search`:** Calls `auto_search_and_grab_detailed` and updates `pending_delayed_grabs.fallback_triggered`; cross-check with Stage 4 (`target_search.rs` + delay profiles).

---

### Stage 4 — Acquisition Search, Target CRUD & Relocation — ✅ Completed
**Completed Changes:**
- Split `crates/marquee-core/src/acquisition/search/target_search.rs` (1,356 L → 986 L) by extracting `crates/marquee-core/src/acquisition/search/query_and_rank.rs` (411 L — `build_search_query_params`, `ProtocolRanking`, `sort_evaluated_releases`, and unit tests) and deduplicating secondary fallback searches into `run_fallback_text_search`.
- Split `crates/marquee-core/src/targets/crud.rs` (1,879 L → 1,244 L incl. 395 L of tests) into:
  - `crates/marquee-core/src/targets/crud.rs` (1,244 L — single-target CRUD, routing suggestion helpers, episode seeding, and unit tests)
  - `crates/marquee-core/src/targets/bulk.rs` (385 L — `bulk_update_targets` and `recompute_cutoffs_for_profile`)
  - `crates/marquee-core/src/targets/delete.rs` (453 L — `delete_media_item`, `delete_target`, disk deletion collection & execution)
- Split `crates/marquee-core/src/targets/relocation.rs` (1,519 L → 799 L) by extracting `crates/marquee-core/src/targets/relocation_disk.rs` (780 L — sidecar discovery/remapping, destination disambiguation, backup staging, disk transfer & rollback, recursive empty-dir pruning, post-commit cleanup, and unit tests).

**Bugs & Performance Issues Fixed:**
- [x] **Missing `DomainEvent::RequestUpdated` on `ReplaceExisting` target relocation (`relocation.rs` — Stage 1 Spiderweb Bug):** `commit_move_tx` previously discarded `reconcile_requests_for_target_tx`'s return value (`let _ = ...`); it now returns reconciled requests and `move_target` publishes `DomainEvent::RequestUpdated` for each after commit.
- [x] **N×M per-tag SQL loops in `bulk_update_targets` (`targets/bulk.rs`):** Replaced per-target `delete_many` and per-`(target, tag)` single `insert` loops inside the write transaction with chunked batch `delete_many` and chunked `insert_many(...).on_conflict(...).do_nothing()`.
- [x] **Duplicate `DomainEvent::MediaUpdated` SSE broadcasts in `bulk_update_targets` (`targets/bulk.rs`):** Deduplicated `media_item_id`s via `BTreeSet` before publishing events when multiple sibling targets of the same title are bulk-updated together.
- [x] **Redundant routing evaluation on `update_target` (`targets/crud.rs`):** Added `get_target_inner(id, eval_reconcile_routing)` so `update_target` no longer runs `RoutingStage::Reconcile` only to immediately overwrite `detail.routing_suggestion` with `RoutingStage::Retag`.
- [x] **N+1 `find_by_id` + `update` in `commit_move_tx` (`targets/relocation.rs`):** Replaced per-file `find_by_id` + `ActiveModel::update` with a single `media_files::Entity::update_many` per changed `relative_path`.
- [x] **Full-model fetches for ID-only lookups (`targets/bulk.rs`, `targets/delete.rs`):** Switched `recompute_cutoffs_for_profile` and `delete_media_item` target-lock ID queries to `.select_only().column(Column::Id).into_tuple::<i64>()`.
- [x] **Deduplicated fallback text searches & relocation disk helpers (`target_search.rs`, `relocation_disk.rs`):** Unified language/edition and alias fallback loops into `run_fallback_text_search`; unified media-file and sidecar backup staging into `try_stage_replaced_backup` and rollback error wrapping into `fail_with_rollback`.
- [x] **Verification:** Added `bulk_update_targets_batches_tags_and_deduplicates_media_events`; verified **11/11** `acquisition::search` unit tests, **6/6** `targets::` unit tests, **11/11** `routing_and_relocation` integration tests, **16/16** `catalog_quality_targets` integration tests, **25/25** `acquisition` integration tests, and `cargo clippy -p marquee-core --tests -- -D warnings` (0 warnings).

#### Stage 4 Spiderweb Follow-Up Notes
- **`crates/marquee-core/src/targets/delete.rs` (`delete_disk_files` vs `delete_media_item`/`delete_target`):** `delete_disk_files` returns `CoreError::validation` for `read_only_mode` (reached via `targets/files.rs`), whereas `delete_media_item`/`delete_target` return `CoreError::Forbidden`. Left intact to preserve existing HTTP status expectations; worth harmonizing if `files.rs` callers are audited later.
- **`crates/marquee-core/src/targets/delete.rs` vs `media_requests`:** Deleting a target or media item relies on DB FK cascades / `SET NULL` on `media_requests`; verify in the end sweep whether `DomainEvent::RequestUpdated` should be emitted if active requests are affected.
- **`crates/marquee-core/src/acquisition/search/target_search.rs`:** Fallback text searches currently discard `_extra_telemetry` to keep 1 telemetry entry per indexer; revisit only if UI search telemetry ever wants per-pass breakdown.
- **`crates/marquee-domain/src/routing.rs` (1,416 L):** Pure domain logic (mostly unit tests); no structural pain points found, kept intact.

---

### Stage 5 — Arr v3 Compatibility Bridge (`marquee-arr-v3/src/activity.rs`) — ✅ Completed
**Completed Changes:**
- Replaced `crates/marquee-arr-v3/src/activity.rs` (3,216 L, 55 fns, 607 L `run_command`) with 8 cohesive submodules under `crates/marquee-arr-v3/src/activity/`:
  - `mod.rs` (107 L — shared `scope_media_types`, `EmbedOptions`, `load_target_scope_map_for_ids`, `arr_page_response`, re-exports)
  - `commands.rs` (1,060 L — `run_command` cleanly decomposed into per-family handlers + `enqueue_arr_command_job`, `list_commands`, `get_command`)
  - `queue.rs` (528 L — queue listing, details, status, synthetic IDs, delete/bulk delete, unit tests)
  - `history.rs` (623 L — history listing, `/since`, `/movie`, `/series`, `mark_history_failed`, unit tests)
  - `manual_import.rs` (314 L — manual import scan/execute, `rename_preview`)
  - `calendar_wanted.rs` (300 L — `/calendar`, `/wanted/missing`, `/wanted/cutoff`)
  - `releases.rs` (282 L — interactive `/release` search & grab)
  - `blocklist.rs` (195 L — `/blocklist` list, delete, bulk delete)
- Verified strict `AGENTS.md` invariant: **zero** direct SeaORM queries anywhere in `marquee-arr-v3/src/activity/`.

**Bugs & Performance Issues Fixed:**
- [x] **Missing `scoped_library_id` enforcement across 6 Arr v3 commands (`commands.rs`):** Previously, when a caller passed `libraryId` in `POST /command`, only `RenameFiles`/`RenameMovie` verified the target belonged to `scoped_library_id`, while `MoviesSearch`, `SeriesSearch`, `SeasonSearch`, `EpisodeSearch`, `RefreshMovie`/`RescanMovie`, and `RefreshSeries`/`RescanSeries` ignored it and overwrote `library_id`. Unified via `ensure_target_in_scoped_library` (and filtered `episodic_lib_ids` in `resolve_scoped_episode_search_targets`).
- [x] **Query parsing bug in `rename_preview` (`manual_import.rs`):** Previously `?movieId=0&seriesId=5` failed with 400 instead of falling through to `seriesId=5`, and `is_movie` checked `get_i64("movieId").is_some()` without `> 0`. Now matches positive `movieId` then positive `seriesId` in one clean branch.
- [x] **Wasted 20-page history scan for `episodeId(s)` on Radarr scope (`history.rs`):** `list_history` now immediately returns an empty page when `episodeId`/`episodeIds` is requested on a scope that disallows series/anime.
- [x] **O(N×M) linear scan in `delete_queue_bulk` (`queue.rs`):** Indexed scoped queue entries into a `HashMap<i64, &QueueEntryView>` for O(N+M) bulk deletion.
- [x] **Deduplicated command enqueue, pagination & wanted boilerplate (`commands.rs`, `mod.rs`, `calendar_wanted.rs`):** Extracted `enqueue_arr_command_job` (replaced 8× copies), `arr_page_response`, and `list_wanted_inner`.
- [x] **Verification:** **16/16** `marquee-arr-v3` unit tests passed, **10/10** `arr_v3_ecosystem` integration tests passed, and `cargo clippy -p marquee-arr-v3 --tests -- -D warnings` passed with 0 warnings.

#### Stage 5 Spiderweb Follow-Up Notes
- **`crates/marquee-arr-v3/src/activity/blocklist.rs` & `history.rs::mark_history_failed`:** Both still scan up to 20 pages (`list_blocklist` / `list_activity_history`) to verify scope visibility on single-ID mutations because `marquee-core` does not yet expose single-ID `get_blocklist_entry(id)` / `get_activity_history(id)` helpers. Consider adding lightweight single-ID read helpers in `marquee-core::acquisition` during a future pass if blocklist/history tables grow very large.
- **`crates/marquee-arr-v3/src/media/mod.rs` (`load_scoped_target_and_item`):** Used heavily across `activity/`; already enforces `scope.allows_library`, clean.

---

### Stage 6A — Catalog Refresh, Media Items & `routes/media/catalog.rs` — ✅ Completed
**Completed Changes:**
- Replaced `crates/marquee-core/src/catalog/refresh.rs` (1,684 L; 1,100 L `refresh_or_rematch_inner`) with 4 focused submodules under `crates/marquee-core/src/catalog/refresh/`:
  - `mod.rs` (881 L — shared helpers, TMDB ID resolution, pre-fetch rematch conflict/merge, orchestration, and 320 L of unit tests)
  - `movie.rs` (282 L — movie TMDB fetch, anime movie ID enrichment, atomic `write_tx`, post-commit collection sync)
  - `series.rs` (397 L — series/anime TMDB fetch, atomic `write_tx` metadata + episode sync + anime correlation)
  - `enrich.rs` (403 L — TMDB aired seasons, Episode Group / TVDB Aired ordering fetch, TVMaze enrichment, TheXEM + AniList cour enrichment)
- Split `crates/marquee-core/src/catalog/media_items.rs` (1,581 L → 912 L incl. 216 L of tests) by extracting `crates/marquee-core/src/catalog/media_queries.rs` (715 L — `get_item`, `find_by_external_id`, `list_items`, `list_genres`, `list_imdb_rating_targets`, `apply_imdb_ratings`, `hydrate_media_item_detail`).
- Replaced `crates/marquee-server/src/routes/media/catalog.rs` (1,501 L) with 4 submodules under `crates/marquee-server/src/routes/media/catalog/`:
  - `mod.rs` (29 L — router wiring + DTO re-exports)
  - `dto.rs` (620 L — all `utoipa` OpenAPI schemas and query params)
  - `handlers.rs` (629 L — media/genre/episode CRUD & sync handlers)
  - `request_media.rs` (300 L — `/media/request` atomic media+target creation handler)
- Verified `AGENTS.md` invariant: **zero** external HTTP calls inside any DB write transaction in `catalog/refresh/`.

**Bugs & Performance Issues Fixed:**
- [x] **Wrong-media-type fallback & ignored `is_default` in `request_media` (`routes/media/catalog/request_media.rs`):** Previously fell back to `libs.first()` (which could pick a Series library for a Movie) and ignored `l.is_default`. Now prefers `media_type && enabled && is_default` → `media_type && enabled` → `media_type`, returning a clear `400 Bad Request` if no library for that `media_type` exists; also trims blank `folder_path` inputs so they fall back cleanly to `{title} ({year})`.
- [x] **N+1 `find_by_id` + `update` loop in `apply_imdb_ratings` (`catalog/media_queries.rs`):** Replaced up to 500 queries per 250-item chunk with 1 `select_only` `is_in` tuple query + `update_many` only for rows whose rating/votes actually changed.
- [x] **Full-model loads in `list_imdb_rating_targets` (`catalog/media_queries.rs`):** Switched to `select_only` tuple queries for `media_external_ids` and `media_items.imdb_rating IS NULL` checks.
- [x] **Per-row `collection_parts` update loops (`refresh/movie.rs`, `catalog/media_items.rs`):** Replaced per-part `ActiveModel::update` loops with a single `collection_parts::Entity::update_many` + single `select_only` query for the lowest `collection_id`.
- [x] **Deduplicated refresh/upsert boilerplate (`refresh/mod.rs`, `routes/media/catalog/handlers.rs`):** Extracted `maybe_merge_rematch_owner_in_tx`, `apply_refreshed_media_item_fields`, `collect_tmdb_aliases`, and `validate_upsert_media_common`.
- [x] **Verification:** **19/19** `catalog::` unit tests passed, **16/16** `catalog_quality_targets` integration tests passed, **3/3** `api_v1_and_openapi` integration tests passed, and `cargo clippy -p marquee-core -p marquee-server --tests -- -D warnings` passed with 0 warnings.

#### Stage 6A Spiderweb Follow-Up Notes
- **`crates/marquee-server/src/routes/media/catalog/request_media.rs`:** Still orchestrates `upsert_movie`/`upsert_series` + routing evaluation + `create_target_with_routing` + optional `JOB_TARGET_SEARCH` enqueue in the route layer. It delegates cleanly to core services, though moving that orchestration into a `CatalogService` or `TargetService` facade method would make it reusable from other entry points if needed later.

---

### Stage 6B — Library Scanner & Browse Read Models *(Completed)*
**Target Files:**
- `crates/marquee-core/src/read_models/browse.rs` (1,534 L — 761 L `browse`)
- `crates/marquee-core/src/scanner/library_scan.rs` (2,343 L)

**Delivered Structure:**
- Replaced `crates/marquee-core/src/read_models/browse.rs` (1,534 L → deleted) with 3 cohesive modules under `crates/marquee-core/src/read_models/browse/`:
  - `mod.rs` (461 L): `browse` orchestrator, `query_browse_totals`, `query_browse_page`, `BrowsePageRow`, `list_genres`, `empty_browse_response`, and LIKE helper re-exports.
  - `filters.rs` (803 L): `BrowseFilterScope`, `BrowseSqlFilters`, `resolve_browse_filters` (deduplicated `clean_lower` + `intersect_opt`), LIKE/SQL helpers, and unit tests.
  - `facets.rs` (259 L): `query_browse_facets`, `query_monitored_counts`, `query_facet_buckets`, `query_browse_scrubber`, `scrubber_letter`, and `build_scrubber_buckets`.
- Split `crates/marquee-core/src/scanner/library_scan.rs` (2,343 L → 731 L) into 3 focused modules:
  - `library_scan.rs` (731 L): `LibraryScanContext`, library scan orchestrator, mass-prune circuit breaker, `maybe_rematch_existing_target`, and `discover_library_candidates`.
  - `scan_indexing.rs` (959 L): `index_discovered_candidate`, `assign_best_match_simple_profile`, `refine_newly_scanned_target_label`, `pick_target_label`, `match_and_upsert_discovered_{item,movie,series}`, `parse_candidate_hints`, and `merge_target_scan_report`.
  - `tmdb_match.rs` (727 L): TMDB title normalization, query variant generation, hit scoring/selection, and `tmdb_matching_tests` (updated `scanner/discovery.rs` import).

**Deep Review, Performance & Hardening Results:**
- [x] **Parallelized 7 independent browse facet queries (`read_models/browse/facets.rs`):** Replaced sequential `await` calls for the 6 facet buckets + monitored/unmonitored counts with `tokio::try_join!`, leveraging the 8-connection `ReadDb` pool concurrently.
- [x] **SQLite + PostgreSQL parity verified (`read_models/browse/filters.rs`):** Confirmed `Expr::cust("1")` in `SUBSTR` keeps Postgres `SELECT`/`GROUP BY` ASTs identical, and deduplicated filter string normalization (`clean_lower`) and set intersection (`intersect_opt`).
- [x] **Parallelized TMDB season episode fetching (`scanner/scan_indexing.rs`):** Replaced sequential per-season `get_tv_season` loop during series discovery with a bounded 6-way `tokio::sync::Semaphore` + `join_all` fan-out.
- [x] **Eliminated redundant DB reads & full-row loads in library scan (`scanner/library_scan.rs`, `scanner/scan_indexing.rs`):** Hoisted `default_episode_ordering` into `LibraryScanContext` (read once per scan instead of per discovered series) and converted 6 full-entity queries (`root_folders`, `version_targets`, `import_exclusions.tmdb_id`, `load_tmdb_matched_item_ids`, existing target check, and label/edition queries) to `select_only` tuples.
- [x] **TX boundary audit:** Confirmed `library_scan.rs` and `scan_indexing.rs` never hold a DB write transaction across filesystem walking, `ffprobe`, or TMDB HTTP calls.
- [x] **Verification:** **9/9** `read_models::` unit tests, **9/9** `scanner::` unit tests, **15/15** `services_and_read_models` integration tests, **19/19** `scanner_and_importer` integration tests passed, and `cargo clippy -p marquee-core --tests -- -D warnings` passed with 0 warnings.

#### Stage 6B Spiderweb Follow-Up Notes
- Stage 1 spiderweb notes on `read_models/discover_lookup.rs` and `scanner/target_scan.rs` remain logged for the final spiderweb sweep (kept out of Stage 6B scope to avoid scope creep).

---

### Stages 1–6 Review & Documentation Checkpoint *(Completed)*
**Spiderweb Resolution:**
- [x] **`watchlist/mdblist_sync.rs` N+1 batching:** Replaced per-item `media_external_ids::find().one()` and `media_requests::find().one()` inside `sync_mdblist_watchlist_for_user` with batched `select_only` + `is_in` preloads (chunked by 500) and quota-exhaustion short-circuiting, matching `plex_sync.rs`.
- [x] **Shared Plex OAuth PIN/user helpers (`external_auth/plex.rs` & `invites/redeem.rs`):** Extracted `create_plex_pin`, `poll_plex_pin`, and `fetch_plex_user` in `external_auth/plex.rs` and removed ~120 L of duplicated Plex HTTP/JSON/header boilerplate from `invites/redeem.rs` and `plex_start`/`plex_poll`/`plex_link_start`/`plex_link_poll`.
- [x] **`read_models/discover_lookup.rs` parity check:** Verified `available_profile_ids` aggregates across all targets per `media_item_id` (multi-target safe) and `request_status_rank` (`Available > PartiallyAvailable > Processing > Approved > Pending`) aligns with `requests/options.rs` and `RequestStatus::is_active()`.
- [x] **`cdh/manual_import.rs` & `cdh/queue.rs` vs `try_remove_failed_from_client`:** Verified both have intentionally distinct semantics (`manual_import.rs` removes *completed* downloads with `ImportedSeeding` fallback on torrent error; `queue.rs` performs explicit user-initiated removal returning `BadRequest` on failure). Closed with no change needed.
- [x] **`targets/delete.rs` `DomainEvent::RequestUpdated`:** Both `delete_media_item` and `delete_target` now query affected `media_requests` via `select_only` before deletion and emit deduplicated `DomainEvent::RequestUpdated` events after commit so SSE clients refresh detached requests immediately.
- [x] **Final Spiderweb Sweep (Completed):**
  - `scanner/target_scan.rs`: verified both `prune_missing_target_folder` and `commit_target_scan_changes` invoke `reconcile_requests_for_target_tx` inside the write TX and publish `DomainEvent::RequestUpdated` after commit, while `reconcile_requests_for_target_tx` intentionally advances open requests forward without regressing already-`available` requests on file prune; added `//!` header documenting ownership, TX boundaries, and reconciliation invariants.
  - `routes/media/catalog/request_media.rs`: extracted admin quick-add orchestration (catalog upsert, routing evaluation, library/root fallback, target creation, optional search enqueue) into `AppRuntime::quick_add_media` (`crates/marquee-core/src/targets/quick_add.rs`), shrinking `request_media.rs` from 306 L to 93 L.

**Documentation Backfill (`AGENTS.md` Section 3):**
- [x] Added concise `//!` ownership/non-ownership/invariant headers across all 45 Stage 1–6 refactored Rust modules (`marquee-core`, `marquee-arr-v3`, `marquee-server`) and `///` contract docs on primary `marquee-core` entry points.
- [x] Added top-of-file JSDoc headers across all 11 Stage 2 refactored Vue/TS files (`RequestsSettingsView.vue`, `AuthSettingsView.vue`, `useAuthSettings.ts`, `policyHelpers.ts`, and 7 modal/tab components).

---

### Stage 7A — Metadata Providers (`tmdb.rs` + `anime.rs`) *(Completed)*
**Target Files:**
- `crates/marquee-integrations/src/metadata/tmdb.rs` (2,562 L)
- `crates/marquee-integrations/src/metadata/anime.rs` (1,757 L)

**Delivered Structure:**
- Replaced `crates/marquee-integrations/src/metadata/tmdb.rs` (2,562 L → deleted) with 5 modules under `crates/marquee-integrations/src/metadata/tmdb/`:
  - `mod.rs` (687 L): `TmdbClient`, auth/SSRF validation, `get_json` / `get_json_opt` / `find_by_external_id_raw`, `MetadataProvider` impl, shared credit/string/date/status helpers, and unit tests.
  - `dto.rs` (775 L): Public `Tmdb*` output DTOs, `TmdbPreferences`, `episode_group_type_label`, raw wire structs, and `collect_tmdb_alternative_titles`.
  - `movies.rs` (315 L): `search_movie`, `movie_details`, `collection_details`, `find_movie_by_imdb_id`, `extract_movie_credits`.
  - `tv.rs` (426 L): `search_tv`, `tv_details`, `tv_season_episodes`, `find_tv_by_tvdb_id`, `find_tv_by_imdb_id`, `tv_episode_groups`, `tv_episode_group_details`, `extract_tv_credits`.
  - `discover.rs` (432 L): `search_multi`, `fetch_discover_shelf`, `fetch_recommendations`, `search_person`, `person_details`, `map_discover_raw`, `map_person_combined_credits`.
- Replaced `crates/marquee-integrations/src/metadata/anime.rs` (1,757 L → deleted) with 4 modules under `crates/marquee-integrations/src/metadata/anime/`:
  - `mod.rs` (438 L): `AnimeClient`, constructors, instance-scoped `FribbIndex` cache/lock, public re-exports, and unit tests.
  - `dto.rs` (263 L): Public AniList/Fribb/TheXEM/correlation DTOs, `FribbIndex`, `normalize_episode_ordering`, `collect_unique_aliases`.
  - `correlate.rs` (325 L): `correlate_anime_episodes_detailed`, `correlate_anime_episodes`, and air-date sanity window helpers.
  - `sources.rs` (867 L): AniList GraphQL (`post_anilist_graphql`, `fetch_anilist_by_id`, `search_anilist_by_title`), Fribb SSRF-safe redirect sync + `FribbStreamVisitor`, and TheXEM client.

**Deep Review & Hardening Results:**
- [x] **`HttpResilience` audit:** Confirmed 100% of TMDB (`"tmdb"`), AniList (`"anilist"`), Fribb (`"fribb"`), and TheXEM (`"thexem"`) calls go through `send_with_resilience`, `get_or_build_no_redirects`, SSRF/metadata IP guards, and bounded JSON/byte readers.
- [x] **Eliminated duplicated TMDB HTTP/404 & lookup boilerplate (`tmdb/mod.rs`, `movies.rs`, `tv.rs`, `discover.rs`):** Added `get_json_opt<T>` (replacing 6× duplicated 404-tolerant GET blocks), `find_by_external_id_raw` + `map_find_result` (unifying 3× `/find` methods), and `merge_compact_fallback` (unifying 3× compact-query search fallbacks).
- [x] **Unified AniList GraphQL transport (`anime/sources.rs`):** Extracted `post_anilist_graphql<T>` shared by `fetch_anilist_by_id` and `search_anilist_by_title`.
- [x] **Anime correlation audit (`anime/correlate.rs`):** Audited specials (`season_number == 0`), monotonic absolute numbering, split-cour cumulative offsets, and seasonless Fribb entries; added `specials_do_not_advance_absolute_numbers_or_receive_seasonless_air_timestamps` unit test.
- [x] **Verification:** **14/14** `marquee-integrations` metadata unit tests, **8/8** `marquee-integrations` metadata integration tests, `cargo clippy -p marquee-integrations -p marquee-core --tests -- -D warnings` (0 warnings), and `RUSTDOCFLAGS="-D warnings" cargo doc -p marquee-integrations --no-deps` (0 warnings).

---

### Stage 7B — Quality Sync Pipeline (`integrations/quality_sync/sync.rs` + `core/quality/sync.rs`) *(Completed)*
**Target Files:**
- `crates/marquee-integrations/src/quality_sync/sync.rs` (2,431 L)
- `crates/marquee-core/src/quality/sync.rs` (1,728 L)

**Delivered Structure:**
- Replaced `crates/marquee-integrations/src/quality_sync/sync.rs` (2,431 L → deleted) with 4 modules under `crates/marquee-integrations/src/quality_sync/sync/`:
  - `mod.rs` (788 L): `QualitySyncClient`, `list_catalog_profiles`, `fetch_sync_bundle`, `parse_raw_payload`, public re-exports, and unit tests.
  - `dto.rs` (364 L): Public quality-sync DTOs (`CatalogKind`, `SyncedCustomFormat`, `SyncedQualityProfile`, `QualitySyncResult`, `ParsedRawPayload`) and GitHub/Profilarr/TRaSH wire models.
  - `fetch.rs` (495 L): HTTP/GitHub Contents API/`manifest.json` transport, unified `check_or_fetch_github_head_etag`, SSRF/same-origin/segment validators, and `fetch_stream`.
  - `mapper.rs` (886 L): Pure Profilarr/TRaSH format & profile converters, Radarr/Sonarr numeric field tables, tier merging, and URL/slug utilities.
- Replaced `crates/marquee-core/src/quality/sync.rs` (1,728 L → deleted) with 3 modules under `crates/marquee-core/src/quality/sync/`:
  - `mod.rs` (981 L): `QualityService` sync-source CRUD, encrypted GitHub token helpers, `apply_sync_bundle`, `import_raw_payload`, `ProfileSyncJobHandler`, and unit tests.
  - `prefilter.rs` (411 L): `SyncDeltaPlan`, `prefilter_sync_bundle_on_read` (strictly `ReadDb`), and tier comparison helpers.
  - `apply.rs` (428 L): `upsert_synced_custom_formats_in_tx`, `upsert_synced_profiles_in_tx`, `collect_recompute_profile_ids_in_tx`, `record_sync_source_outcome_in_tx`, and normalization helpers.

**Deep Review & Hardening Results:**
- [x] **Unified GitHub HEAD ETag probing (`integrations/quality_sync/sync/fetch.rs`):** Merged `check_github_head_etag` and `fetch_github_head_etag` into `check_or_fetch_github_head_etag`, eliminating ~45 L of duplicated `/commits/{branch}` ETag/SHA logic while preserving `HttpResilience`, redirect blocking, and token scoping to HTTPS GitHub hosts.
- [x] **Chunked `select_only` cutoff-recompute lookup (`core/quality/sync/apply.rs`):** Updated `collect_recompute_profile_ids_in_tx` to chunk `touched_cf_ids` by 500 and select only `quality_profile_id` via `select_only().into_tuple::<i64>()`, preventing SQLite bind-parameter limits and full-row hydration on large TRaSH syncs.
- [x] **TX boundary & ETag audit:** Confirmed remote fetches in `ProfileSyncJobHandler` run outside DB transactions, `apply_sync_bundle` prefilters no-ops on `ReadDb`, and partial fetch failures clear `etag` to prevent stale ETag caching.
- [x] **Verification:** **5/5** `marquee-integrations` `quality_sync::` unit tests, **6/6** `quality_sync::` integration tests, **9/9** `marquee-core` `quality::` unit tests, **16/16** `catalog_quality_targets` integration tests, `cargo clippy -p marquee-integrations -p marquee-core --tests -- -D warnings` (0 warnings), and `RUSTDOCFLAGS="-D warnings" cargo doc -p marquee-integrations -p marquee-core --no-deps` (0 warnings).

---

### Stage 7C — Indexers & Download Payloads (`indexers/client.rs` + `downloads/mod.rs`) *(Completed)*
**Target Files:**
- `crates/marquee-integrations/src/indexers/client.rs` (1,638 L)
- `crates/marquee-integrations/src/downloads/mod.rs` (1,439 L)
- All 7 download client adapters: `qbittorrent.rs`, `sabnzbd.rs`, `nzbget.rs`, `transmission.rs`, `deluge.rs`, `rtorrent.rs`, `blackhole.rs`

**Delivered Structure:**
- Replaced `crates/marquee-integrations/src/indexers/client.rs` (1,638 L → deleted) with 3 modules under `crates/marquee-integrations/src/indexers/client/`:
  - `mod.rs` (727 L): `HttpIndexerClient`, `probe_capabilities`, `fetch_rss_feed`, 3-stage `search_indexer` orchestrator, `send_indexer_get`, and unit tests.
  - `query.rs` (321 L): Torznab/Newznab query URL builder, category resolution, `sanitize_indexer_search_query`, `normalize_torznab_flag`, ID-param selector, and release deduplication/merging.
  - `xml.rs` (634 L): `parse_caps_xml`, `parse_rss_xml`, XML entity decoding, and item finalization.
- Split `crates/marquee-integrations/src/downloads/mod.rs` (1,439 L → 822 L) into 4 cohesive modules under `crates/marquee-integrations/src/downloads/`:
  - `mod.rs` (822 L): `DownloadClient` trait, `HttpDownloadClient` dispatcher, `ClientCapabilities`, `client_capabilities`, `client_external_ids_match`, `supports_relocate`, `is_fatal_tracker_error`, DTOs, and unit tests.
  - `payload.rs` (334 L): Unified `prefetch_payload_bytes` backing both `resolve_torrent_payload_with_proxy` (16 MiB cap) and `resolve_nzb_payload_with_proxy` (32 MiB cap), `validate_download_url`, and `looks_like_nzb_xml`.
  - `infohash.rs` (232 L): `extract_torrent_infohash`, `extract_magnet_infohash`, `normalize_infohash`, bencode walker, and base32 decoder.
  - `path_mapping.rs` (144 L): `RemotePathMappingRule`, `remote_path_mapping_matches_client`, `apply_remote_path_mappings`, and `normalize_client_tags`.
- Added concise `//!` API/quirk headers (`AGENTS.md` Section 3) to all 7 download client adapters: `qbittorrent.rs`, `sabnzbd.rs`, `nzbget.rs`, `transmission.rs`, `deluge.rs`, `rtorrent.rs`, and `blackhole.rs`.

**Deep Review & Hardening Results:**
- [x] **Unified torrent & NZB payload prefetch (`downloads/payload.rs`):** Consolidated ~110 L of duplicated redirect-loop, proxy-routing, fail-closed SSRF validation, 5-hop cap, 10s timeout, and chunked size-limit streaming into `prefetch_payload_bytes` shared by `resolve_torrent_payload_with_proxy` and `resolve_nzb_payload_with_proxy`.
- [x] **Moved `is_blackhole(...)` policy branches behind `ClientCapabilities` & `client_external_ids_match`:** Added `ClientCapabilities` (`uses_local_filesystem`, `test_writes_to_disk`, `supports_relocate`, `uses_fuzzy_external_id`, `vanish_grace_seconds`) and unified external-ID matching (exact + Blackhole stem/video-extension + BitTorrent v2 64-char/40-char hex) in `marquee-integrations::downloads`, removing all `is_blackhole` and direct `blackhole::matches_external_id` branches from `marquee-core/src/acquisition/` (`validation.rs`, `clients.rs`, `cdh/{mod,cycle,polling,manual_import,queue}.rs`).
- [x] **Verification:** **4/4** `indexers::` unit tests, **9/9** `indexers::` integration tests, **35/35** `downloads::` unit tests, **52/52** `marquee-core` `acquisition::` unit tests, **25/25** `acquisition` integration tests, `cargo clippy --workspace --tests -- -D warnings` (0 warnings), and `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps` (0 warnings).

---

### Stage 8 — Remaining Frontend Monoliths *(Completed)*
**Target Files:**
- `ui/src/components/shell/GlobalSearch.vue` (987 L → 164 L)
- `ui/src/components/library/MassEditModal.vue` (870 L → 796 L)
- `ui/src/views/discover/DiscoverView.vue` (868 L → 354 L)
- `ui/src/views/media/MediaDetailView.vue` (841 L → 672 L)
- `ui/src/components/media/add-media/useAddMediaRouting.ts` (804 L → 599 L)
- `ui/src/views/dashboard/DashboardView.vue` (791 L → 531 L)

**Delivered Structure (all files include `AGENTS.md` Section 3 JSDoc headers):**
- **Global Search:** Split `GlobalSearch.vue` (987 L → 164 L) into `ui/src/composables/useGlobalSearch.ts` (554 L — debounced search, `AbortController` + sequence guard, RBAC command palette, keyboard & shortcut handling) and `ui/src/components/shell/GlobalSearchResultsDropdown.vue` (452 L — ARIA listbox popover).
- **Mass Edit:** Split `MassEditModal.vue` (870 L → 796 L) by extracting post-edit routing reconciliation into `ui/src/composables/useMassEditRouting.ts` (103 L) and `ui/src/components/library/MassEditRoutingPreview.vue` (75 L).
- **Discover:** Split `DiscoverView.vue` (868 L → 354 L) into `ui/src/composables/useDiscoverShelves.ts` (363 L — shelf catalog, pagination, bookmarks, Plex sync, SSE subscriptions), `ui/src/components/discover/DiscoverPosterCard.vue` (80 L — shared bookmark + `ObiPosterPlate` card), and `ui/src/components/discover/DiscoverShelfSection.vue` (211 L — unified `rail` and `grid` shelf renderer with shared Plex sync header).
- **Add Media Routing:** Split `useAddMediaRouting.ts` (804 L → 599 L) by moving pure auto-labeling, folder-path derivation, duplicate-label validation, and same-folder collision checks into `ui/src/components/media/add-media/addMediaRoutingHelpers.ts` (296 L).
- **Media Detail:** Split `MediaDetailView.vue` (841 L → 672 L) by extracting watchlist membership & optimistic toggle into `ui/src/composables/useMediaWatchlist.ts` (100 L) and feedback/job/routing-suggestion banners into `ui/src/components/media/detail/MediaDetailStatusBanners.vue` (162 L).
- **Dashboard:** Split `DashboardView.vue` (791 L → 531 L) by extracting parallel widget fetching, abort/timer cleanup, SSE refresh listeners, onboarding checklist, quick approval, and Plex Watchlist sync into `ui/src/composables/useDashboardData.ts` (363 L).

**Deep Review & Hardening Results:**
- [x] **Route-transition & fast-typing race guard (`useGlobalSearch.ts`):** Added monotonic `searchSeq` alongside `AbortController` and a `route.fullPath` watcher to abort in-flight searches and dismiss the popover on external route transitions.
- [x] **Eliminated duplicated Discover card & Plex-sync markup (`DiscoverPosterCard.vue`, `DiscoverShelfSection.vue`):** Unified the duplicated bookmark-button + `ObiPosterPlate` card and Plex Sync/Reconnect controls across both overview rails and focused grids.
- [x] **Mobile responsiveness & keyboard/ARIA preservation:** Preserved `text-base sm:text-sm` inputs, `max-h-[78dvh]` dropdown scrolling, `role="combobox"` / `role="listbox"` / `aria-activedescendant` wiring, and non-hover-only actions across all extracted components.
- [x] **Verification:** `npm run typecheck` (`vue-tsc` across `tsconfig.app.json`, `tsconfig.vitest.json`, `tsconfig.node.json`) passed with **0 errors**; full Vitest suite passed **20/20 test files (170/170 tests)**.

---

### Stage 9 — Oversized Integration Test Suites *(Completed)*
**Target Files:**
- `crates/marquee-core/tests/integration/acquisition.rs` (6,322 L → deleted)
- `crates/marquee-core/tests/integration/catalog_quality_targets.rs` (4,555 L → deleted)
- `crates/marquee-core/tests/integration/services_and_read_models.rs` (4,181 L → deleted)
- `crates/marquee-core/tests/integration/scanner_and_importer.rs` (3,501 L → deleted)
- `crates/marquee-core/tests/integration/requests_and_watchlist.rs` (3,059 L → deleted)
- `crates/marquee-server/tests/integration/arr_v3_ecosystem.rs` (3,379 L → deleted)
- `ui/src/__tests__/library-view.spec.ts` (1,832 L → 934 L)
- `ui/src/__tests__/media-detail-view.spec.ts` (1,832 L → 996 L)

**Delivered Structure (all Rust test modules stay within existing Cargo integration test binaries with `//!` headers):**
- `crates/marquee-core/tests/integration/acquisition/`: `mod.rs` (192 L, shared runtime/target/qBit fixtures), `clients_and_security.rs` (897 L), `search_and_grab.rs` (2,193 L), `delayed_grabs.rs` (1,544 L), `cdh.rs` (1,497 L).
- `crates/marquee-core/tests/integration/catalog_quality_targets/`: `mod.rs` (42 L), `quality_and_targets.rs` (1,454 L), `catalog_and_metadata.rs` (1,845 L), `rematch_and_lifecycle.rs` (1,216 L).
- `crates/marquee-core/tests/integration/services_and_read_models/`: `mod.rs` (40 L), `read_models.rs` (1,366 L), `iam_and_auth.rs` (1,831 L), `integrations_and_system.rs` (951 L).
- `crates/marquee-core/tests/integration/scanner_and_importer/`: `mod.rs` (99 L), `scanner.rs` (1,748 L), `importer_and_organize.rs` (1,647 L).
- `crates/marquee-core/tests/integration/requests_and_watchlist/`: `mod.rs` (162 L), `requests_and_quotas.rs` (1,357 L), `watchlist_and_invites.rs` (1,545 L).
- `crates/marquee-server/tests/integration/arr_v3_ecosystem/`: `mod.rs` (43 L), `core_parity.rs` (1,491 L), `ecosystem_and_rbac.rs` (1,851 L).
- **UI Specs:** Split `ui/src/__tests__/library-view.spec.ts` (1,832 L) into `library-view.spec.ts` (934 L, 11 tests) + `ui/src/__tests__/mass-edit-and-inspector.spec.ts` (1,078 L, 12 tests), and `ui/src/__tests__/media-detail-view.spec.ts` (1,832 L) into `media-detail-view.spec.ts` (996 L, 14 tests) + `ui/src/__tests__/media-detail-tv-and-actions.spec.ts` (1,154 L, 11 tests).

**Verification:**
- `cargo clippy --workspace --tests -- -D warnings`: **0 warnings**
- `cargo test -p marquee-core --test integration`: **111/111 passed**
- `cargo test -p marquee-server --test integration arr_v3_ecosystem`: **10/10 passed**
- `cd ui && npm run typecheck`: **0 errors**
- `cd ui && npm test -- --run`: **22/22 test files passed (170/170 tests)**
- Deduplicate repeated test setup helpers where appropriate.
