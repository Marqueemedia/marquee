# Marquee v2 — Full-Repo Super-High Audit Master Fix List (All 19 Slices)

> **Date:** 2027-01-02 | **HEAD Audited:** `e2640886` (+ uncommitted `scanner/*`, `qbittorrent/*`, `cdh/*`, and `targets/*` changes)
> **Coverage:** 100% of all **19 canonical slices** (`1,297` non-generated source/data files) audited in parallel by **8 Frontier Auditor Pods** (`4× Gemini Carbon (High)` + `4× Gemini Neon (XHigh)`).
> **Status:** Read-only audit complete — **zero code changes applied yet**. All findings below are deduplicated, cross-referenced where multiple pods independently caught the same bug, and grouped by severity with exact file paths, line numbers, symbols, root causes, and fix summaries.

---

## Executive Totals

| Severity | Count | Primary Impact Areas |
| :--- | :---: | :--- |
| **CRITICAL** | **6** | Data loss (queue deletion, subtitle wipes, catalog merge cascades, retention over-deletion), security validator bypasses in `arr_migration` Phase 1/2 |
| **HIGH** | **40** | Auth/Forward-Auth device pairing & IdP role pruning, offline rollup/Simple-vs-Advanced/tier-order scoring drift, backup round-trip & WAL swap safety, uncommitted `scanner/` (`path_rescan`/`stem_swap`) bugs, Retention/Subtitles/ImportList sidecar bugs, PG `NULLS FIRST`, UI state/secret-retention/RBAC bugs |
| **MEDIUM** | **38** | PG `40P01` deadlocks & retry classification, Arr v3 path normalization, season-pack history dedup, notification/webhook/qBittorrent quirks, scanner/target edge cases, UI async races & deep-links |
| **Total** | **84** | Tracked below across 5 execution waves (A–E) |

---

## CRITICAL Findings (6)

- [ ] **C-01 — Queue removal (`DELETE /downloads/queue/{client_id}/{external_id}` & `/bulk`) bypasses active `Importing`/`Relocating`, multi-version sibling, `read_only_mode`, and cross-seed shared-file guards**
  - **Slice:** `acquisition:cdh-import` *(Pod 3)*
  - **Locations:** `crates/marquee-core/src/acquisition/cdh/queue/mod.rs:351-421, 491-502` (`AcquisitionService::remove_queue_item_inner`); `crates/marquee-server/src/routes/acquisition/queue/live.rs:153-163, 234-243` (`bulk_remove_queue_items`, `remove_queue_item`)
  - **Root Cause:** When `target_td_id` is `None` (both live queue removal endpoints), `cur_state` checks (`Importing`, `Relocating`, `Imported`, `ImportedSeeding`+`blocklist`) and `has_sibling` checks are skipped completely. For **both** `Some` and `None`, `read_only_mode` and `client_queue_shares_payload_path` (cross-seed protection) are completely absent — allowing `delete_files = true` to delete files out from under active imports, relocations, multi-version siblings, and cross-seeded torrents.
  - **Fix:** Reject `delete_files == true` with `403 Forbidden` when `read_only_mode` is active; load all non-terminal matching `tracked_downloads` before `adapter.remove` and reject `409 Conflict` on active `Importing`/`Relocating`/`Imported` (or `ImportedSeeding` when `blocklist == true`); keep `has_sibling` protection; poll `adapter.list_queue()` and check `client_queue_shares_payload_path` (fail-closed on poll error) to downgrade `effective_delete_files` to `false` when another torrent shares the payload path.

- [ ] **C-02 — External `media_subtitles` wiped on standalone movie targets (`ENOTDIR`), transient NAS errors, Pass-2 codec-tag stem swaps, and post-scan concurrency** *(also exact root cause of failing `files_rescan_endpoint_enforces_rbac_confinement_and_reconciles_stem_swap` test)*
  - **Slices:** `media:scanner-organize-and-fs` + `sidecars:requests-invites-and-lists` *(independently verified by Pods 4 & 7)*
  - **Locations:** `crates/marquee-core/src/subtitles/engine.rs:155-157` (`resolve_file_context_read`), `1976-2003` (`run_post_import_for_file`); `crates/marquee-core/src/subtitles/inventory.rs:220-232` (`discover_sidecar_subtitles_for_video`), `716` (`after_target_scanned`), `724-725` (`before_file_deleted_tx`); `crates/marquee-core/src/scanner/target_scan_commit.rs:307-325, 387-390` (`commit_target_scan_changes`); `crates/marquee-server/tests/integration/api_v1_and_openapi.rs:2402, 2421-2453, 2571, 2599-2606`
  - **Root Cause:** (1) `resolve_file_context_read`, `after_target_scanned`, and `before_file_deleted_tx` build `root_path.join(&target.folder_path)` instead of `resolve_target_base_dir`, yielding `.../Movie.mkv/Movie.mkv` (`ENOTDIR`) for standalone movies. (2) `run_post_import_for_file` swallows discovery `Err` with `.unwrap_or_default()` as `Some(&[])`, wiping every external `media_subtitles` row on standalone movies and transient NAS errors, and never verifies inside `write_tx` that `media_files.relative_path` didn't change concurrently. (3) Pass-2 stem swaps (`x264.mp4 -> x265.mkv`) update `media_files.relative_path` without invoking `on_file_relocated_tx`, causing `subtitle_post_import` to wipe/downgrade `provider`/`manual`/`extracted` rows. (4) In the failing test, `subtitle_post_import` ran concurrently with `library_rescan` before the test wrote the sidecar to disk.
  - **Fix:** Use `resolve_target_base_dir_async` across `subtitles/{engine,inventory}.rs`; never `.unwrap_or_default()` on `discover_sidecar_subtitles_for_video` (pass `sidecars = None` on `Err`) and re-verify `relative_path` inside `write_tx`; emit `on_file_relocated_tx` for in-place stem swaps in `target_scan_commit.rs` (only rewriting `media_subtitles.relative_path` for sidecars actually present at the new stem).

- [ ] **C-03 — Catalog merge cascade-deletes Retention "Keep Forever" exemptions, watch state, media issues, subtitle assignments, live activities, AND unconditionally wipes all `media_file_episodes` links**
  - **Slices:** `catalog:merge-and-rematch` + `catalog-and-targets:metadata-and-crud` + `sidecars:requests-invites-and-lists` *(independently verified by Pods 4 & 6)*
  - **Locations:** `crates/marquee-core/src/catalog/merge/mod.rs:424-441, 583-649` (`merge_media_items_inner_tx`), `690-750` (`reseed_target_episodes_for_dest_tx`); `crates/marquee-core/src/requests/reconcile.rs:658-731` (`RequestTargetLifecycleHook::on_media_merged_tx`); `crates/marquee-core/src/retention/execute.rs:177-225` (`RetentionTargetLifecycleHook`); `crates/marquee-core/src/runtime.rs:299-304`
  - **Root Cause:** (1) `media_items::Entity::delete_by_id(source_id)` cascades un-remapped `retention_candidates` (destroying "Keep Forever" exemptions -> irreversible disk deletion on next retention sweep), `media_watch_state`, `media_issues` (+ comments), `subtitle_profile_assignments`, and `user_live_activities` (and nulls `retention_history` / `subtitle_history`). (2) `reseed_target_episodes_for_dest_tx` unconditionally deletes all `media_file_episodes` for moved targets and reseeds `version_target_episodes` with `has_file: false`, unlinking every episode file into `unmatched_files` and triggering duplicate re-grabs.
  - **Fix:** Capture `(media_file_id, season_number, episode_number)` before deleting `media_file_episodes`, remap onto matching `dest_episodes` (using `OnConflict::do_nothing()`), and derive `has_file` when seeding `version_target_episodes`. Extend `TargetLifecycleHook::on_media_merged_tx` with `ep_remap` and remap `retention_candidates`, `retention_history`, `media_watch_state`, `media_issues`, `subtitle_profile_assignments`, `subtitle_history`, and `user_live_activities` before deleting `source_id`.

- [ ] **C-04 — `RetentionService::execute_due_candidates` never re-checks live `DiskWatermark` free space, edited rule scope/conditions, or active/pending requests (Data Loss)**
  - **Slice:** `sidecars:requests-invites-and-lists` *(Pod 7)*
  - **Locations:** `crates/marquee-core/src/retention/execute.rs:463-568` (`rescued_candidate_ids`), `711-1180` (`execute_due_candidates`); `crates/marquee-core/src/requests/mod.rs:90-135` (`request_provenance_for_targets`); `crates/marquee-core/src/requests/service/create.rs:342-343`
  - **Root Cause:** (1) `DiskWatermark` rules never re-probe free disk space at execution time — deleting all staged targets even if the operator already freed terabytes before the grace window elapsed. (2) `pending` requests have `version_target_id = None` (invisible to `request_provenance_for_targets`), and `rescued_candidate_ids` never checks `request_provenance`, deleting targets out from under active/in-flight requests (while disabled users' historical rows stay counted in `AllRequesters`). (3) Narrowed rule scope/conditions edited during a 7–90 day grace window are never re-validated before deletion. (4) Zombie `awaiting_downgrade_import` recovery resets `scheduled_action_at = now_fixed` (`0` grace) even if the rule was changed to `PruneTarget`.
  - **Fix:** Re-verify `scope_matches`, `conditions_match`, live `DiskWatermark` free bytes (`live_free_bytes + freed_this_mount >= target_free_bytes`), and active requests (`pending`/`approved`/`processing`/`partially_available`, matching `version_target_id IS NULL` via `(media_item_id, quality_profile_id)` and excluding disabled users) before pruning; grant full `grace_days.max(1)` on zombie recovery when `action_kind != DowngradeToSibling`.

- [ ] **C-05 — `arr_migration::commit_phase2` bypasses Core security validators (`CustomScript` `MARQUEE_READ_ONLY`/`data_dir`, literal-IP `169.254.169.254` SSRF, Blackhole arbitrary FS write, plaintext embedded URL creds)**
  - **Slice:** `core:jobs-outbox-and-integrations` *(Pod 5)*
  - **Locations:** `crates/marquee-core/src/arr_migration/commit_phase2.rs:272-360` (`commit_download_clients`), `497-585` (`commit_indexers`), `774-998` (`commit_media_servers_and_notifications`); `crates/marquee-integrations/src/arr_import/phase2_mapping.rs:81-112` (`build_arr_service_url`), `180-217`, `365-439`, `524-699`
  - **Root Cause:** Direct DB inserts bypass `validate_client_url_async` (allowing literal-IP `169.254.169.254` / `[::ffff:169.254.169.254]` / `fd00:ec2::254` SSRF because `reqwest` skips `MetadataSafeDnsResolver` for literal IPs, plus Blackhole writes to `/etc`/`data_dir`), `validate_http_url_no_creds` (storing `http://user:pass@...` unencrypted in `base_url` returned in `GET` views), and `ensure_custom_script_allowed` + `validate_custom_script_path_async` + `validate_script_args` (inserting `CustomScript` enabled even under `MARQUEE_READ_ONLY` or pointing into `data_dir`).
  - **Fix:** Pre-validate every Phase-2 entity using the exact Core CRUD validators before `write_tx_retry`, degrading invalid items to `skipped` + redacted warning, and force migrated `CustomScript` channels to `enabled = false` until explicitly reviewed.

- [ ] **C-06 — `commit_remote_path_mappings_tx` bypasses `data_dir` local-path validation and widens non-Admin FS authorization over `data_dir`**
  - **Slice:** `core:jobs-outbox-and-integrations` *(Pod 5)*
  - **Locations:** `crates/marquee-core/src/arr_migration/commit_rules.rs:1013-1047` (`commit_remote_path_mappings_tx`); `crates/marquee-core/src/runtime.rs:766-783` (`AppRuntime::ensure_path_within_configured_roots_for_library`)
  - **Root Cause:** `commit_remote_path_mappings_tx` inserts raw `local_path` without `normalize_mapping_host`, `normalize_mapping_remote_path`, or `validate_required_local_path_async(..., Some(&data_dir))`. Compounding this, `ensure_path_within_configured_roots_for_library` treats every `remote_path_mappings.local_path` as an authorized browse/import root for non-Admin callers (excluding only `is_forbidden_system_path`, NOT `self.data_dir` or `/home`), potentially exposing Marquee's DB and secret vault directory.
  - **Fix:** Pre-validate migrated remote path mappings with `normalize_mapping_host`, `normalize_mapping_remote_path`, and `validate_required_local_path_async(..., Some(&self.data_dir))` (skipping invalid entries with a warning), and add defense-in-depth `data_dir` overlap rejection inside `ensure_path_within_configured_roots_for_library`.

---

## HIGH Findings (40)

### Auth, IAM & Edge Security (Slices 5–6)

- [ ] **H-01 — Mobile device pairing (`pair_qr`/`pair_code`) strips originating `auth_provider` (bypasses Forward-Auth revalidation & provider session revocation)**
  - **Slice:** `auth:sessions-providers-and-edge` *(Pod 2)*
  - **Locations:** `crates/marquee-server/src/routes/auth/device.rs:328-355, 419-440`; `crates/marquee-core/src/auth/device_sessions.rs:722-725, 861-995, 1066-1080, 1205-1260, 1355-1365`; `crates/marquee-core/src/settings/auth_reconcile.rs:46-88, 255-263`; `crates/marquee-core/src/external_auth/plex.rs:823-827`; `crates/marquee-server/src/middleware/extractors.rs:211-340`
  - **Root Cause:** `device_pair` / `device_code_approve` accept `SessionUser` instead of `WebSessionUser` and never forward `principal.session_provider`; paired device sessions hardcode `auth_provider = "pair_qr" | "pair_code"`, letting Forward-Auth users mint 90-day sliding `DeviceSession`s bypassing proxy revalidation and surviving provider disable/policy-tightening/unlink. Also `provider_session_revocations` omits `"local"` when `local_auth_enabled` transitions `true -> false`.
  - **Fix:** Require `WebSessionUser` on pairing routes; reject pairing from `forward_auth` sessions; propagate approving `auth_provider`/`auth_subject` onto `device_pairing_codes` and `sessions`; revoke `"local"` sessions when `local_auth_enabled` turns off.

- [ ] **H-02 — `provider_role_reconcile_modes` leaves stale IdP-synced `Admin`/elevated `user_roles` active for API keys & delegations**
  - **Slice:** `auth:sessions-providers-and-edge` *(Pod 2)*
  - **Locations:** `crates/marquee-core/src/settings/auth_reconcile.rs:91-151, 293-310, 345-367`; `crates/marquee-core/src/external_auth/identity/mod.rs:115-145`
  - **Root Cause:** Narrowing `group_role_map` (removing one group while another still maps to `"Admin"`) keeps `"Admin"` in `PruneUnmapped(keep)` so zero `source = provider` rows are pruned; lowering `default_role` while `group_role_map` is unchanged triggers zero role reconciliation. Web sessions get revoked, but API keys, calendar tokens, and background delegations keep elevated privileges indefinitely.
  - **Fix:** Only keep role `R` in `PruneUnmapped(keep)` if every `prev` group mapping to `R` still maps to `R` AND (if `prev.default_role == R`) `next.default_role == R`; also trigger reconciliation whenever `prev.default_role != next.default_role` with `group_role_map` configured.

### DB Rollups, Quality Scoring, Clone-to-Advanced & Backups/Restore (Slices 8, 9, 14)

- [ ] **H-03 — Offline rollup `file_meets_cutoff` / `parse_file_with_metadata` / `compute_file_cf_score` drift vs. live scoring**
  - **Slices:** `db:migrations-pools-and-rollups` + `acquisition:search-and-indexers` + `quality-and-routing:rules-and-sync` *(independently verified by Pods 1, 3 & 6)*
  - **Locations:** `crates/marquee-db/src/rollups/scoring.rs:117-169, 206-349`; `crates/marquee-db/src/rollups/profile_loader.rs:132-147`; `crates/marquee-db/src/rollups/mod.rs:141-147, 226-360, 418-431`; `crates/marquee-core/src/acquisition/search/matching/upgrade/mod.rs:245-315`
  - **Root Cause:** `file_meets_cutoff` ignores MB/min size bounds and `load_domain_quality_profile_in_tx` omits `quality_definitions` for Advanced/`inherit` profiles; `parse_file_with_metadata` drops probed `video_bit_depth` (from `media_info_json`) and persisted `media_files.revision`; `compute_file_cf_score` drops `release_year`, `is_daily_series`, `quality_tier_override`, per-episode `runtime_mins`, and multi-part movie bytes; multiple rollup callsites pass `None` for `RollupPolicy` (hardcoding `DEFAULT_SEADEX_MIN_BONUS_DELTA = 1500` instead of `AutomationSettings`).
  - **Fix:** Merge `quality_definitions` in `load_domain_quality_profile_in_tx`; enforce MB/min bounds (including daily unknown-runtime rules) in `file_meets_cutoff`; overlay `file.revision` and `video_bit_depth` in `parse_file_with_metadata`; populate full `ScoreContext` fields and resolve live `RollupPolicy` across all callsites.

- [ ] **H-04 — Quality tier ordering inversion between `simple_catalog.json` (`tv_stages`) and `CANONICAL_QUALITIES`**
  - **Slice:** `quality-and-routing:rules-and-sync` *(Pod 6)*
  - **Locations:** `crates/marquee-domain/data/simple_catalog.json:81-118, 234-249`; `crates/marquee-domain/src/quality/types.rs:20-38`; `crates/marquee-core/src/quality/validation/profiles.rs:182-187`; `crates/marquee-core/src/bootstrap/quality.rs:171-177, 253-258`
  - **Root Cause:** `tv_stages` orders `720p_web` < `1080p_hdtv` < `1080p_web`, while `CANONICAL_QUALITIES` ranks `Bluray-720p`/`WEBDL-720p`/`WEBRip-720p` (9–11) **above** `HDTV-1080p` (12), and `validate_profile_input` re-sorts Simple profiles into canonical order — causing TV Simple profiles to downgrade `HDTV-1080p` to `WEBRip-720p`. Also `bootstrap/quality.rs` seeds diverge from `simple_catalog.json` (`TV — Weekly 1080p`, `Watch ASAP (Movies)`, `Anime — Weekly Subbed`).
  - **Fix:** Align `tv_stages` ordering with `CANONICAL_QUALITIES` (or define media-type-aware tier ordering consistently across UI, validation, scoring, and summaries) and reconcile `bootstrap/quality.rs` seed tier lists.

- [ ] **H-05 — Multi-URL community bad-groups feed permanently deadlocks on mixed `200 OK` + `304 Not Modified`**
  - **Slice:** `quality-and-routing:rules-and-sync` *(Pod 6)*
  - **Locations:** `crates/marquee-integrations/src/quality_sync/bad_groups.rs:437` (`fetch_bad_groups_feed`); `crates/marquee-core/src/quality/sync/bad_groups.rs:144-160` (`apply_bad_groups_result`)
  - **Root Cause:** When 1 feed file returns `200 OK` and a sibling returns `304 Not Modified`, `partial` is set `true`; `apply_bad_groups_result` refuses to update `feed.groups` or `feed.url_etags` while stamping `last_synced_at = now` and `last_error = None`, permanently discarding all future bad-group updates forever.
  - **Fix:** Cache per-URL parsed groups (`url_groups`) and merge `304` hits from cache, or re-fetch `304` URLs without `If-None-Match` whenever any sibling URL returns `200`.

- [ ] **H-06 — `Clone to Advanced` hardcodes `min_format_score = 0` (hard-rejecting Simple soft penalties) & diverges on 5 core rules**
  - **Slice:** `quality-and-routing:rules-and-sync` *(Pod 6)*
  - **Locations:** `crates/marquee-core/src/quality/simple_clone.rs:146, 647-668, 703-715, 747, 766-863, 956`; `crates/marquee-domain/src/quality/scorer/mod.rs:308`
  - **Root Cause:** Soft Simple penalties (`stereo_safe -300`, `smart -100`, `prefer_theatrical -100`) become hard rejections under `min_format_score = 0` in Advanced Mode. Also: (1) `streaming_surround` misses `DTS:X` and requires `audio_channels`; (2) `smart` codec misses `1080i`/`480p`/`576p`/untagged and `h264_only` misses `XviD`/`DivX`/`VP9`/`MPEG2`/`VC-1`; (3) `anime-block-raw` is gated on `block_junk` and negating release group allows `[Erai-raws] ... [RAW]`; (4) `block-junk-post-title` matches position-0 years (`2001`, `1917`, `1984`, `2012`); (5) `prefer_dub`/`original_with_subs` double-score and `dub_only` accepts `[ENG SUB]` when `original_language` is `None`.
  - **Fix:** Compute `min_format_score` from active soft penalties (keeping hard blocks at `-10_000`) and align all 5 CF builders 1:1 with `simple/rules/*` with differential parity tests.

- [ ] **H-07 — `validate_known_setting_json` breaks `create_backup -> restore_backup` round-trip when `quality.bad_groups_feed.custom_url` has a query string, and skips `MediaManagementConfig::normalize()` / `HygienePolicy` bounds**
  - **Slice:** `system:backups-and-crypto` *(Pod 1)*
  - **Locations:** `crates/marquee-core/src/system/backups/validation/mod.rs:131-158, 212-243`; `crates/marquee-core/src/system/backups/validation/domains.rs:41-64`
  - **Root Cause:** Live save allows query strings on `bad_groups_feed.custom_url` (e.g. `?format=trash`, `?raw=1`), but backup restore calls `validate_base_url` which rejects any query string (`400 Bad Request`), making valid signed backups unrestorable. Also accepts `source: "custom"` with empty `custom_url`, unbounded `url_etags`, unnormalized `MediaManagementConfig`, and unbounded `HygienePolicy` fields.
  - **Fix:** Match `validate_bad_groups_custom_url` rules (query-preserving + `reject_cloud_metadata_url` + `<= 512` chars + `url_etags.len() <= 64`); call `parsed.normalize()` on `MediaManagementConfig` and apply `save_hygiene_policy` bounds in `validation/mod.rs`.

- [ ] **H-08 — SQLite DB swap unlinks `-wal`/`-shm` when `wal_checkpoint(TRUNCATE)` reports `busy != 0`, and `stage_database_restore` skips `SecretKey` decryptability check**
  - **Slice:** `system:backups-and-crypto` *(Pod 1)*
  - **Locations:** `crates/marquee-core/src/system/backups/db_restore/swap.rs:290-364, 366-397, 399-535`; `crates/marquee-core/src/system/backups/db_restore/mod.rs:58-199`; `validate.rs:41-193`
  - **Root Cause:** When another process holds an active WAL lock (`PRAGMA wal_checkpoint(TRUNCATE)` returns `busy != 0 || checkpointed < log`), `swap_sqlite_database_file` still unlinks `-wal`/`-shm` underneath the open connection (WAL corruption & lost pre-restore frames). And staging a `.sqlite` snapshot encrypted with an old rotated `SecretKey` succeeds with `200 OK` and bricks all 15 encrypted tables on restart.
  - **Fix:** Set a 5s `busy_timeout` and abort swap when `busy != 0 || checkpointed < log` (still allowing swap on corrupt/unopenable live DBs); verify AEAD decryptability against `SecretKey` in `stage_database_restore` and offline swap.

### Acquisition, CDH, Orphans, Delayed Grabs & Indexers (Slices 1–3)

- [ ] **H-09 — Orphan `/downloads` scanner omits `lookup_missing_ids` on bounded-history Usenet clients (SABnzbd/NZBGet)**
  - **Slice:** `acquisition:cdh-import` *(Pod 3)*
  - **Locations:** `crates/marquee-core/src/acquisition/orphans/scanner.rs:367-514` (`snapshot_healthy_clients_and_active_paths`)
  - **Root Cause:** Unlike `cdh/polling.rs` and `cdh/manual_import/mod.rs`, `snapshot_healthy_clients_and_active_paths` only calls `list_queue()`, so obfuscated `NeedsManualImport` downloads pushed past SABnzbd/NZBGet's 50–150 item history window vanish from `active_paths` and can be permanently deleted as orphans.
  - **Fix:** When `client_capabilities(ct).has_bounded_history_window`, invoke `adapter.lookup_missing_ids(&missing_ids)` under `ORPHAN_CLIENT_POLL_TIMEOUT` (fail-closed on RPC error/timeout) before populating `active_paths`.

- [ ] **H-10 — `cleanup_completed_files_best_effort` fails to strip `{category}` or apply remote path mappings to `seed_relocate_path` before `remove_dir_all`**
  - **Slice:** `acquisition:cdh-import` *(Pod 3)*
  - **Locations:** `crates/marquee-core/src/acquisition/cdh/finalize.rs:88-96, 481-503`
  - **Root Cause:** Compares `output_path` against raw `download_clients.seed_relocate_path` (e.g. `"/data/seeding/{category}"`), so expanded `"/data/seeding/movies"` or container-mapped paths bypass the protected-root check before `remove_dir_all`.
  - **Fix:** Strip `{category}` via `relocate_base_dir` and include both raw stripped and `apply_remote_path_mappings(...)` outputs in `seed_relocate_paths`.

- [ ] **H-11 — `is_delayed_grab_still_upgrade` scores `cand_ctx` with `item.runtime_mins` instead of per-episode `resolve_episodes_runtime_mins`**
  - **Slice:** `acquisition:grab-and-delay` *(Pod 3)*
  - **Locations:** `crates/marquee-core/src/acquisition/grab/delayed/execute.rs:456-480, 507-516`
  - **Root Cause:** Valid 90m double-length premiere/special delayed grabs on a 45m series pass live search, then fail `max_mb_per_min` during delayed-grab evaluation and get marked `Superseded` even with **0 files on disk**.
  - **Fix:** Load `ep_runtime_by_id` before constructing `cand_ctx` and pass `resolve_episodes_runtime_mins(&raw_ep_ids, &ep_runtime_by_id, item.runtime_mins)`.

- [ ] **H-12 — Prowlarr sync permanently fails updating synced indexers with `additional_params` when Prowlarr's URL or remote indexer ID changes**
  - **Slice:** `acquisition:search-and-indexers` *(Pod 3)*
  - **Locations:** `crates/marquee-core/src/acquisition/prowlarr.rs:380-384, 404`; `crates/marquee-core/src/acquisition/indexers/mod.rs:397-412`
  - **Root Cause:** Copies `"enc:..."` ciphertext `additional_params` verbatim into `update_indexer`, triggering `ensure_indexer_secret_reuse_allowed` failure whenever Prowlarr's `base_url` or proxy path (`/5/api` -> `/6/api`) changes.
  - **Fix:** Decrypt `additional_params` via `self.decrypt_indexer_field(...)` in `sync_prowlarr_with_cancel` before calling `update_indexer`.

### Scanner (incl. Uncommitted `path_rescan`/`stem_swap`), Organize, Targets & Catalog (Slices 10–12, 15)

- [ ] **H-13 *(uncommitted)* — Shared-folder multi-version isolation broken for Pass-2 codec-tag stem swaps**
  - **Slice:** `media:scanner-organize-and-fs` *(Pod 4)*
  - **Locations:** `crates/marquee-core/src/scanner/target_scan.rs:400-427, 514-541`
  - **Root Cause:** `ctx.sibling_owned_stems` holds only raw stems, not `normalize_stem_ignoring_codecs` stems. When Target A's file in a shared folder is transcoded (`x264.mp4 -> x265.mkv`) and Target B scans first, Target B steals the file and Target A then prunes its own original row.
  - **Fix:** Build `sibling_owned_norm_stems` / `own_norm_stems` via `normalize_stem_ignoring_codecs` (`len >= 3`) and exclude sibling-owned normalized stems.

- [ ] **H-14 *(uncommitted)* — Standalone movie stem-swap can hijack another standalone target's file**
  - **Slice:** `media:scanner-organize-and-fs` *(Pod 4)*
  - **Locations:** `crates/marquee-core/src/scanner/target_scan.rs:73-163, 279-290, 514-541`; `crates/marquee-core/src/scanner/target_scan_commit.rs:275-282`
  - **Root Cause:** `load_target_scan_context` only queries exact `FolderPath` siblings, so standalone `Movie (2024).mp4` swaps into existing standalone target `Movie (2024).mkv` without acquiring `target:folder` advisory lock or checking uniqueness.
  - **Fix:** Query same-root standalone targets into `sibling_owned_paths` and re-verify ownership under `target:folder:{rf_id}:{canon_folder}` advisory lock inside `commit_target_scan_changes`.

- [ ] **H-15 *(uncommitted)* — Arbitrary host filesystem symlink oracle & internal root path leak in `POST /api/v1/files/rescan`**
  - **Slice:** `media:scanner-organize-and-fs` *(Pod 4)*
  - **Locations:** `crates/marquee-core/src/scanner/path_rescan.rs:166-207`; `crates/marquee-core/src/media_fs/paths/mod.rs:116-135`
  - **Root Cause:** Returns raw `400 Validation("Symlink '/opt/...' is not permitted inside root '/mnt/nas/movies'")` for paths wholly outside configured roots, leaking host symlink existence and internal library root paths.
  - **Fix:** Only return `400` symlink errors when the candidate actually falls under a configured root; otherwise return generic `403 Forbidden("Path must lie within a configured library root folder")`.

- [ ] **H-16 *(uncommitted)* — `POST /api/v1/files/rescan` deduplication drops back-to-back transcode webhooks & weakens scan flags**
  - **Slice:** `targets:relocation-and-delete` *(Pod 4)*
  - **Locations:** `crates/marquee-server/src/routes/media/targets/files.rs:235-275`; `crates/marquee-core/src/jobs/mod.rs:196-205`
  - **Root Cause:** `rescan:target:{tid}` deduplicates against `running` jobs (dropping Episode 2's webhook if Episode 1's scan already walked the directory) and ignores `force_reprobe`/`prune_missing`/`refresh_media_servers` on coalescing.
  - **Fix:** Coalesce strictly against `queued` jobs (allowing 1 queued follow-up while 1 runs, serialized by `target_locks`) and OR-merge boolean flags when coalescing.

- [ ] **H-17 — In-place movie rematch omits active-download `409` lock check and leaks stale `pending_delayed_grabs` & `active_download_claims`**
  - **Slice:** `catalog:merge-and-rematch` *(Pod 4)*
  - **Locations:** `crates/marquee-core/src/catalog/refresh/movie.rs:240-415` (compare `series/persist.rs:195-232, 443-495`)
  - **Root Cause:** Allows an in-flight download of the old movie to import under the new TMDB identity and leaves delayed grabs/claims active for the wrong movie.
  - **Fix:** Mirror `series/persist.rs`: lock `version_targets -> tracked_downloads -> pending_delayed_grabs` inside `write_tx`, reject `importing`/`relocating` with `409`, cancel `pending` delayed grabs, and clear stale `active_download_claims`.

- [ ] **H-18 — `delete_media_item`, `delete_target`, and `remove_media_file` permanently unlink disk files *before* DB commit**
  - **Slice:** `targets:relocation-and-delete` *(Pod 4)*
  - **Locations:** `crates/marquee-core/src/targets/delete.rs:58-70, 114-116, 354-356, 422-427`; `crates/marquee-core/src/targets/files.rs:399-401`
  - **Root Cause:** Calling `delete_disk_files` before `write_tx_retry` causes irreversible file deletion when the DB transaction subsequently fails or returns `Conflict`; `delete_media_item` also reads `target_ids_to_lock` before locking.
  - **Fix:** Commit DB deletion first (or stage to `.marquee-del-*` with rollback on TX failure) and unlink/recycle strictly post-commit.

- [ ] **H-19 — Organize rewrites `media_subtitles.relative_path` before sidecar moves and misses lowercase `subs/`/`subtitles/` subdirs on Linux**
  - **Slice:** `media:scanner-organize-and-fs` *(Pod 4)*
  - **Locations:** `crates/marquee-core/src/importer/organize/mod.rs:102-145, 398-406`; `crates/marquee-core/src/importer/organize/fs_ops.rs:524-540`
  - **Root Cause:** Checks hardcoded `["Subs", "Subtitles"]` (case-sensitive) while subtitle discovery is case-insensitive, and calls `on_file_relocated_tx` (not `on_file_relocated_with_skipped_tx`) before sidecars move on disk.
  - **Fix:** Match `subs`/`subtitles` subdirs case-insensitively preserving actual casing, and relocate sidecars before commit (passing `skipped_sidecar_names` to `on_file_relocated_with_skipped_tx`).

- [ ] **H-20 — Missing `quality_profile.media_type` compatibility checks on targets & profile narrowing bypass for collections/targets**
  - **Slice:** `quality-and-routing:rules-and-sync` + `catalog-and-targets:metadata-and-crud` *(Pod 6)*
  - **Locations:** `crates/marquee-core/src/targets/crud/mod.rs:304-313`; `update.rs:138-151`; `bulk.rs:124-133`; `crates/marquee-core/src/quality/profiles.rs:429-480`
  - **Root Cause:** Target create/update/bulk-edit omit `profile.media_type == "any" || profile.media_type == lib.media_type`; `find_incompatible_profile_ref_tx` checks only `libraries` and `library_routing_rules`, missing `collections` and `version_targets`.
  - **Fix:** Enforce profile/library `media_type` compatibility in target create/update/bulk-edit (`400`) and check `collections` + `version_targets` in `find_incompatible_profile_ref_tx`.

- [ ] **H-21 — TVDB `/updates` watermark stalls for up to 14 days when any unrelated item fails in the same refresh batch**
  - **Slice:** `catalog-and-targets:metadata-and-crud` *(Pod 6)*
  - **Locations:** `crates/marquee-core/src/catalog/jobs/metadata_refresh.rs:345-392, 427-460`
  - **Root Cause:** Discards `boosted_selected` (`let _ = boosted_selected;`) and tracks all 200 `item_ids` in `boosted_track_set`, so one 404 TMDB movie blocks `tvdb:last_updates_sync_unix`. Also drops boosted shows refreshed after `prev_cursor` even if updated again later.
  - **Fix:** Populate `boosted_track_set` strictly from `boosted_selected`, and compare `last_metadata_sync_at` against the item's max TVDB update `record.timestamp`.

- [ ] **H-22 — Truncated TVDB episode pagination triggers destructive pruning in `fetch_series_seasons_by_ordering`**
  - **Slice:** `catalog-and-targets:metadata-and-crud` *(Pod 6)*
  - **Locations:** `crates/marquee-core/src/catalog/refresh/enrich.rs:265-307`; `crates/marquee-integrations/src/metadata/tvdb/episodes.rs:124-137`
  - **Root Cause:** Discards `TvdbEpisodesFetch.truncated` and hardcodes `full_sync_succeeded = true`, pruning valid unlinked episodes past `MAX_EPISODE_PAGES` / `MAX_SERIES_EPISODES`.
  - **Fix:** Call `series_episodes_in_language_conditional_with_meta` and return `!fetch.truncated`.

### Sidecars: Retention, Subtitles & Import Lists (Slice 17)

- [ ] **H-23 — `DowngradeToSibling` ignores `ensure_sibling_library_id`, forces `MonitorPreset::All` on partial series, deadlocks retirement on unaired episodes, and corrupts standalone movie `folder_path`**
  - **Slice:** `sidecars:requests-invites-and-lists` *(Pod 7)*
  - **Locations:** `crates/marquee-core/src/retention/execute.rs:106-152, 995-1079, 1278-1370`
  - **Fix:** Filter sibling lookups by `dest_lib_id`, order `root_folders` by `IsDefault DESC, Id ASC`, strip video extensions for standalone movie `folder_path`, mirror only downloaded/monitored episodes (`MonitorPreset::None` + `set_episode_monitoring`), and consider non-empty `src_ep_ids` covered when `src_ep_ids.is_subset(&sib_ep_ids)`.

- [ ] **H-24 — `RollingSeriesWindow` ignored by `preview_rule` and `evaluate_rule_candidates` (infinite Leaving-Soon push spam loop)**
  - **Slice:** `sidecars:requests-invites-and-lists` *(Pod 7)*
  - **Locations:** `crates/marquee-core/src/retention/preview.rs:556-618`; `crates/marquee-domain/src/retention.rs:607-695`; `crates/marquee-core/src/retention/execute.rs:1098-1161, 1240-1305`
  - **Fix:** Compute only excess prunable episode files beyond `keep_newest_episodes` in `preview_rule` (skip targets with 0 excess files, report only excess bytes), and skip writing `retention_history` when `files_recycled == 0`.

- [ ] **H-25 — `SubtitleService::sync_subtitle_timing` overwrites and deletes a concurrently installed replacement sidecar on `CoreError::NotFound`**
  - **Slice:** `sidecars:requests-invites-and-lists` *(Pod 7)*
  - **Locations:** `crates/marquee-core/src/subtitles/engine.rs:1349-1463`
  - **Fix:** Snapshot original bytes (or write to temp file) and verify inside `write_tx_retry` that `media_subtitles(id)` still exists and owns `relative_path` before replacing; on rollback, restore snapshot or verify no surviving row references `relative_path` before unlinking.

- [ ] **H-26 — `SubtitleService::resolve_file_context_read` matches `"tmdb"` instead of `"tmdb_movie" | "tmdb_tv"`**
  - **Slice:** `sidecars:requests-invites-and-lists` *(Pod 7)*
  - **Locations:** `crates/marquee-core/src/subtitles/engine.rs:176-207`
  - **Root Cause:** Leaves `ctx.tmdb_id` permanently `None`, breaking `OpenSubtitles`/`SubDL` TMDB lookup and Anime movie `AnimeTosho`/`Jimaku` lookups.
  - **Fix:** Match `"tmdb_movie" | "tmdb_tv" | "tmdb"`.

- [ ] **H-27 — `ImportListService::reconcile_sync_level` deletes/unmonitors still-listed or user-requested targets due to `"series"` vs `"anime"` `media_type` drift**
  - **Slice:** `sidecars:requests-invites-and-lists` *(Pod 7)*
  - **Locations:** `crates/marquee-core/src/import_lists/reconcile.rs:58-198, 285-353`
  - **Fix:** Normalize `(media_type, tmdb_id)` keys to `"movie"` vs `"tv"` (`"series" | "anime"`), record provenance when `AddToLibrary` matches an existing target, and skip removal/unmonitoring when active `media_requests` reference `version_target_id`.

### Arr Migration Phase 2 Hardening (Slice 16)

- [ ] **H-28 — `/api/v1/system/migrations/arr/*` DTOs omit Phase-2 scope fields, `media_servers` count, and Phase-2 preview diffs** *(slated for Wave P2-3)*
  - **Slice:** `core:jobs-outbox-and-integrations` *(Pod 5)*
  - **Locations:** `crates/marquee-server/src/routes/system/arr_migration.rs:106-143, 236-254, 317-365`
  - **Fix:** Expose the 5 Phase-2 booleans + `history_window`, `media_servers`, and all 6 Phase-2 `ArrMigrationEntityDiffDto` fields; regenerate `ui/openapi.json` & `ui/src/api/schema.d.ts`.

- [ ] **H-29 — Unvalidated `indexers.api_path`, `additional_params`, `categories`, and `seed_ratio_limit` in `map_arr_indexer` & `commit_indexers`**
  - **Slice:** `core:jobs-outbox-and-integrations` *(Pod 5)*
  - **Locations:** `crates/marquee-integrations/src/arr_import/phase2_mapping.rs:365-439`; `crates/marquee-core/src/arr_migration/commit_phase2.rs:514-615`
  - **Fix:** Normalize missing leading `/` on relative `apiPath` and run `validate_http_url_no_creds`, `validate_api_path`, `validate_additional_params`, `validate_indexer_categories`, and `validate_seed_ratio_limit`.

- [ ] **H-30 — Wrong `DownloadClientOptions` JSON keys, missing Blackhole `watchFolder -> seed_relocate_path`, and empty `""` categories on migrated download clients**
  - **Slice:** `core:jobs-outbox-and-integrations` *(Pod 5)*
  - **Locations:** `crates/marquee-integrations/src/arr_import/phase2_mapping.rs:180-195, 234-261`; `crates/marquee-core/src/arr_migration/commit_phase2.rs:303-365`; `crates/marquee-domain/src/download_options.rs:24-45`
  - **Fix:** Serialize typed `DownloadClientOptions` (`qbit_sequential_download`, `qbit_first_last_piece_prio`); map Blackhole `watchFolder` to validated `seed_relocate_path`; default blank categories via `normalize_category` (still merging on `ReuseIdentical`).

- [ ] **H-31 — Plaintext Plex Watchlist RSS UUID in `import_lists.config_json`, unredacted grab URL passkeys in `activity_history.details_json`, and unredacted `preview.warnings`**
  - **Slice:** `core:jobs-outbox-and-integrations` *(Pod 5)*
  - **Locations:** `crates/marquee-integrations/src/arr_import/phase2_mapping.rs:885-913, 969-1017`; `crates/marquee-core/src/arr_migration/preview.rs:647-707`
  - **Fix:** Route `rss.plex.tv` URLs in `rssimport` to `PlexImportMode::Rss` with URL stored encrypted in `secret_enc`; scrub every `Value::String` in `activity_history.details_json` via `redact_secrets_in_text`; redact `warnings` & `root_mapping_issues` in `inspect`, `preview`, and `execute`.

### Read Models & Frontend UI (Slices 18–19)

- [ ] **H-32 — PostgreSQL `NULLS FIRST` drops all rated titles in Matchmaker & breaks recency ordering in Personal Taste**
  - **Slice:** `read-models-and-ui:display-and-shell` *(Pod 8)*
  - **Locations:** `crates/marquee-core/src/read_models/matchmaker.rs:840-844`; `crates/marquee-core/src/read_models/taste.rs:89-95`
  - **Fix:** Use `order_by_with_nulls(..., Order::Desc, NullOrdering::Last)` on `ImdbRating`, `TmdbRating`, and `LastWatchedAt`.

- [ ] **H-33 — Private personal lists (`shared_with_users = false`) disclosed to other household users in Matchmaker**
  - **Slices:** `read-models-and-ui:display-and-shell` + `sidecars:requests-invites-and-lists` *(independently verified by Pods 7 & 8)*
  - **Locations:** `crates/marquee-core/src/read_models/matchmaker.rs:479-515, 583-650`
  - **Fix:** Restrict Matchmaker household sharing to `user_watchlist_items` (or only personal `import_lists` with `multi_user_sharing_enabled && shared_with_users`), and strip `shared_user_ids`/`shared_usernames` on single-seed room cards.

- [ ] **H-34 — Stale `automationBase` + unstripped `orphan_scan_roots` on `PUT /api/v1/settings/automation` clobbers concurrent edits and trips `403 AdminSession`**
  - **Slice:** `ui:stateful-and-settings` *(Pod 8)*
  - **Locations:** `ui/src/views/settings/MediaManagementSettingsView.vue:215-221`; `ui/src/components/quality/sync/SeadexScoringCard.vue:44-53`; `ui/src/components/quality/ReleaseAndDelayTab.vue:76-82`; `ui/src/views/settings/DownloadsSettingsView.vue:278-288`; `ui/src/views/settings/IndexersSettingsView.vue:174-187`
  - **Fix:** Add shared `patchAutomationSettings(patch)` in `ui/src/api/settings.ts` that fetches fresh state, strips `orphan_scan_roots`/`min_orphan_age_hours`/`orphan_health_threshold_gb` (unless explicitly edited by Storage Hygiene), sets `cross_seed_api_key: null`, and merges only caller-owned fields.

- [ ] **H-35 — Creating a quality profile while another has unsaved edits causes `QualityProfileEditor` to overwrite the OLD profile**
  - **Slice:** `ui:stateful-and-settings` *(Pod 8)*
  - **Locations:** `ui/src/components/quality/QualityProfileEditor.vue:129-161, 316-320`
  - **Fix:** Clear `dirty.value = false; draft.value = null;` in `handleProfileCreated` and check `draft.value.id !== selectedId.value` in the `props.profiles` watcher.

- [ ] **H-36 — Async `watch(activeTab)` wipes `editingProfileId` in `QualitySettingsView`; setting Advanced Anime profile to `media_type = 'any'` evicts it from editor**
  - **Slice:** `ui:stateful-and-settings` *(Pod 8)*
  - **Locations:** `ui/src/views/settings/QualitySettingsView.vue:124-126, 179-181, 202-222`
  - **Fix:** Add `{ flush: 'sync' }` (or tab-click handler) on `watch(activeTab)`, and include `media_type === 'any'` in `animeProfiles` (or switch to `movies` tab on save).

- [ ] **H-37 — Dead `applyingRoutingEval` guard (`flush: 'pre'`) in `VersionTargetFormModal` overwrites matched routing rules & double-evaluates**
  - **Slice:** `ui:stateful-and-settings` *(Pod 8)*
  - **Locations:** `ui/src/components/media/target/VersionTargetFormModal.vue:111, 137-151, 296-303, 343-366`
  - **Fix:** Add `{ flush: 'sync' }` to `watch(() => form.library_id)` (or clear guard in `nextTick`) and suppress duplicate initial eval in `hydrateCreateForm()`.

- [ ] **H-38 — Plaintext secrets, API keys, passwords, and Plex discovery tokens retained in reactive state after closing 10 modals**
  - **Slice:** `ui:stateful-and-settings` *(Pod 8)*
  - **Locations:** `DownloadClientFormModal.vue:230`, `IndexerFormModal.vue:177`, `NotificationChannelModal.vue:156`, `MediaServerFormModal.vue:138`, `IamUserModal.vue:131-137`, `AddRequesterUserModal.vue:59`, `BulkPlexImportModal.vue:90-95, 199-200, 406-416`, `TmdbConfigModal.vue:46-57`, `TvdbConfigModal.vue:55-68`, `ProwlarrSyncTab.vue:47-51`
  - **Fix:** Scrub all secret/password/token fields and `showSecrets` toggles in the `!isOpen` branch of `watch(() => props.open)` and in `onBeforeUnmount`.

- [ ] **H-39 — Broken post-migration link `<RouterLink to="/libraries">` in `ArrMigrationWizard`**
  - **Slice:** `ui:stateful-and-settings` *(Pod 8)*
  - **Locations:** `ui/src/components/settings/system/ArrMigrationWizard.vue:546`
  - **Fix:** Link to `/settings/libraries` (or `/library/${firstLibraryId}` when available).

- [ ] **H-40 — Requester-only users (`requests.create` without `library.view`) hit `403` artwork on Mobile Home and broken `/media/:id` redirects across 6 views**
  - **Slice:** `read-models-and-ui:display-and-shell` *(Pod 8)*
  - **Locations:** `crates/marquee-core/src/read_models/mobile.rs:756-768`; `ui/src/views/discover/DiscoverView.vue:82-85`; `MatchmakerView.vue:85-90`; `MatchmakerSwipeDeck.vue:105-115`; `PersonView.vue:208-213`; `useGlobalSearch.ts:482-485`; `RewindView.vue:257, 274, 285, 336`
  - **Fix:** Only rewrite `in_flight_requests` posters to `local_poster_url` when `can_view_library` is true; check `auth.hasPermission('library.view')` before linking to `/media/:id`, falling back to `/discover/${mediaType}/${tmdbId}` (including non-library credits for non-managers in `PersonView.vue`).

---

## MEDIUM Findings (38)

### DB, Migrations, Locks & Backups (Slices 5, 6, 8, 9, 15)

- [ ] **M-01:** `is_transient_error_text` (`crates/marquee-db/src/pools/tx.rs:341-366`) uses unscoped `"23505"`/`"23503"`/`"23502"`/`"23514"` substring checks that suppress `write_tx_retry` on genuine PG `40P01` deadlocks when PID/XID/ID contains those digits — scope them to SQLSTATE tokens like `40p01`/`40001`. *(Pod 1)*
- [ ] **M-02:** `m20270112_000043_subtitle_provider_sub_id_text::down()` (`crates/marquee-db/src/migration/m20270112_000043_subtitle_provider_sub_id_text.rs:116-143, 391-408`) runs destructive dedup/truncation outside `run_sqlite_table_rebuild`'s `BEGIN IMMEDIATE` transaction — move inside the SQLite rebuild closure. *(Pod 1)*
- [ ] **M-03:** `secret_binding.rs:58-186` lacks symmetric `seen_*_secrets && !seen_*` guard on signed partial snapshots; `ImportListService::config_store()` (`crates/marquee-core/src/import_lists/settings.rs:75-77`) allocates a throwaway `ConfigStore` bypassing `AppRuntime` cache invalidation — reject unpaired secret keys and inject shared `ConfigStore`. *(Pod 1)*
- [ ] **M-04:** PG `40P01` AB/BA deadlock cycles (omitted `users FOR UPDATE` + non-retrying `write_tx`) in `delete_api_key_with_audit` (`crates/marquee-core/src/auth/api_keys.rs:445-476`) and `plex_link_poll` (`crates/marquee-core/src/external_auth/plex.rs:650-767`) vs `delete_user`/`unlink_plex_account` — lock `users FOR UPDATE` first and use `.write_tx_retry`. *(Pod 2)*
- [ ] **M-05:** PG locking gaps & unmapped FK `500`s: `quality/sync/apply.rs:231` omits `DefaultDailyQualityProfileId` lock; unlocked tags/FKs in `targets/bulk.rs`, `quality/{release_profiles,delay_profiles,profiles}.rs`, `libraries/crud.rs`, `targets/crud/mod.rs`, `catalog/episodes/{file_links,anime_correlation}.rs` (also recompute rollups when `air_ts_changed > 0`), and `catalog/collections/queries.rs`. *(Pod 6)*

### Acquisition, History, Blocklist & Arr v3 (Slices 1, 3, 4, 7)

- [ ] **M-06:** `mark_tracked_download_failed` (`crates/marquee-core/src/acquisition/history/mod.rs:682-732`) passes 64-char BitTorrent v2 `td.external_id` instead of matched 40-char `live_item.external_id` to `client_queue_shares_payload_path` and `try_remove_failed_from_client`. *(Pod 3)*
- [ ] **M-07:** `find_existing_blocklist_id_tx` and `is_release_blocklisted` (`crates/marquee-core/src/acquisition/history/blocklist.rs:234-275, 599-665`) diverge from `BlocklistMatcher` on protocol scoping, title normalization, v2 hybrid hashes, and SQLite Unicode case-folding. *(Pod 3)*
- [ ] **M-08:** Uncapped `test_res.message` in `download_clients.last_error` (`crates/marquee-core/src/acquisition/clients/mod.rs:492-514`, uncommitted) and silent drop of `id <= 0` / missing target IDs on `POST /releases/search-bulk` (`crates/marquee-server/src/routes/acquisition/indexers/search.rs:133-155`). *(Pod 3)*
- [ ] **M-09:** Arr v3 `validate_arr_path_and_folder` (`crates/marquee-arr-v3/src/media/scope_queries.rs:427-507`) returns unstripped absolute `folder`, discards derived root, and allows cross-root `path`/`folder` mismatch. *(Pod 2)*

### Arr Migration, Notifications, qBittorrent & Download Clients (Slice 16)

- [ ] **M-10:** `commit_history_chunked` (`crates/marquee-core/src/arr_migration/commit_phase2.rs:1192-1225`) drops 11 of 12 episode history rows on Sonarr season-pack imports due to `(event_type, source_title, timestamp_sec)` collision — include `local_ep`/`local_mid` and skip fallback tuple matching when both carry `(arr_source_kind, arr_history_id)`. *(Pod 5)*
- [ ] **M-11:** Migrated notification channels (`crates/marquee-integrations/src/arr_import/phase2_mapping.rs:519-705`) re-enable disabled/incomplete `*arr` connections, mis-map Webhook Basic Auth to non-existent `token`, and over-range Pushover priority `2` (runtime clamps `-2..=1`). *(Pod 5)*
- [ ] **M-12:** `ArrMigrationService::preview` (`crates/marquee-core/src/arr_migration/preview.rs:212-770`) diverges from `execute` on intra-snapshot name collisions and re-run catalog counts. *(Pod 5)*
- [ ] **M-13 *(uncommitted)*:** `qbittorrent/auth.rs` `send_authed_preserve_business_403` (`crates/marquee-integrations/src/downloads/qbittorrent/auth.rs:288-332`) loses business `403` error body after cookie refresh and omits concurrent-refresh `c == failed_cookie` guard. *(Pod 5)*
- [ ] **M-14:** Defense-in-depth: `HttpDownloadClient` adapters (`crates/marquee-integrations/src/downloads/qbittorrent/mod.rs:62-64` & siblings) do not call `reject_cloud_metadata_url` at request time (literal-IP DNS resolver bypass). *(Pod 5)*

### Scanner, Targets, Catalog & Quality (Slices 10–12, 14–15)

- [ ] **M-15 *(uncommitted)*:** `crates/marquee-core/src/scanner/stem_swap.rs:56` clippy lint (`clippy::manual_pattern_char_comparison`) fails `cargo clippy --workspace --all-targets -- -D warnings`. *(Pod 4)*
- [ ] **M-16 *(uncommitted)*:** Standalone movie stem-swap during `scan_library` (`library_scan.rs:190-200`, `scan_indexing.rs:42-120`) creates duplicate 0-target orphan `media_items` & double-scans target — check `existing_target_id` first. *(Pod 4)*
- [ ] **M-17 *(uncommitted)*:** Standalone movie path resolution & stem-swap fail for uppercase extensions (`.MP4`, `.AVI`) and codec-tag renames (`path_rescan.rs:106-143`, `target_scan.rs:73-163`). *(Pod 4)*
- [ ] **M-18 *(uncommitted)*:** Unmapped series file matched by Pass-1 exact stem-swap creates orphan `media_files` row with 0 episodes (`target_scan.rs:766-805`). *(Pod 4)*
- [ ] **M-19 *(uncommitted)*:** Transient `ffprobe` failure on stem-swap permanently freezes stale `.mp4` codec/stream metadata (`target_scan.rs:845-899`) — store probe-failed sentinel instead. *(Pod 4)*
- [ ] **M-20 *(uncommitted)*:** Stem-swap conflict fallback in `upsert_target_media_files_in_tx` (`scanner/persistence.rs:124-137`) bypasses `file_hooks.before_file_deleted_tx`. *(Pod 4)*
- [ ] **M-21 *(uncommitted)*:** Multi-target rescan job aborts remaining targets on single `NotFound` (`scanner/jobs.rs:125-146`); nested-root fallback gap in `path_rescan.rs:175-185`; `rescan_file_path` (`routes/media/targets/files.rs:227`) uses `check_interactive_rate_limit` instead of `check_ops_rate_limit`. *(Pods 4 & 6)*
- [ ] **M-22:** Missing `TargetLifecycleHook::on_target_changed_tx` in `remove_media_file` (`targets/files.rs:468-525`) and `assign_file_episodes` (`catalog/episodes/file_links.rs:125-150`). *(Pod 4)*
- [ ] **M-23:** `delete_media_item` & `delete_target` (`targets/delete.rs:150-175, 384-415`) query `seasons` before acquiring `catalog:media:{id}` lock (narrow PG artwork deadlock window). *(Pod 4)*
- [ ] **M-24:** Inherited `default_label` omitted in `preview_reconcile` (`routing/evaluate.rs:341-425`), `collection_sync.rs:469`, and Daily promotion (`catalog/refresh/series/persist.rs:390-404`), plus `series_type` transition misses `rescore_files`. *(Pod 6)*
- [ ] **M-25:** Direct target update & bulk-edit omit cross-item `(root_folder_id, folder_path)` collision checks (`targets/crud/update.rs:148-192`, `targets/bulk.rs:146-152`). *(Pod 6)*
- [ ] **M-26:** Invalid/foreign `episode_ids` silently ignored (`200 OK`) on `PATCH /episodes/monitoring` (`targets/monitoring.rs:175-256`). *(Pod 6)*
- [ ] **M-27:** Empty TVDB `"absolute"` response poisons `eps_key` ETag cache during conditional refresh (`catalog/refresh/conditional.rs:235-285`). *(Pod 6)*
- [ ] **M-28:** Misc quality/catalog parity: unredacted TMDB v3 `?api_key=` in error/log paths (`collections/sync.rs:309`, `refresh/enrich.rs:42,205`, `jobs/collection_sync.rs:102,272`); Profilarr `bluray_raw` mis-mapped as `REMUX` instead of `BRDISK` (`crates/marquee-integrations/src/quality_sync/sync/mapper/profilarr.rs:19`); `delete_profile` inline (`<= 50` targets) leaves stale `custom_format_score`; `prefilter.rs` vs `apply.rs` sync drift; unsanitized fallback folder name in `collection_sync.rs:459-464`. *(Pod 6)*

### Sidecars: Import Lists, Watchlists, Subtitles & Requests (Slice 17)

- [ ] **M-29:** Cross-library `(target_library_id, root_folder_id)` mismatch + 128-char UTF-8/control-char validation drift + missing PG advisory lock in `import_lists/migration_hook.rs:80-222` & `import_lists/validation.rs:274-467` (and mutable duplicate-name tracking in `arr_migration/preview.rs:655-700`). *(Pod 7)*
- [ ] **M-30:** Queued per-list / per-user sync jobs for newly disabled users still perform external HTTP fetches, OAuth token rotations, and DB writes (`import_lists/sync/mod.rs:105-296`, `watchlist/{plex_sync,mdblist_sync,trakt/sync}.rs`). *(Pod 7)*
- [ ] **M-31:** Disabled users' `user_watchlist_items` permanently block Retention & `WatchlistLookup` performs an unchunked full-table scan (`watchlist/mod.rs:285-334`). *(Pod 7)*
- [ ] **M-32:** Multi-instance subtitle provider download mismatch (omits `provider_id` and ignores `backoff_until`/`quota_remaining`) + missing `check_ops_rate_limit` on `download_subtitle`/`upload_subtitle`/`blocklist_replace_subtitle` (`subtitles/engine.rs:1022-1035`, `routes/subtitles/mod.rs:514-605`). *(Pod 7)*
- [ ] **M-33:** Anime `also_request_prequel_tmdb_ids` omits prequel cost in `TvQuotaMode::Season` (`requests/service/create.rs:185-484`) & `RequestFileLifecycleHook` not registered on `ScannerService` so manual scans don't auto-resolve `remediating` media issues (`runtime.rs:323-355`). *(Pod 7)*

### Read Models, System Diagnostics & Frontend UI (Slices 18–19)

- [ ] **M-34:** Cross-issuer identity collision (`provider_issuer` ignored) & ignored `period` filter in Rewind Tastemaker (`read_models/rewind.rs:202-260`, `ui/src/views/account/RewindView.vue:313-358`). *(Pod 8)*
- [ ] **M-35:** Unrate-limited full-table analytics scan (`GET /api/v1/analytics/library`) & cache-bypass GitHub API amplification via `?branch=...` on `GET /api/v1/system/update-check` (`routes/analytics.rs:166-178`, `routes/system/updates.rs:146-156`). *(Pod 8)*
- [ ] **M-36:** `tail_logs` and `read_log_file_redacted` (`system/logs.rs:116-237`) accept compressed `.gz`/`.zst`/`.zip` archives hidden by `list_log_files`, feeding binary bytes through UTF-8 lossy redaction. *(Pod 8)*
- [ ] **M-37:** UI correctness & subpath bugs: `PUBLIC_URL` subpath fallback gap in `ui/src/lib/artwork.ts:47-128`; TV Series file-size preset falsely displaying "Custom" after Apply/Discard (`FileSizeLimitsTab.vue:259, 297`); Quick-Fill custom `defaultLabel` overwritten by async `watch(() => form.preset)` (`CreateProfileModal.vue:85-129`); missing `?tab=` URL sync on `RetentionSettingsView.vue:60` & `SubtitlesSettingsView.vue:67`. *(Pod 8)*
- [ ] **M-38:** Missing async stale-response sequence guards across 14 settings/modal/view loaders & connection testers (`AnalyticsView`, `MatchmakerView`, `RetentionSettingsView`, `BulkPlexImportModal`, `BulkJellyfinImportModal`, `PlexAuthModal`, `JellyfinAuthTab`, `PairDeviceModal`, `useArrMigrationWizard`, plus 6 connection-test handlers) and uncancelled unmount timers (`useLibraryBrowse.ts`, `GeneralSettingsView.vue`). *(Pod 8)*

---

## Recommended Execution Waves

1. **Wave A — Critical Data-Safety (Queue, Subtitles, Merge & Retention):** `C-01`..`C-04`, `H-18`, `H-19`, `H-23`..`H-27`, `M-31`..`M-33`
2. **Wave B — Security, Auth/IAM & Arr Migration Hardening (+ Wave P2-3):** `C-05`, `C-06`, `H-01`, `H-02`, `H-28`..`H-31`, `M-04`, `M-09`..`M-12`, `M-14`, `M-29`, `M-30`, `M-36`
3. **Wave C — Scoring Parity, Quality Profiles, Backups & DB Pools:** `H-03`..`H-08`, `H-11`, `H-20`, `M-01`..`M-03`, `M-05`, `M-24`, `M-28`
4. **Wave D — Acquisition, Scanner (`path_rescan`/`stem_swap`), Catalog & Targets:** `H-09`, `H-10`, `H-12`..`H-17`, `H-21`, `H-22`, `M-06`..`M-08`, `M-13`, `M-15`..`M-23`, `M-25`..`M-27`
5. **Wave E — Read Models & Frontend UI Polish:** `H-32`..`H-40`, `M-34`, `M-35`, `M-37`, `M-38`
