# Marquee v3.0 — Native Subtitles & Timing Sync Technical Specification

> **Status:** Approved Design (Decisions Locked In — Milestone `v3.0-M4`)  
> **Parent Blueprint:** [`V3_DESIGN.md`](./V3_DESIGN.md) · **Baseline:** [`AGENTS.md`](../AGENTS.md) · [`EXTERNAL_API_REFERENCE.md`](./EXTERNAL_API_REFERENCE.md)

> [!IMPORTANT]
> **Goal:** Replace **Bazarr** natively inside Marquee v3.0 with 100% deterministic Rust pipelines—zero Python dependencies, zero AI/LLM dependencies, zero C FFI, 100% `rustls`, strict `AGPL-3.0-or-later` license cleanliness, strict Core-vs-Sidecar isolation (`subtitles/` 1-way sidecar), and dual SQLite + PostgreSQL parity.
>
> **Locked Product Decisions:**
> 1. **License:** Stay on **`AGPL-3.0-or-later`** (zero `GPL-3.0` crates added).
> 2. **6 Modern JSON REST Providers:** Replace legacy XML **Podnapisi** (Cloudflare/`504` drops) with **SubSource** (`api.subsource.net/api/v1`), update **Gestdown** → **Subvault** (`api.subvault.tv`), make **AnimeTosho** the primary English/multi-lang anime provider (`?aid={anidb_id}`), and mark **Jimaku.cc** as **Japanese (`ja`) only**.
> 3. **Clean-Room Pure-Rust DP Timing Aligner:** Build our own ~250–300 line pure-Rust DP split/offset/framerate aligner in `marquee-domain/src/subtitles/align.rs` with dual reference modes (**golden sub-to-sub fast path `< 50 ms`** + **`ffmpeg` audio speech-span fallback**)—zero `alass-core` (`GPL-3.0`) or `webrtc-vad` C FFI dependency.
> 4. **Full Bazarr Parity Additions:** Audio-language mismatch rules (`only_when_audio_mismatch`), 3-level profile inheritance (`version_target` → `media_item` → `library` + explicit `disabled`), cutoff/upgrade window (`upgrade_until_score`, `upgrade_window_days`), canonical BCP-47/ISO-639/regional mapper + sidecar naming options (`hi_tag_style`, `mark_default_flag`, `utf8_bom`), **Wanted → Missing Subtitles** queue tab, **Library Mass Edit**, throttled **existing-library backfill job**, **Media Issues "Fix Subtitles"** 1-click remediation + auto-resolve hook, and full `FileLifecycleHook` coverage across `importer`, `scanner`, `organize`, and `targets`.
> 5. **Docker `ffmpeg` Bundling:** `ffmpeg` already ships alongside `ffprobe` in the official Marquee container image (powering both embedded MKV stream extraction and `ffmpeg` speech-span timing alignment).
> 6. **AI Speech-to-Text (`SubGen`) Parked in `v3.1 Labs`:** Optional Whisper STT and foreign-dialogue forced-sub synthesis remain on the `v3.1 Labs` back burner (§7).

---

## 1. End-to-End Deterministic Subtitle Pipeline

```mermaid
flowchart TD
    IMP["File Imported / Scanned / Backfilled"] --> PROBE["ffprobe Stream & Sidecar Inventory (+ Unflagged Sparse Forced Extractor)"]
    PROBE --> EVAL{"Profile Satisfied? (Audio-Mismatch, Forced/SDH, Text vs PGS, Cutoff)"}
    EVAL -- "Yes" --> DONE["Up to Date"]
    EVAL -- "No" --> SEARCH["Step 1: Concurrent Community Provider Search (6 REST Providers)"]
    SEARCH --> SCORE["Step 2: OSDB 64 KiB Hash + Release-Token Scorer"]
    SCORE -- "Score >= Threshold" --> DL["Download + Bounded Unpack + UTF-8 & Ad/SDH Scrub"]
    DL --> SYNC{"Exact Hash Match?"}
    SYNC -- "Yes" --> WRITE["Atomic Root-Confined Sidecar Write + Outbox Server Refresh + Issue Auto-Resolve"]
    SYNC -- "No (Auto-Sync On)" --> ALIGN["Clean-Room Pure-Rust DP Aligner (Sub-to-Sub Fast Path → ffmpeg Audio VAD)"]
    ALIGN --> WRITE
    SCORE -- "No Match Yet" --> BACKLOG["Queued for Adaptive subtitle_backlog_sweep Retry"]
```

---

## 2. External API Catalog & Wire Contracts

Every adapter lives in `crates/marquee-integrations/src/subtitles/<provider>.rs` behind a single `SubtitleProvider` trait and declarative `SubtitleProviderCapabilities`, obeying all shared HTTP & SSRF rules in [`EXTERNAL_API_REFERENCE.md`](./EXTERNAL_API_REFERENCE.md).

### Community Subtitle Providers (`PublicOnlyDnsResolver` — Strict Public HTTPS)

| Provider | Base URL & Auth | Exact Endpoints & Query Strategy | Rate Limits & Real-World Quirks |
| :--- | :--- | :--- | :--- |
| **OpenSubtitles.com (REST v1)** | `https://api.opensubtitles.com/api/v1`<br>Headers: `Api-Key: <key>`, `User-Agent: Marquee v<ver>`, `Authorization: Bearer <jwt>` | 1. `POST /login` (caches 24h JWT + VIP `base_url` bare hostname validated against `*.opensubtitles.com`, wrapped as `https://<host>/api/v1`)<br>2. `GET /subtitles?moviehash={16_hex}&...`: **movies** send `imdb_id`/`tmdb_id`; **episodes MUST send `parent_imdb_id`/`parent_tmdb_id`** + `season_number`/`episode_number`, plus explicit `languages={csv}`, `hearing_impaired={include\|exclude\|only}`, and `foreign_parts_only={include\|exclude\|only}`<br>3. `POST /download` `{ "file_id": id }` → pre-signed `link` + `remaining` quota | `5 RPS` search gate, `1 RPS` login gate; **JWT login required for reliable `POST /download`** (anonymous API-key downloads are heavily restricted/blocked). Daily quota exhaustion returns **HTTP `406 Not Acceptable`** (as well as `429`) with `reset_time_utc` — treat as quota backoff, never circuit-breaker failure.<br>**Never Use:** Retired XML-RPC `api.opensubtitles.org`. |
| **SubDL (REST v1)** | `https://api.subdl.com/api/v1`<br>Download host: `https://dl.subdl.com`<br>Auth: `api_key=<key>` / `x-api-key` | 1. `GET /subtitles?api_key={key}&imdb_id={tt}&tmdb_id={id}&type={movie\|tv}&season_number={s}&episode_number={e}&languages={UPPER_CSV}&hi={1\|0}&unpack=1&subs_per_page=30`<br>2. `GET https://dl.subdl.com{url}` passing `x-api-key` / `api_key` (direct unpacked file URL or `.zip` season pack via episode filename parser) | `3 RPS` gate; add `api_key` to `redact_url_secrets`; passing credentials on `dl.subdl.com` avoids anonymous throttling/blocks. Bounded `.zip` cap (`compressed <= 10 MiB`, `entries <= 64`, `Read::take(16 MiB)` uncompressed). |
| **SubSource (REST v1)** | `https://api.subsource.net/api/v1`<br>Header: `X-API-Key: <key>` | Clean modern JSON REST search & download replacing legacy XML Podnapisi; supports movie/series IDs, season/episode, multi-language filtering, and direct/archive download | `60 RPM` (`1 RPS`) free tier gate; bounded archive extraction (`compressed <= 10 MiB`, `entries <= 64`, `Read::take(16 MiB)` uncompressed). |
| **Subvault (TV / Addic7ed Proxy — ex-Gestdown)** | `https://api.subvault.tv` *(configurable `base_url`)*<br>Auth: *None required*<br>`Accept: application/json` | 1. `GET /shows/external/tvdb/{tvdb_id}` → caches `show_unique_id` (7d TTL)<br>2. `GET /subtitles/get/{show_unique_id}/{season}/{episode}/{iso639_2b}`<br>3. `GET /subtitles/download/{subtitle_id}` | `2 RPS` gate; Gestdown rebranded to **Subvault** (`subvault.tv`). Treat `423 Locked` as transient upstream refresh (`Retry-After: 15s`), never permanent failure. |
| **AnimeTosho (Primary English / Multi-Lang Anime, Zero-Key)** | `https://feed.animetosho.org/json`<br>Auth: *None required* | 1. `GET /json?aid={anidb_id}` (uses `anime_id_mappings.anidb_id` — Marquee stores series/season `anidb_id`, not per-episode `eid`; filter entries/attachments by episode number, release group, and language)<br>2. Download standalone `.ass.xz` / `.srt.xz` attachment URLs on `storage.animetosho.org` | `1 RPS` gate; pure-Rust `.xz` (`lzma-rust2`) streaming decompression (`compressed <= 10 MiB`, `Read::take(16 MiB)` uncompressed cap, **zero** `.7z`/`liblzma`/C FFI). |
| **Jimaku.cc (Japanese `ja`-Only Anime)** | `https://jimaku.cc/api`<br>Header: `Authorization: <key>` | 1. `GET /entries/search?anilist_id={id}` (uses `anime_id_mappings.anilist_id`; caches `anilist_id → entry_id` 24h)<br>2. `GET /entries/{entry_id}/files?episode={abs_or_rel_ep}` → direct `.ass`/`.srt` or `.zip` URLs (skips `.rar`/`.7z`) | `25 RPM` (`~0.4 RPS`) gate + `Retry-After`; declarative capabilities restrict **`languages: ["ja"]`** so non-Japanese requests never waste quota on Jimaku. |

---

## 3. Pure-Rust Domain Logic (`marquee-domain/src/subtitles/`)

### 3.1 Canonical Language Mapper (`lang.rs`)
Centralizes BCP-47 ↔ ISO-639-1 ↔ ISO-639-2/B ↔ provider-specific quirk codes (`pt-BR` / `pb` / `pob`, `pt-PT`, `zh-Hans` / `zh-cn` / `zho`, `zh-Hant` / `zh-tw`, `es-419` / `es-mx`, `nb` / `no`) and Plex/Jellyfin/Emby sidecar naming tags (`.en.forced.srt`, `.en.sdh.srt`, `.en.hi.srt`, `.en.cc.srt`, optional `.default`).

### 3.2 OSDB 64 KiB `moviehash` (Zero Dependencies, `< 2 ms` per File)
Sums little-endian `u64` words across the **first 64 KiB** and **last 64 KiB** of the video file plus `file_size_bytes` (`wrapping_add`). Runs inside `tokio::task::spawn_blocking` via `open_regular_file_nofollow` — reads only `128 KiB` off NAS/spinning disks regardless of file size.

### 3.3 Candidate Scoring Matrix (0–120 Points) & Audio-Mismatch Rule

| Signal | Movie Points | Episode Points | Notes |
| :--- | :---: | :---: | :--- |
| **Exact `moviehash` Match** | **120** *(auto-win)* | **120** *(auto-win)* | Frame-accurate sync; skips aligner |
| **IMDb / TMDB / TVDB / AniDB / AniList ID Match** | +50 | +40 | Hard filter when provider supports ID lookup |
| **Season + Episode Match** | — | +30 | Required for TV/Anime |
| **Source Group Match** (`WEB-DL` vs `BluRay` vs `HDTV`) | +20 | +20 | Critical for cut / intro alignment |
| **Release Group Match** (e.g. `FLUX`, `NTb`, `SubsPlease`) | +18 | +18 | Exact cut match |
| **Edition Match** (`Director's Cut`, `Extended`, `IMAX`) | +12 *(mismatch: -40)* | — | Prevents theatrical subs on Extended editions |
| **Resolution + Video Codec Match** | +6 | +6 | Tie-breaker |
| **Minimum Acceptance Threshold** | **>= 70** | **>= 80** | Configurable per profile item |

- **Audio-Language Mismatch (`only_when_audio_mismatch`):** When enabled on a profile item (e.g. English full subs), skips downloading a standard subtitle if the probed primary audio stream already matches that language (forced tracks remain active for foreign-dialogue scenes).
- **Upgrade Cutoff:** `subtitle_profiles.upgrade_until_score` (default `100`) and `upgrade_window_days` (default `30`) control when `media_subtitles.is_upgradeable` flips false so `subtitle_backlog_sweep` stops hammering providers.

### 3.4 Encoding, Spam & SDH Scrubbers
1. **Charset Normalization:** `chardetng` + `encoding_rs` converts `Windows-1252`, `Windows-1250`, `Shift_JIS`, `GB18030`, and `UTF-16` BOM payloads to clean **UTF-8** (optional UTF-8 BOM output when `subtitle_profiles.utf8_bom = true` for older smart TVs), preserving `.ass` `[Script Info]` / styling blocks.
2. **Malware & Ad Cue Removal:** Strips HTML `<script>`/`<iframe>` tags, control characters, and known scene ad watermarks.
3. **Optional SDH-to-Normal Conversion:** Strips bracketed sound effects (`[door creaks]`, `(sighs)`, `♪ ... ♪`) and drops empty cues when `strip_sdh_when_standard = true`.

### 3.5 Clean-Room Pure-Rust Timing Sync Aligner (`align.rs`)
- **Zero `alass-core` (`GPL-3.0`) & zero C `webrtc-vad` FFI** — clean-room ~250–300 line DP split/offset/framerate aligner in `marquee-domain/src/subtitles/align.rs` under Marquee's `AGPL-3.0-or-later`.
- **When triggered:** Never on `moviehash` matches (`score == 120`); automatically when `auto_sync_timing = true` on non-hash matches, or on-demand via **"Sync Timing"** / Media Issues **"Fix Subtitles"**.
- **Dual reference modes:**
  1. **Golden Sub-to-Sub Fast Path (`< 50 ms`, zero audio decode):** Aligns against an existing synced embedded text subtitle track when available (e.g. Spanish `.srt` synced to embedded English MKV track).
  2. **`ffmpeg` Audio Speech-Span Fallback:** Extracts speech-activity spans via bundled `ffmpeg` (`silencedetect` / 8 kHz mono PCM energy VAD inside a bounded 30s subprocess with `CancellationToken`), handling constant offset, commercial-break splits, and `23.976 ↔ 25 fps` drift.

---

## 4. Database Schema (Dual SQLite + PostgreSQL Parity — Pure 1-Way Sidecar)

All 7 tables are owned strictly by the `subtitles/` sidecar (**zero Core tables altered**). PKs use monotonic `BIGINT` (`i64`); enums use `VARCHAR` + dual-engine `CHECK` constraints; migrations include populated-FK `down()` coverage:

1. **`subtitle_providers`** — `id`, `name` (UNIQUE), `provider_type` (`CHECK IN ('opensubtitles','subdl','subsource','subvault','animetosho','jimaku')`), `enabled`, `priority` (`0..=10000`), `base_url`, `config_json`, `secret_enc` (ChaCha20-Poly1305 AAD `"subtitle_provider:{id}"`), `allow_insecure_tls`, `consecutive_failures`, `backoff_until`, `quota_remaining`, `quota_reset_at`, `last_error`, `created_at`, `updated_at`.
2. **`subtitle_profiles`** — `id`, `name` (UNIQUE), `ignore_embedded_pgs`, `skip_hardcoded_subs`, `auto_sync_timing`, `strip_sdh_when_standard`, `upgrade_until_score` (`0..=120`), `upgrade_window_days` (`0..=3650`), `hi_tag_style` (`'sdh' | 'hi' | 'cc'`), `mark_default_flag`, `utf8_bom`, `created_at`, `updated_at`.
3. **`subtitle_profile_items`** — `id`, `profile_id` (FK CASCADE), `language` (`VARCHAR(16)`), `forced` (`bool`), `hearing_impaired` (`'exclude' | 'prefer' | 'only' | 'any'`), `only_when_audio_mismatch` (`bool`), `min_score` (`0..=120`). Unique `(profile_id, language, forced)`.
4. **`subtitle_profile_assignments`** — 3-level inheritance (`version_target` → `media_item` → `library`) + explicit `disabled` opt-out, using pure 1-way `ON DELETE CASCADE` FKs to `libraries`, `media_items`, and `version_targets` (plus nullable `subtitle_profile_id` FK `ON DELETE SET NULL`).
5. **`media_subtitles`** — `id`, `media_file_id` (FK `media_files(id) ON DELETE CASCADE`), `source` (`CHECK IN ('embedded','sidecar','provider','manual','extracted')`), `stream_index` (nullable), `relative_path` (nullable, relative to target folder), `language`, `format` (`'srt' | 'ass' | 'vtt' | 'pgs' | 'vobsub' | 'cc' | 'other'`), `forced`, `hearing_impaired`, `provider_type`, `provider_sub_id`, `match_score`, `is_upgradeable`, `timing_synced`, `discovered_at`.
6. **`subtitle_history`** — `id`, `media_file_id` (FK `SET NULL`), `media_item_id` (FK `SET NULL`), `action` (`'downloaded' | 'upgraded' | 'synced' | 'extracted' | 'uploaded' | 'deleted' | 'blocklisted'`), `language`, `forced`, `hearing_impaired`, `provider_type`, `provider_sub_id`, `release_name`, `match_score`, `details_json`, `created_at`.
7. **`subtitle_blocklist`** — `id`, `media_file_id` (FK `CASCADE`), `provider_type`, `provider_sub_id`, `language`, `reason`, `created_at`. Unique `(media_file_id, provider_type, provider_sub_id)`.

---

## 5. Background Jobs, Hooks, Security & Backup Invariants

### Core `FileLifecycleHook` Coverage
`runtime.rs` attaches `SubtitleFileLifecycleHook` to **all three** pipelines: `importer`, `scanner` (`on_file_discovered_tx` on upserted rows), and `targets` (`on_file_relocated_tx` / `before_file_deleted_tx`), and `importer/organize` invokes `on_file_relocated_tx` so `media_subtitles.relative_path` stays valid across renames/organize.

### Job Specs ([`jobs/spec.rs`](../crates/marquee-core/src/jobs/spec.rs))

| `kind` | `QueueClass` | Schedule / Trigger | Concurrency & Pacing |
| :--- | :---: | :--- | :--- |
| `subtitle_post_import` | `ExternalApi` | Enqueued on import/discovery | Deduped per `media_file_id`; instant community search |
| `subtitle_backlog_sweep` | `ExternalApi` | Scheduled every `2h` (adaptive age backoff) | `< 14d` old every `2h`; older missing items every `7d`; respects quotas & cutoff window |
| `subtitle_sync_timing` | `DiskIo` | Auto on non-hash match + on-demand `202 Accepted` | Runs sub-to-sub or `ffmpeg` VAD + DP aligner strictly outside `write_tx` |
| `subtitle_inventory_backfill` | `DiskIo` | Manual / throttled low-I/O run | Populates `media_subtitles` for pre-existing libraries without hammering NAS mounts on startup |

### Security, Filesystem & Backup Invariants
1. **Strict Public SSRF Guard:** All 6 community providers use `HttpClientFactory::get_or_build_public_only_no_redirects`.
2. **Origin-Bound Secret Anti-Exfiltration:** Saving or testing a subtitle provider checks `same_url_origin(prev.base_url, next.base_url)`; changing origin or downgrading `allow_insecure_tls` requires re-supplying `api_key`.
3. **Interactive Session Control Plane:** Creating/editing/testing `subtitle_providers` requires `AuthPolicy::SessionAll(&[Permission::SystemSettings])`. Provider test endpoint is rate-limited via `check_ops_rate_limit`.
4. **Manual Upload Validation:** `POST /api/v1/subtitles/upload` caps payload at `2 MiB`, validates `.srt`/`.ass`/`.vtt` syntax + UTF-8 normalization, and writes atomically inside target root.
5. **Root-Confined Atomic Sidecar Writes:** Writes to `<video_dir>/.marquee-sub-<uuid>`, verifies `ensure_within_root` + non-symlink destination, applies `media_fs::permissions` (`chmod`/`chown`), `rename_noreplace` (or atomic overwrite on explicit replace), `sync_parent_dir`, and enqueues a debounced `MediaServerEvent` refresh via `outbox_events`.
6. **Health, Backup & Secret Key Rotation Parity:**
   - Wire `subtitle_providers.secret_enc` (AAD `"subtitle_provider:{id}"`) into [`system/backups/key_rotation.rs`](../crates/marquee-core/src/system/backups/key_rotation.rs).
   - Entity tables (`subtitle_providers`, `subtitle_profiles*`, `subtitle_profile_assignments`, `media_subtitles`, `subtitle_history`, `subtitle_blocklist`) are backed up via full DB snapshots (`VACUUM INTO` / PG dump), matching `archive.rs` (`BackupSnapshot` remains settings-only; any global subtitle setting registers in `settings_registry.rs`).
   - `/system/health` surfaces warnings for providers in quota exhaustion (`406`/`429`) or circuit-breaker backoff.
   - Register `subtitles/` in `SIDECAR_DIRS`, all 7 tables in `SIDECAR_ENTITIES`, and all new files in `scripts/audit-slices.tsv`.

---

## 6. 3-Wave Vertical Implementation Plan (`<= 1,500` Non-Test Prod Lines per Wave)

- **Wave S1 (`W9`) — Rich Stream Probing, Unflagged Forced Extractor, Schema & Lifecycle Plumbing:**
  - Upgrade `mediainfo::{mod, parser, prober}` + `forced_extract.rs` (`ProbedAudioStream`, `ProbedSubtitleStream` with MKV stats tags, deterministic unflagged sparse forced-track extraction via MKV density ratio or bounded `ffmpeg` cue-count fallback).
  - Dual SQLite/PG migration `m20270107_000038_subtitles` (7 pure-sidecar tables) + 7 SeaORM entities + `key_rotation.rs` registration.
  - Complete Core `FileLifecycleHook` wiring (`on_file_discovered_tx`, `organize` `on_file_relocated_tx`, `runtime.rs` on `targets`/`scanner`/`importer`), `crates/marquee-core/src/subtitles/` sidecar foundation (tag parsing, disk discovery, embedded/sidecar reconciliation, atomic writer, forced extractor commit), CI guard updates, and `CODEBASE_MAP.md`.
- **Wave S2 (`W10`) — Pure-Rust Domain Engine & All 6 REST Providers:**
  - `marquee-domain::subtitles` (`lang.rs`, OSDB 64 KiB `moviehash`, release-token & audio-mismatch scorer, `.srt`/`.ass`/`.vtt` parser + UTF-8/ad/SDH scrubbers, clean-room pure-Rust DP timing aligner `align.rs`).
  - `SubtitleProvider` trait + `opensubtitles.rs`, `subdl.rs`, `subsource.rs`, `subvault.rs`, `animetosho.rs` (`lzma-rust2`), and `jimaku.rs` (`ja`-only).
- **Wave S3 (`W11`) — Sidecar Orchestrator, Jobs, API, Media Issues Hook & UI:**
  - `subtitles/` service (provider dispatch, quota/backoff persistence, timing sync orchestration, manual search/upload/blocklist, 3-level profile resolution).
  - Jobs (`subtitle_post_import`, `subtitle_backlog_sweep`, `subtitle_sync_timing`, `subtitle_inventory_backfill`), `/api/v1/subtitles/*` `utoipa` routes + RBAC matrix tests, `/system/health` warnings, **Media Issues "Fix Subtitles"** 1-click remediation + auto-resolve hook, and UI (**Settings → Subtitles**, **Wanted → Missing Subtitles** tab, **Library Mass Edit**, and **Media Detail Subtitle Picker / Upload / Sync / Blocklist modal**).

---

## 7. Back-Burner / `v3.1 Labs` Track — Optional Whisper STT (`SubGen`) & Foreign-Dialogue Forced-Sub Synthesis

> [!NOTE]
> **Parked in `v3.1 Labs`:** Core v3.0 (`Waves S1–S3`) delivers 100% deterministic Bazarr replacement. If optional speech-to-text generation for unsubbed media is pursued later in `v3.1 Labs`, preserve these engineering guardrails:

1. **Dual-Protocol External Whisper Adapter (Zero Bundled ML Weights):**
   - **`whisper_asr` (Self-Hosted LAN `whisper-asr-webservice` / `SubGen`):** Streams mono `16 kHz` `s16le` PCM (`POST {base_url}/asr?encode=false&vad_filter=true&output=srt`) using `get_or_build_no_redirects` + `reject_cloud_metadata_url` + origin-bound secret anti-exfiltration.
   - **`openai_stt` (Speaches / Groq / OpenAI `/v1/audio/{transcriptions,translations}`):** Encodes mono `16 kHz` `24 kbps` VoIP Opus, splitting 3h+ movies around `ffmpeg -af silencedetect` boundaries and stitching timestamps monotonically.
2. **Probed Audio Stream Selection & Post-Whisper Hallucination Guard:**
   - Explicitly `-map` the highest-channel non-commentary, non-visual-impaired stream matching the target or `original_language`, strip silence hallucinations, clamp `> 20s` runaway cues, and mark outputs `is_upgradeable = true`.
3. **Surgical Foreign-Dialogue Forced-Subtitle Synthesis:**
   - Mask out English dialogue & `♪` music spans using an in-memory English SDH `.srt`, isolate the `5.1` Center channel (`pan=mono|c0=FC`), and run confidence-gated `verbose_json` translation (`avg_logprob > -0.8`, `no_speech_prob < 0.4`) strictly on uncovered foreign-dialogue windows.
