# Marquee v3.0 — Seeding Lifecycle, Dead-Tracker Reaper & Orphan Hygiene Specification

> **Status:** Approved Design (Decisions Locked In — Milestone `v3.0-M2`)  
> **Parent Blueprint:** [`V3_DESIGN.md`](./V3_DESIGN.md) · **Baseline:** [`AGENTS.md`](../AGENTS.md)

> [!IMPORTANT]
> **Goal:** Replace **`qbit_manage` / `tqm`** natively inside `marquee-integrations::downloads` and `marquee-core::acquisition`—preventing silent terabyte disk leaks in `/downloads`, reaping dead/trumped private-tracker seeds, and protecting `cross-seed` sibling torrents from accidental payload deletion.
>
> **Locked Scope & Security Boundary:** Built-in `.rar`/`.7z` archive extraction (`Unpackerr`) is **explicitly excluded** from Marquee v3.0. Parsing untrusted multi-volume Scene archives inside the server process introduces unnecessary memory-corruption/decompression attack surface for a legacy format; Marquee's existing `block_packed_archives` / `packed_archive_wait_mins` hygiene policy in [`hygiene.rs`](../crates/marquee-domain/src/hygiene.rs) remains the right boundary.

---

## 1. Three Core Gaps Closed Beyond Marquee v2

Marquee v2 already supports per-indexer `seed_ratio_limit`, `seed_time_limit_mins`, `season_pack_seed_time_mins`, `freeleech_mode`, and `skip_stalled_strikes` ([`entities/indexers.rs`](../crates/marquee-db/src/entities/indexers.rs)), plus qBittorrent `is_fatal_tracker_error` ([`downloads/types.rs`](../crates/marquee-integrations/src/downloads/types.rs)). Three surgical additions complete 100% of everyday `qbit_manage` workflows:

```mermaid
flowchart TD
    POLL["CDH Client Queue Poll (qBit / Transmission / Deluge / rTorrent)"] --> SEED{"State == ImportedSeeding?"}
    SEED -- "Goal Met OR Fatal Tracker Error >= Grace" --> XSEED{"Any Other Live Torrent Shares Payload Path?"}
    XSEED -- "Yes (Cross-Seed Sibling Active!)" --> META["adapter.remove(hash, delete_files = false)"]
    XSEED -- "No (Sole Owner)" --> FULL["adapter.remove(hash, delete_files = true) + Confined Local Cleanup"]
    POLL --> ORPH["Orphan /downloads Audit (All Enabled Clients Online?)"]
    ORPH -- "Any Client Unreachable" --> ABORT["Fail-Closed Abort (0 Orphans Flagged)"]
    ORPH -- "All Clients Healthy" --> DIFF["Diff Disk Entries (mtime >= 48h) vs Live Client Paths + Non-Terminal DB Rows"]
```

---

## 2. Capability 1 — Cross-Seed-Safe Payload Removal (Fixing the `delete_files = true` Trap)

### The Real-World Bug in Standard `*arr` CDH
In [`cdh/finalize.rs`](../crates/marquee-core/src/acquisition/cdh/finalize.rs), Marquee checks `has_non_terminal_sibling_for_external_id` before calling `adapter.remove(ext_id, true)`. However, when a user runs `cross-seed` (via Marquee's `cross_seed_webhook_url`), `cross-seed` injects a **second torrent on Tracker B with a different `infohash`** that Marquee does not track in `tracked_downloads`. If `cross-seed` uses direct data-path sharing (pointing both torrents at `/downloads/Movie.2026.1080p-FLUX` without separate hardlink trees), calling `remove(hash_A, delete_files = true)` wipes the files off disk while Torrent B is still actively seeding.

### Engineering Fix
Before **any** automated post-import or post-seed removal (`finalize.rs` and `cycle.rs`):
1. Resolve the target torrent's **leaf payload path** (`canonical_payload_key`, joining `save_path` with the torrent's root file/directory name—or comparing exact normalized `TorrentFileEntry` file paths—applying `remote_path_mappings`, and **never** comparing a bare shared category parent directory like `/downloads/movies` or `/downloads/tv`).
2. Compare against **every other torrent currently present in that client's live `QueueItem` snapshot** (`other.external_id != target.external_id`):
   - **Exact or overlapping leaf payload path match** (`is_equal_or_ancestor_norm(target_leaf_path, other_leaf_path)` or `is_equal_or_ancestor_norm(other_leaf_path, target_leaf_path)`):
     - Call **`adapter.remove(ext_id, false)`** (removes Torrent A's `.torrent` metadata entry from the client while leaving the shared payload files untouched on disk for Torrent B).
   - **No live client sibling shares the leaf payload path:**
     - Proceed with **`adapter.remove(ext_id, true)`** (and `cleanup_completed_output_path` for rTorrent/Usenet where `remove_deletes_completed_files == false`).

---

## 3. Capability 2 — Cross-Client Dead-Tracker ("Trumped / Unregistered") Reaper

### Extending `supports_tracker_error` Across All Torrent Clients
Reuse `is_fatal_tracker_error` ([`downloads/types.rs`](../crates/marquee-integrations/src/downloads/types.rs)) across all four RPC torrent adapters using fields already available in their poll calls:
- **qBittorrent:** Existing `/api/v2/torrents/trackers` inspection on stalled/errored/seeding items.
- **Transmission:** Include `trackerStats` (`lastAnnounceResult`, `lastAnnounceSucceeded`) in `torrent-get` fields ([`transmission.rs`](../crates/marquee-integrations/src/downloads/transmission.rs)).
- **Deluge:** Include `tracker_status` in `web.update_ui` / `core.get_torrents_status` keys ([`deluge/mod.rs`](../crates/marquee-integrations/src/downloads/deluge/mod.rs)).
- **rTorrent:** Include `d.message=` in `d.multicall2` ([`rtorrent/mod.rs`](../crates/marquee-integrations/src/downloads/rtorrent/mod.rs)).
- **Seed-Time Enforcement Fallback:** For clients without native per-torrent seed-time stop (`supports_seed_time_limit == false`: Transmission, Deluge, rTorrent), Marquee's CDH loop (`is_seeding_finished` in [`cdh/mod.rs`](../crates/marquee-core/src/acquisition/cdh/mod.rs)) already evaluates `seed_time_secs >= limit_secs`—ensuring Transmission, Deluge, and rTorrent populate `seed_time_secs` (`secondsSeeding` / `seeding_time` / `d.timestamp.finished`) gives 100% cross-client seed-time parity.

### Reaping Dead `ImportedSeeding` Torrents Safely
When a torrent is already imported (`state == ImportedSeeding`), a private tracker may later delete/trump the release (*"Torrent has been trumped"*, *"Unregistered torrent"*). Instead of leaving it stuck in the client for 14 days waiting for `seed_time_limit_mins`:
1. Record `fatal_tracker_error_since` on `tracked_downloads`.
2. Enforce a configurable **`dead_tracker_grace_mins` (default `30` minutes, `0` = disabled)** so brief tracker restarts or maintenance blips never false-positive, and verify **every** configured tracker URL on the torrent is failing (multi-tracker torrents stay alive if any tracker is healthy).
3. Once `dead_tracker_grace_mins` elapses on an `ImportedSeeding` torrent, transition `ImportedSeeding -> Imported` (`"Removed: unregistered/trumped on tracker"`) and invoke the **Cross-Seed-Safe Payload Removal** (§2).

---

## 4. Capability 3 — Fail-Closed Orphan `/downloads` Scanner & Reclaimer

### How Orphans Accumulate
Failed unpacking/imports, manual client removals where *"Also delete files"* was unchecked, upgraded season packs with leftover unimported sample/bonus subfolders, or abandoned untracked grabs silently leak hundreds of gigabytes inside `/downloads`.

### Non-Negotiable Fail-Closed Safety Rules
An orphan scanner must **never** delete an active seed or a library media file. Every scan enforces **6 hard invariants**:

1. **100% Healthy Client Snapshot Gate:** Query `list_queue()` + `list_files()` across **every configured download client** (blocking scan with a clear message if any enabled client is unreachable/circuit-open). If *any* enabled client fails to respond, the scan **aborts fail-closed immediately**.
2. **Explicit Scan-Root Allowlist & Disjointness Guard:**
   - Only scans explicit download roots configured by the Admin (auto-discovered candidates from `remote_path_mappings.local_path` and `seed_relocate_path`, requiring explicit opt-in per directory).
   - Reuses `validate_cleanup_path_against_protected_roots` ([`cdh/finalize.rs`](../crates/marquee-core/src/acquisition/cdh/finalize.rs)) + `ensure_within_root`: **unconditionally refuses** any scan root that equals, contains, or lies inside any `root_folders` library path, `recycle_bin_path`, or Marquee `data_dir`.
3. **Active DB & Grace-Age Exclusion (`min_orphan_age_hours`):**
   - Excludes any path referenced by a live client `QueueItem` (exact file, parent torrent folder, or `TorrentFileEntry` relative subpath).
   - Excludes any path referenced by a non-terminal `tracked_downloads` row (`submitting`, `queued`, `downloading`, `importing`, `imported_seeding`, `manual_intervention_required`).
   - Excludes any file/folder whose recursive newest `mtime` is newer than **`min_orphan_age_hours` (default `48h`, minimum `6h`)** so brand-new downloads, slow network copies, and external `cross-seed` injections in flight are never flagged.
4. **Symlink & Special-File Refusal:** Never follows symlinks (`WalkDir::follow_links(false)`); refuses to delete symlinks pointing outside the scan root or mount-point boundaries.
5. **Hardlink Byte-Accuracy Report (`nlink` Check):**
   - Inspects `MetadataExt::nlink()` on Unix: distinguishes **True Disk Orphans (`nlink == 1` — deleting reclaims 100% of `size_bytes`)** from **Redundant Download-Dir Hardlinks (`nlink > 1` — movie is already hardlinked in `/media`, so deleting cleans up `/downloads` clutter while freeing `0` net disk bytes)**.
6. **Strictly Manual 1-Click Deletion (Zero Unattended Orphan Auto-Delete):**
   - **Settings → Downloads → Storage Hygiene** tab provides an on-demand **"Scan for Orphaned Downloads"** report (`202 Accepted` `DiskIo` job) with checkboxes, path, age, `nlink` status, reclaimable bytes, and **"Delete Selected"** (`SessionAll(&[Permission::QueueManage, Permission::LibraryDelete])` + `read_only_mode == false`).
   - A lightweight weekly background audit (`orphan_downloads_audit`) **never deletes files unattended**—it strictly raises a non-destructive `/system/health` banner (*"412 GB of orphaned files detected in /downloads — Review & Clean"*) when orphans exceed `orphan_health_threshold_gb`.

---

## 5. Schema, RBAC & 2-Wave Vertical Rollout (`<= 1,500` Non-Test Prod Lines per Wave)

### Schema Additions (Minimal — 1 Column + Typed `AutomationSettings`)
- **`tracked_downloads`:** Add nullable `fatal_tracker_error_since: Option<DateTimeWithTimeZone>` (cleared immediately if tracker recovers during grace window).
- **`AutomationSettings` (`ConfigStore`):**
  - `reap_dead_tracker_seeds: bool` (default `true`)
  - `dead_tracker_grace_mins: i32` (default `30`, range `5..=1440`)
  - `orphan_scan_roots: Vec<String>` (default `[]` — explicit opt-in paths)
  - `min_orphan_age_hours: i32` (default `48`, range `6..=720`)
  - `orphan_health_threshold_gb: i32` (default `50`, `0` = disable health notice)

### RBAC Matrix
| Action | Policy | Notes |
| :--- | :--- | :--- |
| Run Orphan Scan / View Orphan Report | `RequireAll(&[Permission::QueueManage, Permission::SystemSettings])` | Read-only disk walk (`DiskIo` job) |
| Delete Selected / All Orphan Entries | `SessionAll(&[Permission::QueueManage, Permission::LibraryDelete])` | Interactive session required; re-verifies live client queue right before unlinking |
| Configure `orphan_scan_roots` | `SessionAdmin` | Arbitrary host path selection restricted strictly to effective interactive Admins |

### 2-Wave Implementation Plan
- **Wave H1 (`W4`) — Cross-Seed-Safe Removal & Cross-Client Dead-Tracker Reaper:**
  - Sibling payload-path check in `cdh/finalize.rs` & `cdh/cycle.rs` (`delete_files = false` when shared with another live torrent).
  - Transmission, Deluge, and rTorrent `supports_tracker_error` + `seed_time_secs` parity, `fatal_tracker_error_since` migration, and `dead_tracker_grace_mins` `ImportedSeeding` reaper + unit/integration tests.
- **Wave H2 (`W5`) — Fail-Closed Orphan `/downloads` Scanner, Health Check & UI:**
  - `acquisition/orphans/` scanner (`DiskIo` job, 6 safety invariants, `nlink` true-reclaimable byte accounting, pre-delete live-client re-verification), `/api/v1/downloads/orphans/*` `utoipa` endpoints, RBAC matrix tests, `/system/health` threshold notice, and **Settings → Downloads → Storage Hygiene** UI tab.
