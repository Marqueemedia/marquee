# Marquee v3.0 — Ecosystem Consolidation & Architectural Blueprint

> **Status:** Approved Design Blueprint (Decisions Locked In — Ready for v3.0 Wave Execution)  
> **Architectural Baseline:** [`AGENTS.md`](../AGENTS.md) · [`V2_DESIGN.md`](./V2_DESIGN.md) · [`CODEBASE_MAP.md`](./CODEBASE_MAP.md) · [`EXTERNAL_API_REFERENCE.md`](./EXTERNAL_API_REFERENCE.md)

> [!IMPORTANT]
> **v3.0 Thesis:** Marquee v2.0 consolidated **Radarr + Sonarr + Overseerr + Wizarr + Recyclarr/Profilarr + Huntarr + Cleanuparr + ListSync + Autoscan** into a single self-contained Rust binary. **Marquee v3.0** finishes the job by absorbing the remaining deterministic companion workflows (**Bazarr + `alass` timing sync, Maintainerr/Janitorr, `qbit_manage`/tqm seeding & orphan hygiene, Seerr Issues with 1-Click Auto-Remediation, Library Codec & Health Analytics + Adapters, and Household Discovery/Matchmaker/Rewind**) without AI bloat and without violating a single v2 hard invariant (zero external runtime daemons, 100% `rustls`, dual SQLite + PostgreSQL parity, compile-time `ReadDb`/`WriteDb` split, Core-vs-Sidecar 1-way boundaries, and scope-owned single-responsibility modules with zero arbitrary file line-count caps).

### Companion Deep-Dive Specifications

| Pillar | Detailed Technical Spec | Replaces / Bridges |
| :--- | :--- | :--- |
| **Pillar 1: Native Subtitles & `alass` Timing Sync** | [`V3_SUBTITLES_TECH_SPEC.md`](./V3_SUBTITLES_TECH_SPEC.md) | **Bazarr** |
| **Pillar 2: Lifecycle & Storage Retention** | [`V3_RETENTION_TECH_SPEC.md`](./V3_RETENTION_TECH_SPEC.md) | **Maintainerr** + **Janitorr** |
| **Pillar 3: Seeding Reaper & Orphan Hygiene** | [`V3_SEEDING_HYGIENE_TECH_SPEC.md`](./V3_SEEDING_HYGIENE_TECH_SPEC.md) | **`qbit_manage`** + **`tqm`** |
| **Pillar 4: Media Issues & 1-Click Replace** | [`V3_ISSUES_TECH_SPEC.md`](./V3_ISSUES_TECH_SPEC.md) | **Overseerr / Seerr Issues** |
| **Pillar 5: Codec Analytics & Ecosystem Adapter Pack** | Inline (§6 below) | **Tautulli-stats** lite + **IMDb / Slack / Matrix / Notifiarr / Aria2 / Flood** |
| **Pillar 6: Personal Taste, Matchmaker & Rewind** | [`V3_DISCOVERY_TECH_SPEC.md`](./V3_DISCOVERY_TECH_SPEC.md) | **SuggestArr** + **Recommendarr** (deterministic) + **Wrapperr** |

---

## 1. Architectural Map: Where v3.0 Fits in the 6-Crate DAG

All v3.0 capabilities slot cleanly into existing crates—**zero new workspace crates** and **zero upward or Core-to-Sidecar imports**:

```mermaid
flowchart TD
    D["marquee-domain (Pure Types, Subtitle Scorer, Retention Rules)"]
    DB["marquee-db (Dual SQLite + PG Migrations, New Sidecar & Subtitle Tables)"]
    INT["marquee-integrations (SubtitleProvider, Multi-User Watch Sync & Multi-Client Tracker APIs)"]
    CORE["marquee-core (Core Kernel + FileLifecycleHook -> 1-Way Sidecars: subtitles, retention, requests/issues)"]
    ARR["marquee-arr-v3 (Optional Bazarr/Sonarr/Radarr Subtitle & Re-probe Shims)"]
    SRV["marquee-server (/api/v1/* utoipa OpenAPI 3.1 + SSE + Vue 3 SPA)"]

    D --> DB
    D --> INT
    DB --> CORE
    INT --> CORE
    CORE --> ARR
    CORE --> SRV
    ARR --> SRV
```

### Core-to-Sidecar Seam Extension ([`hooks.rs`](../crates/marquee-core/src/hooks.rs))

Today, [`hooks.rs`](../crates/marquee-core/src/hooks.rs) exposes `TargetLifecycleHook` at the `VersionTargetId` / `MediaItemId` level. To keep `subtitles/`, `retention/`, and `requests/issues/` strictly 1-way sidecars (verified by [`sidecar_boundaries.rs`](../crates/marquee-core/tests/sidecar_boundaries.rs)), v3.0 adds one narrow transactional hook trait:

- **`FileLifecycleHook`** (invoked inside `importer/`, `scanner/`, `targets/relocation/`, and `targets/files.rs` write transactions, returning post-commit `DomainEvent`s / job descriptors—never doing I/O inside `tx`):
  - `on_file_imported_tx(tx, target_id, media_file_id, is_upgrade)` — triggers automatic post-import subtitle jobs and auto-resolves open "broken file" issue tickets.
  - `on_file_relocated_tx(tx, media_file_id, old_rel_path, new_rel_path)` — updates tracked external subtitle paths atomically during `organize` / `target_move` / `routing_reconcile`.
  - `before_file_deleted_tx(tx, media_file_id)` — cascades tracked external subtitle rows and clears retention staging pointers.
- **Cross-Cutting Backup, Crypto & CI Guard Parity:**
  - Every new v3 config/rule table (`subtitle_providers`, `subtitle_profiles*`, `libraries.subtitle_profile_id`, `retention_rules`, `notification_channels.on_issue_*`) plugs into [`system/backups/`](../crates/marquee-core/src/system/backups/mod.rs) (`archive.rs`, `config_restore.rs`, `validation/mod.rs`), and encrypted `subtitle_providers.secret_enc` (AAD `"subtitle_provider:{id}"`) registers in `key_rotation.rs`.
  - Every new v3 sidecar/module (`subtitles/`, `retention/`, `requests/issues/`, `acquisition/orphans/`, `read_models/{analytics,taste,matchmaker,rewind}.rs`) registers in [`scripts/audit-slices.tsv`](../scripts/audit-slices.tsv) and [`sidecar_boundaries.rs`](../crates/marquee-core/tests/sidecar_boundaries.rs) (`SIDECAR_DIRS` / `SIDECAR_ENTITIES`) in the wave that introduces it. Sidecars never query `user_identities` or import sibling sidecars directly.

---

## 2. Pillar 1 — Native Subtitle Management & `alass` Timing Sync (`subtitles/` — Replaces Bazarr)

> [!TIP]
> **Locked-In Deep-Dive Spec:** See [`V3_SUBTITLES_TECH_SPEC.md`](./V3_SUBTITLES_TECH_SPEC.md) for full wire-level API contracts across all 6 community subtitle providers, query parameters, rate limits, 64 KiB `moviehash` + release scoring, UTF-8/ad/SDH scrubbers, pure-Rust `alass` audio timing alignment, schema, and 3-wave rollout.

### Why Native Beats External Bazarr
Marquee *already* probes every imported video via `ffprobe` ([`mediainfo/parser.rs`](../crates/marquee-integrations/src/mediainfo/parser.rs)) and already moves/sanitizes `.srt`/`.ass` sidecars during import ([`sidecars.rs`](../crates/marquee-core/src/importer/transfer/sidecars.rs)). Bazarr currently duplicates the entire movie/episode database via `/api/v3` polling and re-probes every file from scratch.

### Locked-In Architecture Summary
1. **Rich Stream Probing & Deterministic Unflagged Forced-Track Extractor (`marquee-integrations::mediainfo`):** Captures per-stream `ProbedSubtitleStream` (`language`, text vs. bitmap `PGS`/`VobSub`, `forced`, `hearing_impaired`, MKV header cue/byte density) and `ProbedAudioStream` (`stream_index`, `channel_layout`, `is_commentary`, `is_visual_impaired`)—automatically detecting and extracting sparse unflagged embedded forced tracks (`1%–15%` density of primary track) with zero guesswork.
2. **6 Community REST Providers (`PublicOnlyDnsResolver`):**
   - **OpenSubtitles.com REST v1** (`64 KiB` OSDB `moviehash` + VIP dynamic domain + daily quota tracking), **SubDL** (ZIP & season-pack extraction), **Jimaku.cc** & **AnimeTosho** (AniList/AniDB `.ass` styled anime subs via `anime_id_mappings`), **Gestdown** (TV/Addic7ed JSON proxy), and **Podnapisi**.
3. **Pure-Rust Hygiene & `alass` Audio Timing Sync:** `chardetng`/`encoding_rs` UTF-8 conversion, ad/watermark & optional SDH stripping, plus pure-Rust `alass` audio-to-subtitle timing alignment for non-hash fallback matches (using `ffmpeg` bundled alongside `ffprobe` in the official Docker image).

---

## 3. Pillar 2 — Lifecycle & Storage Retention (`retention/` — Replaces Maintainerr & Janitorr)

> [!TIP]
> **Locked-In Deep-Dive Spec:** See [`V3_RETENTION_TECH_SPEC.md`](./V3_RETENTION_TECH_SPEC.md) for full Plex/Jellyfin/Emby/Silo watch-history wire contracts, the 5 fail-closed anti-mass-purge safety gates, TV-remote Watchlist rescue, ghost-free Movie target removal, hardlink `nlink` byte accounting, `RequestStatus::Archived` re-request unlocking, 5-table dual-DB schema, and 3-wave rollout.

### Why Marquee Can Do What Maintainerr Cannot
Maintainerr cannot natively reason about **multi-version targets** (`version_targets`) on a single title, and external polling breaks dangerously whenever watch-history syncs go stale. Because Marquee separates `media_items` from `version_targets`, v3.0 unlocks **zero-gap 4K → 1080p Tiered Storage Downgrades** alongside rock-solid fail-closed pruning:

```mermaid
flowchart LR
    MS["Watch Sync (Direct Plex / Jellyfin / Emby / Silo)"] --> G["5 Fail-Closed Safety Gates"]
    REQ["requests/ + watchlist/ + nlink Seeding Guard"] --> G
    G --> LS["Leaving Soon Grace Window (14d Default; Watchlist/Play = Rescue)"]
    LS --> ACT1["DowngradeToSibling (Hold 4K Until 1080p Sibling Imports)"]
    LS --> ACT2["Recycle Bin + Ghost-Free Target Removal + RequestStatus::Archived"]
```

### Locked-In Architecture Summary
1. **Direct Multi-User Watch Sync (`MediaServerClient`):** Incremental Plex `/status/sessions/history/all` + daily section `Guid`/manual-play reconciliation, Jellyfin/Emby per-user `IsPlayed`/`IsResumable`, Silo `/api/v2/`, and live active-stream guards (`/status/sessions`, `/Sessions`)—mapped to Marquee `UserId` through a read-only `ExternalAuthService` identity-lookup contract (never querying `user_identities` directly from `retention/`, zero Tautulli container needed).
2. **5 Non-Bypassable Safety Gates:** Watch-sync freshness gate (`<= 24h`), NAS root-mount probe, active/in-progress playback block, hardlink-aware `ImportedSeeding` H&R guard (accounting for `nlink > 1` freeing `0` disk bytes), and per-run blast-radius circuit breaker (`<= 10%` of library).
3. **4 Smart Presets + TV-Friendly Watchlist Rescue:** *Watched Request Cleanup*, *4K → 1080p Tiered Downgrade*, *Stale Unwatched Backlog*, and *Rolling Daily/Ongoing Series Window*. Playing or watchlisting an item during *Leaving Soon* rescues it straight from a TV remote (resolved via a narrow read-only `WatchlistLookup` contract so `retention/` never imports `watchlist/` entities).
4. **Ghost-Free Library & Re-Request Seams:** Removes pruned Movie/Ended-TV targets cleanly via Core `TargetService::delete_target` (preventing `"0-file"` ghost cards) while unmonitoring pruned seasons on Ongoing TV; `RequestService`'s existing `TargetLifecycleHook::before_target_deleted_tx` ([`requests/reconcile.rs`](../crates/marquee-core/src/requests/reconcile.rs)) transitions fulfilled requests from `available` → `archived` whenever no sibling target satisfies the request (fixing re-requests for both Retention prunes and manual operator deletes with zero cross-sidecar imports); and authoring/enabling live deletion rules requires `SessionAll(&[SystemSettings, LibraryDelete])`.

---

## 4. Pillar 3 — Seeding Reaper, Cross-Seed Safety & Orphan Hygiene (Replaces `qbit_manage` / `tqm`)

> [!TIP]
> **Locked-In Deep-Dive Spec:** See [`V3_SEEDING_HYGIENE_TECH_SPEC.md`](./V3_SEEDING_HYGIENE_TECH_SPEC.md) for cross-seed sibling payload protection, cross-client dead-tracker reaping, the 6 fail-closed orphan `/downloads` scanner invariants, `nlink` true-reclaimable byte accounting, RBAC policies, and 2-wave rollout.

Marquee v2 *already* implements per-indexer `seed_ratio_limit`, `seed_time_limit_mins`, `season_pack_seed_time_mins`, `freeleech_mode`, and `skip_stalled_strikes` ([`entities/indexers.rs`](../crates/marquee-db/src/entities/indexers.rs)), plus qBittorrent `is_fatal_tracker_error` ([`downloads/types.rs`](../crates/marquee-integrations/src/downloads/types.rs)). Three targeted additions eliminate `qbit_manage` / `tqm` without touching legacy RAR unpacking:

1. **Cross-Seed-Safe Payload Removal:** Before calling `adapter.remove(ext_id, true)` in [`cdh/finalize.rs`](../crates/marquee-core/src/acquisition/cdh/finalize.rs), compare the torrent's **resolved leaf payload path** (`save_path` joined with root file/folder entry or exact `TorrentFileEntry` paths—never a bare shared category parent folder) against all other live torrents in the client's queue. When shared with an untracked `cross-seed` sibling, pass `delete_files = false` so the surviving seed never breaks.
2. **Cross-Client Dead-Tracker (`Unregistered` / `Trumped`) Reaper:** Extend `supports_tracker_error` & `seed_time_secs` across **Transmission, Deluge, and rTorrent** alongside qBittorrent, and reap `ImportedSeeding` torrents whose trackers report permanent `unregistered`/`trumped` errors continuously past `dead_tracker_grace_mins` (default `30m`).
3. **Fail-Closed Orphan `/downloads` Scanner & Manual Reclaimer:** Diff opted-in download roots (`SessionAdmin` configured, strictly disjoint from `root_folders`/`recycle_bin`/`data_dir`) against 100%-healthy live client queues + non-terminal `tracked_downloads` (`mtime >= 48h`), distinguishing `nlink == 1` true disk leaks from `nlink > 1` hardlinks for manual 1-click cleanup and health alerting.

---

## 5. Pillar 4 — Media Issue Reporting & 1-Click Auto-Remediation (`requests/issues/`)

> [!TIP]
> **Locked-In Deep-Dive Spec:** See [`V3_ISSUES_TECH_SPEC.md`](./V3_ISSUES_TECH_SPEC.md) for household `library.view` reporting, duplicate-ticket watcher coalescing, live-DB anti-escalation guards (`library.delete` + `queue.manage`), automatic resolution on replacement import via `FileLifecycleHook`, 3-table dual-DB schema, and single-wave rollout.

### Completing & Surpassing Overseerr / Jellyseerr
1. **Household Reporting + Coalescing:** Any user with `library.view` can report `video` / `audio` / `subtitle` / `wrong_content` issues on available movies or specific episodes; duplicate reports coalesce onto `media_issue_watchers` instead of spamming tickets.
2. **1-Click Admin Remediation + Auto-Resolve:** Staff holding live `requests.manage` + `library.delete` + `queue.manage` can click **"Replace Release"**—which defaults to **zero-gap replacement** (blocklisting the broken encode, marking the file for forced replacement while keeping it playable on disk until CDH imports a replacement, or optionally recycling immediately with `suppress_unmonitor = true` for `wrong_content`/unplayable files)—or **"Fix Subtitles"** (`alass` timing sync or blocklist + community provider replacement). When `FileLifecycleHook` sees the replacement import, the issue **auto-resolves** and notifies all watchers.

---

## 6. Pillar 5 — Library Codec Analytics & Ecosystem Adapter Pack

1. **Library Codec, Bitrate & Health Analytics (`read_models/analytics.rs` — `ReadDb` Only, Zero New Tables):**
   - SQL pushdown breakdown across libraries over existing `media_files` `ffprobe` telemetry: Video codecs (`AV1` / `HEVC` / `H.264` / legacy `MPEG-2` & `VC-1`), Dynamic Range (`Dolby Vision` / `HDR10+` / `HDR10` / `SDR`), Audio (`TrueHD Atmos` / `DTS-HD MA` / `EAC3` / `Stereo`), top space/MB-per-minute outliers (*"1-click jump to search HEVC upgrade"*), corrupt `ffprobe` failures, and missing-audio/subtitle coverage matrix.
2. **Ecosystem Adapter Pack (`marquee-integrations` — 1 File Each):**
   - **`lists/imdb.rs`:** Direct public IMDb List (`ls...`) & Watchlist (`ur...`) sync without requiring Trakt/MDBList.
   - **`notifications/{slack.rs, matrix.rs, notifiarr.rs}`:** Native Slack Block Kit, Matrix room messages, and Notifiarr webhook passthrough.
   - **`downloads/{aria2.rs, flood.rs}`:** JSON-RPC Aria2 and Flood torrent UI adapters.

---

## 7. Pillar 6 — Household Discovery, Matchmaker & Marquee Rewind

> [!TIP]
> **Locked-In Deep-Dive Spec:** See [`V3_DISCOVERY_TECH_SPEC.md`](./V3_DISCOVERY_TECH_SPEC.md) for sanitized SSE Time-to-Couch pills, deterministic `ReadDb`/TMDB Personal Taste Shelves, ephemeral `AppRuntime` Swipe Rooms, Franchise Auto-Pilot, and Rewind Tastemaker privacy rules.

1. **Sanitized Live "Time-to-Couch" Request Pill:** Real-time SSE progress (`Downloading 68% • Ready in ~2 min`) on Request cards, stripping all indexer/tracker/client metadata for non-`queue.view` users.
2. **Deterministic Personal Taste Shelves *(Replaces SuggestArr / Recommendarr)*:** Fast local `ReadDb` + ETag-cached TMDB *"Because You Watched…"*, *"More From {Director/Actor}"*, and *"Unwatched Server Gems"* shelves powered by `media_watch_state` (subtracting already-watched titles, zero LLM dependencies).
3. **"Movie Night Matchmaker":** Instant `ReadDb` Watchlist Venn Diagram across 2–5 opted-in household users + ephemeral instance-owned `moka` 60-second SSE phone/keyboard Swipe Rooms (zero DB churn).
4. **Franchise Prequel Nudge & Opt-In Sequel Warm-Up:** Alerts requesters when earlier trilogy/franchise installments are missing from the server, and optionally warms up Sequel $N+1$ when a user finishes Part $N$.
5. **"Marquee Rewind" & Privacy-Safe Tastemaker Stats *(Replaces Wrapperr)*:** Built-in annual/monthly personal cinema recaps + aggregate household viewer counts on titles a user requested.

---

## 8. Zero-Escape RBAC & Security Model ([`permissions.rs`](../crates/marquee-domain/src/permissions.rs))

All v3.0 routes enforce Marquee's existing closed 14-permission algebra—**zero new `Permission` enum bloat**:

| Capability | Policy / Permission | Anti-Escalation / Session Invariant |
| :--- | :--- | :--- |
| View subtitles, Leaving Soon shelf, or Codec Analytics | `RequireAll(&[LibraryView])` | Strictly `ReadDb`-only `GET` handlers |
| Trigger subtitle search/upload/sync | `RequireAll(&[LibraryManage])` | Root-folder path confinement; `.srt`/`.ass` uploads capped at 2 MiB & sanitized |
| Configure subtitle providers | `SessionAll(&[SystemSettings])` | Interactive session required; origin-bound secret anti-exfiltration check on `base_url` |
| Author / enable live Retention deletion rules | `SessionAll(&[SystemSettings, LibraryDelete])` | Interactive session required; callers without `library.delete` cannot enable automated pruning |
| Configure `orphan_scan_roots` / delete selected `/downloads` orphans | `SessionAdmin` / `SessionAll(&[QueueManage, LibraryDelete])` | Manual 1-click deletion only (zero unattended orphan deletion); pre-delete live client queue re-verification |
| Report media issue / watch existing issue | `RequireAll(&[LibraryView])` | Per-user ops rate limit + 20-open-issue cap; duplicate reports coalesce onto `media_issue_watchers` |
| 1-Click Replace Release on issue | `SessionAll(&[RequestsManage, LibraryDelete, QueueManage])` | Live actor permissions re-verified inside `write_tx` (`resolve_live_principal_tx`) before recycling files or grabbing |
| Personal Taste, Rewind & Matchmaker | `SelfServiceRead` | Strictly `ReadDb` + ephemeral `AppRuntime` Swipe Rooms; household watch/watchlist sharing honors per-user opt-out |

---

## 9. Vertical Release Waves (`<= 1,500` Non-Test Production Lines per Wave)

Following [`AGENTS.md`](../AGENTS.md) §3.3 & §5 (Audit System v2 — scope-based module ownership with zero per-file line-count limits, tests excluded from wave budgets, and zero intermediate double-auditing), v3.0 ships across **5 milestones (13 vertical waves)**. Each completed milestone runs one cohesive post-milestone feature audit (`./scripts/audit-risk-tier.sh --feature-brief <pre_milestone_sha> --spec docs/V3_<PILLAR>_TECH_SPEC.md`) with explicit `"Gemini Carbon (High)"` + `"Gemini Neon (High)"` subagents and stamps `Audit-Slices:` on its hardening commit:

| Milestone | Wave Breakdown (Each `<= 1,500` Non-Test Prod Lines, Tests Excluded) | Ecosystem Tools Retired / Bridged |
| :--- | :--- | :--- |
| **v3.0-M1: Issues, Time-to-Couch, Analytics & Adapters** | **W1:** `FileLifecycleHook` + Codec/Bitrate/Storage Health Analytics `ReadDb` queries & UI<br>**W2:** `requests/issues/` (zero-gap 1-Click Replace & auto-resolve) + sanitized **Live Time-to-Couch Request Pill** over SSE<br>**W3:** `lists/imdb.rs` + `notifications/{slack,matrix,notifiarr}.rs` + `downloads/{aria2,flood}.rs` | **Overseerr/Seerr Issues** + **Tautulli-stats** lite + **Adapter Pack** |
| **v3.0-M2: Seeding Reaper & Orphan Hygiene** | **W4:** Cross-seed-safe payload removal (`delete_files = false` on shared leaf paths) + cross-client dead-tracker reaper (`Transmission`/`Deluge`/`rTorrent`)<br>**W5:** Fail-closed Orphan `/downloads` scanner (`nlink` accounting, manual 1-click delete, health banner) & Storage Hygiene UI | **`qbit_manage` / `tqm`** |
| **v3.0-M3: Lifecycle & Storage Retention (`retention/`)** | **W6:** Direct `MediaServerClient::fetch_watch_activity` (Plex, Jellyfin/Emby, Silo) + `media_watch_state` sync job<br>**W7:** `marquee-domain::retention` rule engine, 5 safety gates, and `ReadDb` dry-run preview API<br>**W8:** "Leaving Soon" Watchlist-rescue workflow, `DowngradeToSibling`, ghost-free prune, `RequestStatus::Archived` & Retention UI | **Maintainerr** + **Janitorr** |
| **v3.0-M4: Native Subtitles & Timing Sync (`subtitles/`)** | **W9:** Rich `ffprobe` dispositions + **unflagged sparse embedded forced-track extractor** + schema + `FileLifecycleHook` inventory<br>**W10:** Domain `moviehash`/release/`foreign_parts_only` scorer, UTF-8/ad/SDH scrubbers + OpenSubtitles, SubDL, Gestdown & Podnapisi<br>**W11:** Anime providers (`jimaku`/`animetosho`) + pure-Rust `alass` audio timing sync (bundled `ffmpeg`) + `subtitles/` orchestrator, jobs, `/api/v1/subtitles/*` & Subtitle Picker UI | **Bazarr** |
| **v3.0-M5: Deterministic Taste, Matchmaker & Rewind** | **W12:** Personal Taste Shelves (*"Because You Watched…"* / *"Unwatched Server Gems"*), Franchise Prequel Nudge & Opt-In Sequel Warm-Up<br>**W13:** **Movie Night Matchmaker** (Watchlist Venn + ephemeral SSE Swipe Rooms) & **Marquee Rewind + Tastemaker Stats** | **SuggestArr** + **Recommendarr** + **Wrapperr** |

---

## 10. Back-Burner / `v3.1 Labs` Stretch Track

Non-core bridges and optional AI/MCP integrations sit explicitly on the **`v3.1 Labs`** back burner so Core v3.0 stays 100% deterministic and zero-fluff:

1. **External Transcoder Path-Rescan Webhook (`POST /api/v1/files/rescan` — Tdarr / FileFlows / Unmanic Bridge):**
   - Back-burnered to **`v3.1 Labs`** so external transcoding bridges don't complicate core v3.0 scanner/subtitle rollout.
   - **Design Guardrail When Built:** Scoped API-key endpoint (`RequireAll(&[Permission::LibraryManage])`, root-folder confined) resolving `path → version_target` in `O(1)` SQL and running `ScannerService::scan_target(force_reprobe: true)` with **in-place stem-swap reconciliation**: when an external transcoder swaps `.mp4`/`.avi` → `.mkv` for the same stem/episode in the same target folder, `scan_target` must update `relative_path` on the existing `media_files` row in place (rather than pruning and re-inserting) so `media_files.id`, `original_filename`, `quality_source` (`BluRay`), `release_group`, `edition`, `indexer_flags_json`, and `media_subtitles` FKs are never lost.
2. **Optional Whisper STT Subtitle Fallback & Foreign-Dialogue Forced-Sub Synthesis (`SubGen` — [`V3_SUBTITLES_TECH_SPEC.md` §7](./V3_SUBTITLES_TECH_SPEC.md)):**
   - Core v3.0 (`W9`–`W11`) already solves community subtitles, anime `.ass` tracks, unflagged sparse embedded MKV forced tracks, and `alass` audio timing alignment deterministically.
   - External Whisper speech-to-text generation (`whisper_asr` PCM + `openai_stt` `24 kbps` Opus with `silencedetect` chunking) and SDH-masked `5.1` Center-channel foreign-dialogue forced-sub synthesis remain parked in `v3.1 Labs`.
3. **Optional AI & Agent Extensions — BYO-LLM "Vibe Search" & Native Scoped MCP (`POST /api/v1/mcp` — [`V3_DISCOVERY_TECH_SPEC.md` §6](./V3_DISCOVERY_TECH_SPEC.md)):**
   - Optional OpenAI-compatible/Ollama natural-language "Vibe Search" (grounded against TMDB `/search` to drop hallucinations) and the Streamable HTTP JSON-RPC 2.0 `/api/v1/mcp` endpoint (`AuthMethod::ApiKey` only, `SessionCookie` rejected, `GET → 405`, notifications `202`) are parked in `v3.1 Labs`.

---

## 11. Explicit v3.0 Non-Goals (Permanent Scope Guardrails)

> [!WARNING]
> To preserve Marquee's single-binary reliability, startup speed, and security posture, v3.0 explicitly excludes:
> 1. **Legacy Scene RAR/Multi-Volume Archive Extraction (`Unpackerr`)** — Decompressing untrusted internet `.rar`/`.7z` binaries inside Marquee needlessly widens memory-corruption and archive-bomb attack surface for an obsolete packaging format; keep `block_packed_archives` / external `packed_archive_wait_mins` in [`hygiene.rs`](../crates/marquee-domain/src/hygiene.rs).
> 2. **External Media Server Collection Mutation & Poster Overlays (`Kometa` / `PMM` / `Posterizarr`)** — Mutating Plex/Jellyfin collections externally causes DB bloat, breaks across PMS updates, and is increasingly discouraged in `*arr` guides in favor of native server Smart Collections. Keep Marquee strictly read + targeted-refresh against media servers.
> 3. **HTML Tracker Scrapers & Headless Browser Anti-Bot Bypass** — Keep Torznab/Newznab + Prowlarr sync + `/release/push` (never embed Jackett/Prowlarr's 600+ HTML scrapers or FlareSolverr/Chromium).
> 4. **Built-in Video Transcoding Workers** — Keep GPU encoding farms external (Tdarr/FileFlows/Unmanic).
> 5. **Music (Lidarr) & Books/Audiobooks (Readarr/Chaptarr)** — Distinct metadata graphs (`Artist → ReleaseGroup → Track` / `ISBN → Edition`) must never be shoehorned into the video catalog.
