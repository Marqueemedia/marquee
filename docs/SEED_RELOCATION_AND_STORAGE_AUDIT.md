# Seed Relocation, Cross-Platform Storage & Download Hygiene Audit Guide

> **Purpose:** Investigation brief and technical audit guide for evaluating two closely related acquisition reliability areas in Marquee:
> 1. **Cache-to-array seed relocation, hardlinks, reflinks (CoW block cloning), and storage diagnostics** across heterogeneous self-hosted platforms (Unraid, TrueNAS SCALE / OpenZFS, HexOS, Synology/QNAP, MergerFS, and plain Linux/Docker).
> 2. **Bad-download hygiene (`.lnk`, `.exe`, spoofed/corrupt files, archives) and stalled/slow/dead download handling** across torrent and Usenet clients.
>
> **Status:** All 3 slices implemented — Slice 1 (seed relocation hardening), Slice 2 (CoW `Reflinked` detection & `StorageTopologyCheck` health diagnostics), and Slice 3 (slow/stalled speed floor, ETA ceiling, hysteresis, H&R progress guard, `.iso`/glob/allowlist/packed-archive hygiene, fatal tracker errors, and corrupt-media auto-blocklist/fallback).

---

## 1. Problem Statement

Self-hosters commonly combine **two tiers of storage**:
1. **Fast tier (NVMe / SSD cache pool):** absorbs random torrent I/O and Usenet unpacking without thrashing spinning disks or burning parity writes.
2. **Capacity tier (HDD array / ZFS pool / MergerFS):** holds the media library and long-term seeding files.

To import completed torrents into a media library **without duplicating terabytes of data or breaking seeding**, Marquee relies on:
- **Hardlinks (`link(2)`):** instant, zero extra bytes, requires source and destination to be on the **exact same filesystem mount / ZFS dataset / Btrfs subvolume boundary**.
- **Copy-on-Write Reflinks / Block Cloning (`copy_file_range(2)` / `FICLONE`):** instant, zero extra bytes, independent inodes (safer for seeding), supported on **Btrfs**, **XFS (`reflink=1`)**, **OpenZFS 2.2+ (same pool)**, and **NFSv4.2** — already leveraged automatically by Marquee's [`copy_to_tmp_verified`](../crates/marquee-core/src/media_fs/transfer.rs) via Linux `std::io::copy` specialization. Note that on OpenZFS 2.2+, cross-dataset same-pool block cloning works via `copy_file_range(2)`, whereas `FICLONE` `ioctl` typically returns `EXDEV` across mount/dataset boundaries.
- **Pre-import Seed Relocation (`seed_relocate_path`):** when downloads finish on a separate cache filesystem from the media array, Marquee can ask the torrent client to move the completed torrent onto the array *before* importing, so the subsequent import hardlinks onto the array cleanly.

The challenge: **every NAS OS and filesystem has different rules for mounts, FUSE, datasets, locking, and movers**, and naive relocation can corrupt setups, break Cross-Seed, hang on large moves, or duplicate what the OS/download client already does better.

---

## 2. Current Marquee Implementation & Confirmed Audit Findings

### What Exists Today
- **Storage config:** `download_clients.seed_relocate_path` (optional string per download client).
- **Transfer engine:** [`crates/marquee-core/src/media_fs/transfer.rs`](../crates/marquee-core/src/media_fs/transfer.rs) implements `HardlinkOrCopy` (tries `std::fs::hard_link`, falls back to `std::io::copy` which uses Linux `copy_file_range(2)` for CoW reflinks where supported, never `chmod`s hardlinked inodes).
- **CDH state machine:** [`crates/marquee-core/src/acquisition/cdh/cycle.rs`](../crates/marquee-core/src/acquisition/cdh/cycle.rs) checks `seed_relocate_path` on completed non-blackhole torrents, calls `DownloadClient::relocate`, transitions `Queued | Downloading -> Relocating`, polls until `status != "moving"` and `path_is_within(remote_output_path, seed_relocate_path)`, then proceeds to import.
- **Client adapters:**
  - qBittorrent (`POST /api/v2/torrents/setLocation`) — [`crates/marquee-integrations/src/downloads/qbittorrent.rs`](../crates/marquee-integrations/src/downloads/qbittorrent.rs)
  - Transmission (`torrent-set-location` with `move: true`) — [`crates/marquee-integrations/src/downloads/transmission.rs`](../crates/marquee-integrations/src/downloads/transmission.rs)
  - Deluge (`core.move_storage`) — [`crates/marquee-integrations/src/downloads/deluge.rs`](../crates/marquee-integrations/src/downloads/deluge.rs)
  - rTorrent — [`crates/marquee-integrations/src/downloads/rtorrent.rs`](../crates/marquee-integrations/src/downloads/rtorrent.rs) (returns an explicit unsupported error)
- **Test coverage:** Mocked HTTP integration test in [`crates/marquee-core/tests/integration/acquisition.rs`](../crates/marquee-core/tests/integration/acquisition.rs) (`Queued -> Relocating -> unpack wait -> ImportedSeeding -> Imported`). No real-client or real-filesystem E2E tests yet.

### Confirmed Bugs & Gaps Found in Initial Audit

| # | Area | Finding | Files |
| :--- | :--- | :--- | :--- |
| 1 | **rTorrent UI mismatch** | `DownloadClientFormModal.vue` sets `supportsRelocate: true` for `rtorrent`, even though `rtorrent::relocate_download` always bails (`rTorrent XML-RPC relocate is unsupported`). Users configuring it will fail every completed torrent. | `ui/src/components/settings/DownloadClientFormModal.vue`, `crates/marquee-integrations/src/downloads/rtorrent.rs` |
| 2 | **qBittorrent Auto-TMM conflict** | `qbittorrent::relocate_download` calls `/api/v2/torrents/setLocation` without checking or disabling Auto Torrent Management (`/api/v2/torrents/setAutoManagement` with `enable=false`). When Auto-TMM is enabled on a torrent/category in qBittorrent, `setLocation` is ignored or rejected. | `crates/marquee-integrations/src/downloads/qbittorrent.rs` |
| 3 | **Local vs. remote path validation** | `validate_optional_path` validates `seed_relocate_path` using `validate_safe_local_dir` (checking local host symlinks/canonicalization), and the UI offers a local `FolderBrowser`. However, `seed_relocate_path` is passed directly to the *remote* download client API and compared against `live.remote_output_path`. This breaks split-container, remote VM, or Windows-client setups that rely on Remote Path Mappings. | `crates/marquee-core/src/acquisition/validation.rs`, `ui/src/components/settings/DownloadClientFormModal.vue`, `crates/marquee-core/src/acquisition/cdh/cycle.rs` |
| 4 | **10-minute hardcoded timeout** | While `status == "moving"` skips the timeout check, clients that do not consistently report a `"moving"` state (e.g. Transmission, Deluge, or queued moves in qBittorrent) hit the 10-minute timeout in `cycle.rs` when moving large 4K Remuxes / 100GB+ season packs from NVMe to spinning HDDs, burning retries and failing to `needs_manual_import`. | `crates/marquee-core/src/acquisition/cdh/cycle.rs` |
| 5 | **No Cross-Seed / sibling-torrent awareness** | Relocating a torrent's save path can conflict with `cross-seed` or already-hardlinked sibling torrents if files are moved out from under another tracker's torrent entry. | `crates/marquee-core/src/acquisition/cdh/cycle.rs` |
| 6 | **No preflight disk-space or filesystem-boundary check** | Marquee doesn't verify that `seed_relocate_path` is actually on the same filesystem (`st_dev`) as the destination library (or reflink-capable), nor does it check free space before initiating a multi-gigabyte move. | `crates/marquee-core/src/acquisition/cdh/cycle.rs` |
| 7 | **No category-aware / per-library relocation** | `seed_relocate_path` is a single flat path per download client. Users with separate category subdirectories (e.g. `/data/torrents/movies` vs `/data/torrents/tv` or multiple arrays/pools) lose category subfolder organization when all torrents relocate to one flat directory. | `crates/marquee-core/src/acquisition/cdh/cycle.rs` |

---

## 3. OS, NAS & Filesystem Matrix to Investigate

The investigating agent should evaluate how Marquee's import pipeline, health checks, and optional seed relocation behave on each of the following platforms:

### 3.1 Unraid (6.12 / 7.x — FUSE User Shares + Cache Pool + Array / ZFS)
- **Storage model:** User Shares (`/mnt/user/data`) pool a fast cache SSD/NVMe pool and slower array disks (XFS/Btrfs/ZFS) behind a FUSE layer (`shfs`). Unraid's native **Mover** periodically moves files from cache to array.
- **Key traps:**
  - **Active seeding locks files:** Unraid Mover refuses to move files currently open by a torrent client (especially if qBittorrent "Pre-allocate disk space" is enabled).
  - **User Share vs. Disk/Pool Share mixing:** Mixing `/mnt/user/...` with `/mnt/cache/...` or `/mnt/disk1/...` can cause silent data corruption or break hardlinks.
  - **Two distinct Unraid patterns exist:**
    1. *Unified cache-backed share (`/mnt/user/data`):* Both downloads and media live under `/data`; hardlinks work immediately on cache, and **Unraid Mover + a mover companion script** shifts both together to the array later. **Marquee should NOT relocate torrents here** — doing so fights Unraid Mover.
    2. *Separate cache-only downloads pool + array-only media share:* Downloads land on a cache-only pool (no Mover), then must be moved to the array share before hardlinking. This is the only Unraid pattern where client-side relocation makes sense.

### 3.2 TrueNAS SCALE & OpenZFS (2.2+)
- **Storage model:** ZFS pools divided into **datasets**. Every dataset is a separate mount point (`st_dev`).
- **Key rules:**
  - **Hardlinks (`link(2)`) NEVER cross ZFS dataset boundaries**, even inside the same pool. Single dataset (`tank/data/{torrents,media}`) = hardlinks work. Separate datasets (`tank/torrents`, `tank/media`) = `EXDEV`.
  - **OpenZFS 2.2+ Block Cloning (BRT):** `copy_file_range(2)` / `FICLONE` **can** clone blocks zero-copy across different datasets *in the same pool* **if**:
    - `feature@block_cloning` is enabled on the pool,
    - `zfs_bclone_enabled=1` on the kernel module,
    - Datasets share compatible encryption/key settings (block cloning fails across differently encrypted datasets or encrypted ↔ unencrypted),
    - Recordsize / alignment requirements are met.
  - **Separate pools (e.g. NVMe `fast/downloads` → HDD `tank/media`):** Neither hardlinks nor block cloning can span two different ZFS pools. Only a real data move (client relocation or client-native incomplete→complete move) avoids double-copying when importing.

### 3.3 HexOS (TrueNAS SCALE abstraction layer)
- **Storage model:** Built on TrueNAS SCALE / OpenZFS, with curated one-click app deployments.
- **Key traps:**
  - Curated app installers often mount isolated volumes/datasets per app or media category by default (breaking TRaSH-style hardlinks out of the box unless the user overrides mounts or relies on same-pool ZFS block cloning).
  - Marquee should **detect and clearly surface** in Health Checks / Import Activity whether imports are succeeding via **Hardlink**, **CoW Reflink / Block Clone**, or **Full Copy (slow / 2x space)**, with platform-specific remediation advice.

### 3.4 Synology DSM & QNAP (Btrfs / ext4 / ZFS QuTS hero)
- **Synology DSM:** Each Shared Folder on Btrfs is a separate Btrfs subvolume (`EXDEV` for hardlinks across shared folders). Within one Shared Folder (`/volume1/data`), hardlinks work; across shared folders on the same Btrfs volume, `copy_file_range` / `FICLONE` reflinks may work depending on DSM kernel/mount options.
- **QNAP:** Standard QTS (ext4/LVM) has no reflinks; QuTS hero (ZFS) follows TrueNAS ZFS dataset rules.

### 3.5 MergerFS + SnapRAID / OpenMediaVault / Proxmox Linux Hosts
- **Storage model:** MergerFS unions multiple ext4/XFS/Btrfs disks under one FUSE mount.
- **Key traps:**
  - Hardlinks across underlying branch disks fail with `EXDEV` unless MergerFS is configured with `link_exdev` handling or both source and destination resolve onto the same branch (e.g. using path-preserving create policies like `epmfs` / `epff`).
  - Moving a torrent to a separate non-MergerFS SSD cache requires relocating onto the MergerFS mount before importing.

### 3.6 Container Bind Mounts & Network Shares (Docker, NFSv4.2, SMB/CIFS)
- **Docker:** Even on a single ext4 disk, mounting `-v /srv/downloads:/downloads` and `-v /srv/media:/media` creates two distinct mount namespaces (`EXDEV`), preventing hardlinks. Always recommend a unified `/data` mount.
- **NFSv4.2:** Supports server-side `copy_file_range(2)` (potentially instant on ZFS/Btrfs/XFS servers); hardlinks work only within the same NFS export.
- **SMB/CIFS:** Hardlinks are generally unsupported or unreliable; full copy or server-side copy (`COPYCHUNK`) applies.

---

## 4. Prior Art: How Other Apps Handle This

Before expanding or rewriting Marquee's seed relocation feature, the investigating agent should review how established tools in the self-hosted `*arr` ecosystem solve this problem (and specifically **what they deliberately choose NOT to do**):

| Project | Repo / Reference | How It Handles Cache / Array / Relocation | Takeaways for Marquee |
| :--- | :--- | :--- | :--- |
| **Radarr / Sonarr (Servarr)** | `Radarr/Radarr`, `Sonarr/Sonarr` | **Do not implement cache-to-array torrent relocation.** Rely on single-mount TRaSH folder structure + hardlink-first + OS `copy_file_range` / reflink fallback. Surface health warnings for remote path issues and slow copies. | Keeps core `*arr` simple and avoids fighting NAS movers or corrupting cross-seeded torrents. |
| **qBittorrent / Transmission / Deluge / SABnzbd / NZBGet (native)** | `qbittorrent/qBittorrent`, `transmission/transmission`, `deluge-torrent/deluge`, `sabnzbd/sabnzbd`, `nzbgetcom/nzbget` | All major clients natively support a fast temporary/incomplete folder (NVMe/SSD) → completed save path (HDD/array): qBittorrent (*Keep incomplete torrents in...*), Transmission (`incomplete-dir`), Deluge (`move_completed_path`), and SABnzbd/NZBGet (*Temporary → Completed Download Folder*). | For many NVMe-cache + HDD-array users, native client incomplete→complete moves already solve this before completion with zero race conditions and full Auto-TMM compatibility. |
| **qui** | `autobrr/qui` | Modern qBittorrent WebUI and automation engine in the autobrr ecosystem: manages async `moving` state races, cross-seed awareness, hardlink/orphan scanning, and automated category/path rules. | Highlights the async `setLocation` `"moving"` trap and why Marquee must not fight external qBittorrent managers or misclassify async moves as stalled. |
| **Unpackerr** | `unpackerr/unpackerr` | Dedicated archive extractor for `*arr` stacks handling `.rar`/`.zip`/`.7z` torrent releases (including password lists) while preserving seeding integrity. | Directly relevant to Marquee's `PackedArchiveOnly` handling: distinguish waiting for an external unpacker from stuck/passworded archives with no unpacker. |
| **qbit_manage** | `StuffAnThings/qbit_manage` | Comprehensive qBittorrent lifecycle manager: detects unlinked torrents (`noHL`), enforces per-tracker share limits, cleans orphans, and ships `scripts/mover.py` to pause torrents above an age threshold during Unraid Mover runs and resume afterward. | Shows why **mover coordination** (pause → OS mover → resume) is preferred on Unraid over `setLocation`. |
| **unraid-qbit-mover** | `ggfevans/unraid-qbit-mover` & `xiaoyuzju/unraid-qbittorrent-mover` | Unraid User Scripts companions that query qBittorrent API, pause active torrents on cache, invoke Unraid Mover (preserving hardlinks between `/data/torrents` and `/data/media`), and resume seeding once moved to the array. | Confirms that on Unraid unified shares, moving via Unraid Mover preserves hardlinks, whereas `setLocation` across pools breaks hardlinks if done post-import. |
| **CA Mover Tuning** | `masterwishx/ca.mover.tuning` / `R3yn4ld/ca.mover.tuning` | Unraid plugin controlling *when* Mover runs (cache % threshold, file age, size, parity check avoidance) with pre/post script hooks. | Illustrates why users want cache-fullness / age policies rather than moving every file immediately. |
| **tqm (Torrent Queue Manager)** | `autobrr/tqm` (fork of `l3uddz/tqm`) | CLI rule engine for qBittorrent/Deluge managing hardlink checks, unregistered torrents, tagging, and free-space-based eviction. | Good reference for client-side rule evaluation and checking `st_nlink` (hardlink count) safely. |
| **cross-seed** | `cross-seed/cross-seed` | Explicitly supports `linkType` (`hardlink`, `reflink`, `symlink`) and uses a dedicated link directory so cross-seeded torrents don't break when media is renamed/organized. | Critical constraint: if Marquee relocates a torrent *after* cross-seed injects a sibling, or moves files unexpectedly, it can break cross-seeded trackers. Pre-import relocation (before triggering Marquee's Cross-Seed outbox webhook) is much safer than post-import relocation. |
| **TRaSH Guides** | `TRaSH-Guides/Guides` | Documents exact Docker/Unraid/TrueNAS/Synology mount layouts, `qbit_manage`/mover workflows, and hardlink verification (`ls -li` / `stat`). | De-facto standard users expect Marquee's docs and Health Checks to align with. |

---

## 5. Bad Downloads, Malware Hygiene & Stalled / Slow Download Handling

Beyond storage relocation, users testing a media manager immediately run into **hostile public torrents** (`.lnk`, `.exe`, `.scr`, `.iso`, passworded archives, padded fake `.mkv`s), **stalled or trickling torrents**, and **dead trackers**. Marquee already implements a strong foundation here, but there are specific real-world edge cases to audit and harden.

### 5.1 What Exists Today in Marquee
- **Malware & bad-extension engine** ([`crates/marquee-domain/src/hygiene.rs`](../crates/marquee-domain/src/hygiene.rs)):
  - Blocks 38 dangerous extensions by default (`.lnk`, `.exe`, `.scr`, `.bat`, `.cmd`, `.com`, `.pif`, `.vbs`, `.vbe`, `.js`, `.jse`, `.msi`, `.msp`, `.ps1`, `.hta`, `.arj`, `.zipx`, `.url`, `.wsf`, `.wsh`, `.reg`, `.dll`, `.jar`, `.cpl`, `.inf`, `.dmg`, `.pkg`, `.chm`, `.msc`, `.sct`, `.sh`, `.command`, `.desktop`, `.vhd`, `.vhdx`, `.img`, `.msix`, `.appx`).
  - Blocks NUL bytes, Unicode BiDi override spoofing (RLO attacks), path traversal (`..`), zero-width/trailing-dot obfuscation, and NTFS Alternate Data Streams (`::$DATA` and `Payload.exe:hidden.mkv`).
  - Supports `block_no_video_torrents` (ignoring `sample/`/`extras/`/`featurettes/`) and detects `PackedArchiveOnly` (`.rar`, `.zip`, `.7z`, `.tar`, `.iso`, `.r00`–`.r99`, `.s00`–`.s99`, `.001`).
- **Two-stage screening** ([`crates/marquee-core/src/acquisition/cdh/cycle.rs`](../crates/marquee-core/src/acquisition/cdh/cycle.rs)):
  1. *Active torrent screening* (`screen_active_torrent_hygiene`): calls `adapter.list_files(ext_id)` on qBittorrent, Transmission, Deluge, and rTorrent as soon as magnet metadata resolves (`!td.files_checked && !live.is_metadata_stalled`). Blocked torrents are failed, blocklisted, removed with data (`remove(ext_id, true)`), and replaced via `try_trigger_fallback_search`.
  2. *Pre-import disk screening*: re-runs `compiled_hygiene.inspect` on discovered files on disk before importing (covering Usenet, Blackhole, and unpacked archives).
- **Stalled & metadata-stuck cleanup** (`cycle.rs`, `is_download_stalled`):
  - Tracks `stalled_since` in `tracked_downloads` and enforces `max_metadata_mins` (stuck fetching magnet metadata) and `max_stalled_mins` (0 B/s with `is_stalled` or 0 seeders).
  - Respects per-indexer `skip_stalled_strikes` (for private trackers / H&R protection) and avoids falsely flagging `queued`, `checking`, `allocating`, or `paused` items.
  - Auto-fails, blocklists, removes from client (`remove_failed`), and triggers fallback search.

### 5.2 Confirmed Gaps & Edge Cases to Audit

| # | Area | Finding / Risk | Files |
| :--- | :--- | :--- | :--- |
| 1 | **No slow-download floor or strike hysteresis** | `is_download_stalled` requires `live.download_speed_bps == 0` strictly, and any single poll with `> 0 B/s` immediately clears `stalled_since = None`. A dead/trickling torrent at `3 KB/s` or oscillating `0 B/s ↔ 2 KB/s` resets the timer forever and never cleans up. | `crates/marquee-core/src/acquisition/cdh/cycle.rs` |
| 2 | **No max-ETA / max-download-duration guard** | Even if a torrent isn't at `0 B/s`, a 40 GB release downloading at `15 KB/s` (ETA: 30 days) will sit in the queue indefinitely without a configurable minimum speed floor + strike count or max-ETA rule. | `crates/marquee-core/src/acquisition/cdh/cycle.rs` |
| 3 | **No fatal tracker-error / unregistered torrent detection** | Torrents with dead/unregistered tracker errors (`"torrent not registered"`, `"unregistered"`, `"dupe"`, `"banned"`) are not detected early as fatal — they wait out the full stalled timer (or sit forever if `skip_stalled_strikes` is set). | `crates/marquee-integrations/src/downloads/*`, `crates/marquee-core/src/acquisition/cdh/cycle.rs` |
| 4 | **`.iso` & packed-archive ambiguity** | `.iso` is currently treated as an archive (`is_archive_extension`), not a blocked extension, even though `.vhd`/`.vhdx`/`.img` are blocked and `.iso` is commonly abused like `.lnk`/`.exe` on Windows. Meanwhile `PackedArchiveOnly` sets `files_checked = true` and lets the torrent download to completion — if there's no unpacker (`unpackerr`) or the archive is fake/password-protected, it gets stuck in `needs_manual_import` instead of clean blocklist + fallback. | `crates/marquee-domain/src/hygiene.rs`, `crates/marquee-core/src/acquisition/cdh/cycle.rs` |
| 5 | **Spoofed/corrupt media files (ffprobe + CDH fallback audit)** | `hygiene.rs` inspects filenames/extensions only, though `import_flow.rs` *does* already run pre-import `ffprobe` (`evaluate_ffprobe_verdict`) and records `corrupt_or_unplayable_media`. Audit whether CDH automatically blocklists and triggers fallback search when `import_file` rejects a corrupt/spoofed file, plus whether 0-byte/duration sanity checks are needed when `ffprobe` is disabled. | `crates/marquee-domain/src/hygiene.rs`, `crates/marquee-core/src/importer/import_flow.rs`, `crates/marquee-core/src/acquisition/cdh/cycle.rs` |
| 6 | **Private-tracker Hit & Run (H&R) progress guards** | `skip_stalled_strikes` is all-or-nothing per indexer. Private-tracker users often want stalled/slow cleanup allowed *only* while progress is below a safe threshold (e.g. `< 10%` downloaded, or `0%` metadata-only) and blocked once enough data is downloaded to trigger a tracker H&R, or conversely never nuke a torrent at `98%` completion. | `crates/marquee-core/src/acquisition/cdh/cycle.rs` |
| 7 | **False positives on legitimate packs (nuke vs. skip)** | Any single blocked extension (e.g. a `.url` shortcut, `.sh` script, or `.bat` font helper bundled in an anime/release pack) currently fails and blocklists the *entire* torrent. Evaluate allowlist patterns and/or setting file priority to `0` (Do Not Download) on clients that support it vs. hard-nuking high-risk payloads (`.lnk`, `.exe`, `.scr`, no-video torrents). | `crates/marquee-domain/src/hygiene.rs`, `crates/marquee-core/src/acquisition/cdh/cycle.rs` |
| 8 | **Community malware blocklists & filename patterns** | Hygiene only supports static extension lists. Modern fake-torrent spam also uses filename patterns (e.g. `*READ_ME*`, fake codec installers, known spam filenames) tracked by community lists (e.g. Cleanuparr's malware blocker lists). | `crates/marquee-domain/src/hygiene.rs` |
| 9 | **Usenet failure-mode parity** | Active file-list screening only runs for torrents. Audit SABnzbd/NZBGet failure reasons (encrypted/passworded NZB, missing articles/propagation failure, failed PAR2/unpack, unwanted extension abort) to ensure Marquee classifies them accurately, auto-blocklists, and triggers fallback search cleanly. | `crates/marquee-integrations/src/downloads/sabnzbd.rs`, `nzbget.rs`, `cycle.rs` |
| 10 | **Stuck `needs_manual_import` / orphaned queue items** | Audit what happens when a download fails import repeatedly (title mismatch, unextractable archive, sample-only) — whether Marquee surfaces clear one-click **Blocklist & Re-search** actions and optional auto-cleanup rules, without silently deleting user-added manual downloads. | `crates/marquee-core/src/acquisition/cdh/` |

### 5.3 Prior Art for Bad / Stalled / Slow Download Handling

| Project | Repo / Reference | How It Handles Bad / Stalled / Slow Downloads | Takeaways for Marquee |
| :--- | :--- | :--- | :--- |
| **Cleanuparr** (formerly Cleanuperr) | `Cleanuparr/Cleanuparr` | Dedicated companion for `*arr` + qBittorrent/Transmission/Deluge: **Malware Blocker** syncing community blocklists (extensions + glob/regex patterns), **strike-based** stalled & slow-download rules (configurable min speed, max time/ETA, reset-on-progress vs. persistent strikes, min/max progress guards for private trackers), failed-import cleanup, and auto-blocklist + re-search. | Gold standard for strike-based slow/stalled logic, H&R progress guards, and community malware blocklists. |
| **Decluttarr** | `ManiMatter/decluttarr` | Queue janitor for `*arr` stacks: handles stalled downloads, slow downloads, missing/bad files (`remove_bad_files` matching `.lnk`/`.exe`/import error patterns), failed imports, metadata-stuck torrents, and orphan downloads, with per-tag/private-tracker exemptions and strike counters. | Great reference for simple, understandable rule knobs (strikes, min speed, failed-import patterns) and safe defaults. |
| **Radarr / Sonarr (Servarr)** | `Radarr/Radarr`, `Sonarr/Sonarr` | Per-indexer **"Fail Downloads"** toggles (Executables / Potentially Dangerous files) + CDH failed-import detection + automatic blocklist & fallback, but deliberately rely on external tools (Cleanuparr/Decluttarr) for stalled/slow queue eviction. | Confirms users love having basic malware/stalled hygiene built in so they don't need yet another sidecar container — as long as it's safe for private trackers. |
| **qBittorrent / SABnzbd / NZBGet (native)** | `qbittorrent/qBittorrent`, `sabnzbd/sabnzbd`, `nzbgetcom/nzbget` | qBittorrent supports **Excluded file names** (`*.lnk`, `*.exe`, `*.scr`, etc.) so matching files are never written to disk. SABnzbd & NZBGet natively support `unwanted_extensions` aborting, passworded/encrypted NZB rejection, and Usenet propagation delay. | Worth surfacing in docs/UI as defense-in-depth alongside Marquee's screening, and ensuring Marquee cleanly classifies client-aborted Usenet jobs for fallback search. |
| **tqm / qbit_manage** | `autobrr/tqm`, `StuffAnThings/qbit_manage` | Detect tracker error strings (unregistered/deleted torrents), enforce ratio/seed-time/free-space rules, and clean up dead seeds safely. | Useful reference for tracker-message classification across qBittorrent & Deluge. |

---

## 6. Investigation Plan for the Next Agent

An agent picking up this task should execute the following audit and produce a concrete design recommendation before writing major new features:

### Phase 1 — Decide Product Scope (Storage Relocation & Download Hygiene)
Answer these architectural questions with pros/cons:
1. **Should Marquee keep pre-import `seed_relocate_path` at all?**
   - *Option A (Keep & Harden):* Fix the confirmed bugs, keep it strictly opt-in under Advanced settings for **separate-pool** setups (e.g., NVMe download pool → HDD media pool where client-native incomplete→complete isn't enough), and clearly document when *not* to use it (e.g., Unraid unified `/mnt/user/data` shares).
   - *Option B (Replace with Smart Diagnostics + Client Guidance):* Remove or deprecate `seed_relocate_path` in favor of recommending client-native incomplete→complete paths (qBittorrent/Transmission/Deluge/SABnzbd) + Unraid Mover companions, while investing deeply in **Storage & Link Diagnostics** in Marquee.
   - *Option C (Hybrid):* Harden pre-import relocation for qBittorrent/Transmission/Deluge *and* add real-time storage/transfer diagnostics + Unraid/ZFS/HexOS guidance.
2. **How far should Marquee's built-in Cleanuparr/Decluttarr-style hygiene go?**
   - Decide which capabilities belong natively in Marquee (e.g., strike-based slow/stalled cleanup, private-tracker progress guards, `.iso`/packed-archive policy clarity, pre-import `ffprobe`/magic-byte validation, tracker-error detection, optional community malware list sync) vs. staying intentionally out of scope (e.g., managing untracked downloads Marquee didn't grab).

### Phase 2 — Technical Audit of `media_fs` Transfer & Reflink Behavior
1. Verify how [`crates/marquee-core/src/media_fs/transfer.rs`](../crates/marquee-core/src/media_fs/transfer.rs) distinguishes and reports:
   - `TransferOutcome::Hardlinked`
   - CoW Reflink / ZFS Block Clone vs. actual byte-for-byte copy (today both report `TransferOutcome::Copied`!). Investigate whether Marquee should explicitly probe `FICLONE` (on Linux) before falling back to `copy_file_range` / full copy so we can accurately log & surface `TransferOutcome::Reflinked` vs `TransferOutcome::Copied` in import history and health warnings.
2. Audit `TransferMode::HardlinkOrCopy` on:
   - ZFS same-dataset vs. cross-dataset (same pool, block cloning on/off) vs. cross-pool.
   - Btrfs same-subvolume vs. cross-subvolume.
   - MergerFS (`link_exdev` modes).
   - Unraid FUSE `/mnt/user` shares.
   - SMB/NFS mounts.
3. Audit whether `HealthService` can run a non-destructive startup/on-demand **Storage Topology Check** (comparing `stat().st_dev` between configured download client mapped paths and library root folders, warning when `EXDEV` will force copies unless `FICLONE` succeeds).

### Phase 3 — Client Relocation Hardening (if Option A or C is chosen)
If pre-import relocation is retained, audit and design fixes for every item below:
1. **rTorrent:** Set `supportsRelocate: false` in `DownloadClientFormModal.vue` and reject non-empty `seed_relocate_path` on `rtorrent` (and blackhole/usenet clients) in `AcquisitionService` validation.
2. **qBittorrent Auto-TMM:** Investigate qBittorrent v4.6 and v5.x API behavior when calling `setAutoManagement(enable=false)` prior to `setLocation`, or alternatively using category-based relocation (`setCategory`) when Auto-TMM is desired.
3. **Remote path validation:** Validate `seed_relocate_path` as a **remote client path** (`validate_required_remote_path`-style check, not local host `canonicalize`/symlink check), and remove or clearly label the local `FolderBrowser` button so users with remote clients aren't blocked or misled.
4. **Timeout & progress tracking:** Replace the brittle 10-minute wall-clock timeout with size-scaled or configurable timeout + progress/activity detection (e.g., checking whether destination bytes are growing, or honoring client move states across qBittorrent/Transmission/Deluge).
5. **Category preservation:** Decide whether `seed_relocate_path` should optionally append the torrent's category subfolder (e.g. `{seed_relocate_path}/{category}`) so movies/tv/anime don't all dump into one flat folder.
6. **Cross-Seed sequencing:** Confirm that relocation *always* completes before import and before the Cross-Seed outbox event fires (verify in `cdh/cycle.rs` and `outbox`), and document that users running external `cross-seed` daemons must be careful with relocation timing.
7. **Real-client verification:** Outline a Docker-based manual/CI test plan running real `qbittorrent`, `transmission`, and `deluge` containers across two distinct tmpfs/loopback mounts to prove actual cross-filesystem moves work end-to-end.

### Phase 4 — Bad Downloads, Hygiene & Stalled / Slow Hardening Audit
Audit and design solutions for:
1. **Strike-based stalled & slow detection:** Add hysteresis / strike counting (instead of instant reset on a single `1 KB/s` blip), configurable **minimum download speed floor** (e.g. KB/s), and optional **max ETA / max stalled duration**.
2. **Private-tracker safety guards:** Add configurable **max progress %** threshold (e.g., do not auto-remove stalled/slow torrents above X% on private trackers to prevent H&R penalties, or exempt nearly-complete torrents).
3. **Malware & archive policy hardening:**
   - Decide explicit `.iso` handling (blocked by default with opt-in allow toggle for disc-image users).
   - Audit `PackedArchiveOnly` behavior when no unpacker is configured (prevent silent limbo; distinguish legitimate unpacking wait vs. password-protected/stuck archive).
   - Audit pre-import `ffprobe` / container validation so spoofed `.mkv`/`.mp4` payloads or 0-byte/corrupt files are rejected, blocklisted, and retried cleanly.
   - Evaluate glob/regex filename blocklist support + optional community blocklist presets (Cleanuparr-style) and allowlist overrides to avoid false positives on benign pack extras.
4. **Fatal tracker errors & Usenet failure parity:** Audit `QueueItem` error/tracker-status extraction across qBittorrent, Transmission, Deluge, rTorrent, SABnzbd, and NZBGet so unregistered torrents, passworded NZBs, and missing-article failures fail fast, blocklist, and trigger fallback search.
5. **UI transparency:** Ensure Activity / Queue clearly shows *why* an item was blocked or evicted (e.g., offending filename, strike count, speed floor, tracker error) and gives clear controls for manual override / blocklist+re-search.

### Phase 5 — Expected Deliverables
The investigating agent should return:
1. Clear recommendations on **Storage Relocation** (Option A, B, or C) and **Hygiene / Queue Automation** scope, with rationale.
2. A filesystem/platform compatibility matrix verified against Marquee's actual `media_fs` syscalls (`hard_link`, `FICLONE`, `copy_file_range`, `rename`).
3. A client capability matrix (qBittorrent, Transmission, Deluge, rTorrent, SABnzbd, NZBGet) covering relocation, file listing, tracker/error reporting, and removal.
4. A scoped implementation plan (backend + UI + health checks + tests + docs) covering all confirmed bugs, hygiene/stalled hardening, storage diagnostics (`Reflinked` detection, `st_dev` mount-mismatch warnings), and platform setup guides (Unraid / TrueNAS / HexOS / MergerFS).
