# Marquee v3.0 — Native Subtitles & `alass` Timing Sync Technical Specification

> **Status:** Approved Design (Decisions Locked In — Milestone `v3.0-M4`)  
> **Parent Blueprint:** [`V3_DESIGN.md`](./V3_DESIGN.md) · **Baseline:** [`AGENTS.md`](../AGENTS.md) · [`EXTERNAL_API_REFERENCE.md`](./EXTERNAL_API_REFERENCE.md)

> [!IMPORTANT]
> **Goal:** Replace **Bazarr** natively inside Marquee v3.0 with 100% deterministic Rust pipelines—zero Python dependencies, zero AI/LLM dependencies, 100% `rustls`, strict Core-vs-Sidecar isolation (`subtitles/` 1-way sidecar), and dual SQLite + PostgreSQL parity.
>
> **Locked Product Decisions:**
> 1. **Deterministic Core v3.0 (AI Speech-to-Text Parked in `v3.1 Labs`):** Core v3.0 focuses strictly on rich stream probing, unflagged embedded forced-track extraction, 6 community subtitle providers, `moviehash` + release-token scoring, UTF-8/ad/SDH sanitization, and pure-Rust `alass` audio timing sync. Optional Whisper STT (`SubGen`) and foreign-dialogue forced-sub synthesis sit on the **`v3.1 Labs`** back burner (§7).
> 2. **Docker `ffmpeg` Bundling:** `ffmpeg` ships alongside `ffprobe` in the official Marquee container image (powering both embedded MKV stream extraction and `alass` `8 kHz` PCM audio-timing alignment).

---

## 1. End-to-End Deterministic Subtitle Pipeline

```mermaid
flowchart TD
    IMP["File Imported / Scanned"] --> PROBE["ffprobe Stream & Sidecar Inventory (+ Unflagged Sparse Forced Extractor)"]
    PROBE --> EVAL{"Profile Satisfied? (Language, Forced/SDH, Text vs PGS)"}
    EVAL -- "Yes" --> DONE["Up to Date"]
    EVAL -- "No" --> SEARCH["Step 1: Concurrent Community Provider Search"]
    SEARCH --> SCORE["Step 2: OSDB 64 KiB Hash + Release-Token Scorer"]
    SCORE -- "Score >= Threshold" --> DL["Download + Bounded Unpack + UTF-8 & Ad/SDH Scrub"]
    DL --> SYNC{"Exact Hash Match?"}
    SYNC -- "Yes" --> WRITE["Atomic Root-Confined Sidecar Write + Outbox Server Refresh"]
    SYNC -- "No (Sync Enabled)" --> ALASS["Pure-Rust alass Audio Timing Alignment"]
    ALASS --> WRITE
    SCORE -- "No Match Yet" --> BACKLOG["Queued for Adaptive subtitle_backlog_sweep Retry"]
```

---

## 2. Complete External API Catalog & Wire Contracts

Every adapter lives in `crates/marquee-integrations/src/subtitles/<provider>.rs` behind a single `SubtitleProvider` trait and declarative `SubtitleProviderCapabilities`, obeying all shared HTTP & SSRF rules in [`EXTERNAL_API_REFERENCE.md`](./EXTERNAL_API_REFERENCE.md).

### Community Subtitle Providers (`PublicOnlyDnsResolver` — Strict Public HTTPS)

| Provider | Base URL & Auth | Exact Endpoints & Query Strategy | Rate Limits & Quirks |
| :--- | :--- | :--- | :--- |
| **OpenSubtitles.com (REST v1)** | `https://api.opensubtitles.com/api/v1`<br>Headers: `Api-Key: <key>`, `User-Agent: Marquee v<ver>`, optional `Authorization: Bearer <jwt>` | 1. `POST /login` (optional user credentials → caches 24h JWT + VIP `base_url` strictly validated against `*.opensubtitles.com` HTTPS)<br>2. `GET /subtitles?moviehash={16_hex}&imdb_id={num}&tmdb_id={id}&season_number={s}&episode_number={e}&languages={csv}&foreign_parts_only={include\|only}` (`moviehash` sent whenever file `>= 128 KiB`)<br>3. `POST /download` `{ "file_id": id }` → pre-signed `link` + `remaining` quota | `5 RPS` `HttpResilience` gate; track `ratelimit-remaining` & daily download `remaining` quota (pause provider until `reset_time_utc` when `remaining == 0`).<br>**Never Use:** Retired XML-RPC `api.opensubtitles.org`. |
| **SubDL (REST v1)** | `https://api.subdl.com/api/v1`<br>Download host: `https://dl.subdl.com`<br>Query auth: `api_key=<key>` | 1. `GET /subtitles?api_key={key}&imdb_id={tt}&tmdb_id={id}&type={movie\|tv}&season_number={s}&episode_number={e}&languages={UPPER_CSV}&subs_per_page=30`<br>2. `GET https://dl.subdl.com{url}` (returns `.zip` archive; supports season-pack ZIPs via episode filename parser) | `3 RPS` gate; add `api_key` to `redact_url_secrets`; extract `.srt`/`.ass` from `.zip` in memory (`compressed <= 10 MiB`, `entries <= 64`, `Read::take(16 MiB)` uncompressed cap). |
| **Jimaku.cc (Anime Primary)** | `https://jimaku.cc/api`<br>Header: `Authorization: <key>` | 1. `GET /entries/search?anilist_id={id}` (uses Marquee's `anime_id_mappings` directly; caches `anilist_id → entry_id` 24h)<br>2. `GET /entries/{entry_id}/files?episode={abs_or_rel_ep}` → direct `.ass`/`.srt` or `.zip` URLs (skips rare `.rar`/`.7z` entries) | `25 RPM` (`~0.4 RPS`) gate + `Retry-After`; preserves styled `.ass` tracks & Signs/Songs flags; streaming `.zip` cap (`compressed <= 10 MiB`, `entries <= 64`, `Read::take(16 MiB)` uncompressed). |
| **AnimeTosho (Anime Zero-Key)** | `https://feed.animetosho.org/json`<br>Auth: *None required* | 1. `GET /json?eid={anidb_episode_id}` (or `?aid={anidb_id}&q={ep}` via `anime_id_mappings`)<br>2. Inspect `entries[].attachments[]` (`type == "subtitle"`, language tags, standalone `.ass.xz` / `.srt.xz` attachment URLs on `storage.animetosho.org`) | `1 RPS` gate; pure-Rust `.xz` (`lzma-rust2`) streaming decompression (`compressed <= 10 MiB`, `Read::take(16 MiB)` uncompressed cap, **zero** `.7z`/`liblzma`/C FFI). |
| **Gestdown (TV / Addic7ed Proxy)** | `https://api.gestdown.info`<br>Auth: *None required*<br>`Accept: application/json` | 1. `GET /shows/external/tvdb/{tvdb_id}` → caches `show_unique_id` (7d TTL)<br>2. `GET /subtitles/get/{show_unique_id}/{season}/{episode}/{iso639_2b}`<br>3. `GET /subtitles/download/{subtitle_id}` | `2 RPS` gate; `423 Locked` means Gestdown is refreshing upstream cache—treat as transient `Retry-After: 15s`, never permanent failure. |
| **Podnapisi (Multi-Language)** | `https://www.podnapisi.net`<br>Auth: *None required* | 1. `GET /subtitles/search/old?sXML=1&sK={title}&sY={year}&sTS={s}&sTE={e}&sL={lang}` (`quick-xml` parser)<br>2. `GET /subtitles/{pid}/download` (`.zip` payload) | `1 RPS` gate + aggressive circuit breaker (`3 failures / 5m`) due to periodic upstream `504` blips. |

---

## 3. Pure-Rust Domain Logic (`marquee-domain/src/subtitles/`)

### 3.1 OSDB 64 KiB `moviehash` (Zero Dependencies, `< 2 ms` per File)
OpenSubtitles' `moviehash` sums little-endian `u64` words across the **first 64 KiB** and **last 64 KiB** of the video file plus total `file_size_bytes` (`wrapping_add`). Run inside `tokio::task::spawn_blocking` via `open_regular_file_nofollow`—reads only `128 KiB` off NAS/spinning disks regardless of whether the file is 2 GB or 90 GB.

### 3.2 Candidate Scoring Matrix (0–120 Points)
Mirrors and simplifies Bazarr's Sonarr/Radarr scoring using `marquee_domain::parser::parse_release_name`:

| Signal | Movie Points | Episode Points | Notes |
| :--- | :---: | :---: | :--- |
| **Exact `moviehash` Match** | **120** *(auto-win)* | **120** *(auto-win)* | Guarantees frame-accurate sync; skips `alass` |
| **IMDb / TMDB / TVDB / AniList ID Match** | +50 | +40 | Hard filter when provider supports ID lookup |
| **Season + Episode Match** | — | +30 | Required for TV/Anime |
| **Source Group Match** (`WEB-DL` vs `BluRay` vs `HDTV`) | +20 | +20 | Critical for commercial-cut / studio-intro alignment |
| **Release Group Match** (e.g. `FLUX`, `NTb`, `SubsPlease`) | +18 | +18 | Exact cut match |
| **Edition Match** (`Director's Cut`, `Extended`, `IMAX`) | +12 *(mismatch: -40)* | — | Prevents theatrical subs on Extended editions |
| **Resolution + Video Codec Match** | +6 | +6 | Tie-breaker |
| **Minimum Acceptance Threshold** | **>= 70** | **>= 80** | Configurable per profile |

### 3.3 Encoding, Spam & SDH Scrubbers
Every downloaded or uploaded subtitle passes through a pure-Rust sanitization pipeline before touching disk:
1. **Charset Normalization:** `chardetng` + `encoding_rs` auto-converts legacy `Windows-1252`, `Windows-1250`, `Shift_JIS`, `GB18030`, and `UTF-16` BOM payloads to clean **UTF-8** (preserving `.ass` styling blocks and `[Script Info]` headers).
2. **Malware & Ad Cue Removal:** Strips HTML `<script>`/`<iframe>` tags, control characters, and known scene ad watermarks (`"Support us and become VIP member"`, `"Advertise your product or brand here"`, `"Subtitles by OpenSubtitles"`).
3. **Optional SDH-to-Normal Conversion:** When a profile wants standard (`non-HI`) subtitles and only an SDH `.srt` meets the score threshold, strips bracketed sound effects (`[door creaks]`, `(sighs)`, `♪ ... ♪`) and drops empty cues.

### 3.4 Pure-Rust `alass` Audio Timing Alignment
- **When triggered:** Never on `moviehash` matches (`score == 120`); automatically run (when `auto_sync_timing = true` on profile) when a fallback release (`BluRay` sub on `WEB-DL` file) is selected, or on-demand via **"Sync Timing"** in the UI.
- **How it runs:** Bounded `ffmpeg` subprocess extracts mono `8 kHz` PCM (`-ac 1 -ar 8000 -f s16le`, capped at `30s` wall-clock timeout in isolated Unix process group), piped into pure-Rust VAD + dynamic-programming split/framerate aligner (`alass-core` logic—zero C/Python FFI).

---

## 4. Database Schema (Dual SQLite + PostgreSQL Parity)

All PKs use monotonic `BIGINT` (`i64`); enums use `VARCHAR` + dual-engine `CHECK` constraints; migrations include populated-FK `down()` coverage:

1. **`subtitle_providers`**
   - `id`, `name` (UNIQUE), `provider_type` (`CHECK IN ('opensubtitles','subdl','jimaku','animetosho','gestdown','podnapisi')`), `enabled`, `priority`, `base_url`, `config_json`, `secret_enc` (ChaCha20-Poly1305 AAD `"subtitle_provider:{id}"`), `allow_insecure_tls`, `consecutive_failures`, `backoff_until`, `quota_remaining`, `quota_reset_at`, `last_error`, `created_at`, `updated_at`.
2. **`subtitle_profiles`** & **`subtitle_profile_items`**
   - Profile: `id`, `name` (UNIQUE), `ignore_embedded_pgs` (`bool` — treats bitmap PGS/VobSub as missing so Plex/Jellyfin gets direct-play `.srt`), `auto_sync_timing` (`bool`, default `true`), `strip_sdh_when_standard` (`bool`, default `false`).
   - Items: `id`, `profile_id` (FK CASCADE), `language` (BCP-47), `forced` (`bool`), `hearing_impaired` (`'exclude' | 'prefer' | 'only' | 'any'`), `min_score` (`i32`).
   - Library & Target binding: nullable `subtitle_profile_id` FK (`ON DELETE SET NULL`) on `libraries` and `version_targets` (target overrides library default, identical to `quality_profile_id`).
3. **`media_subtitles`**
   - `id`, `media_file_id` (FK `media_files(id) ON DELETE CASCADE`), `source` (`CHECK IN ('embedded','sidecar','provider')`), `stream_index` (nullable `i32` for embedded), `relative_path` (nullable `TEXT` for external sidecars, relative to root folder), `language`, `format` (`'srt' | 'ass' | 'vtt' | 'pgs' | 'vobsub' | 'other'`), `forced` (`bool`), `hearing_impaired` (`bool`), `provider_type`, `provider_sub_id`, `match_score`, `is_upgradeable` (`bool`), `timing_synced` (`bool`), `discovered_at`.
4. **`subtitle_history`** & **`subtitle_blocklist`**
   - Tracks downloads, timing syncs, and `(provider_type, provider_sub_id, media_file_id)` blocklist entries so 1-click **"Blocklist & Replace Subtitle"** never re-downloads the same bad `.srt`.

---

## 5. Background Jobs, Queue Isolation & Security Invariants

### Job Specs ([`jobs/spec.rs`](../crates/marquee-core/src/jobs/spec.rs))

| `kind` | `QueueClass` | Schedule / Trigger | Concurrency & Pacing |
| :--- | :---: | :--- | :--- |
| `subtitle_post_import` | `ExternalApi` | Enqueued via `FileLifecycleHook::on_file_imported_tx` | Deduped per `media_file_id`; instant community search after import |
| `subtitle_backlog_sweep` | `ExternalApi` | Scheduled every `2h` (adaptive age backoff) | Searches items `< 14d` old every `2h`; older missing items every `7d`; respects provider quotas |
| `subtitle_sync_timing` | `DiskIo` | Automatic on non-hash match (when enabled) + on-demand `202 Accepted` | Runs `ffmpeg` 8 kHz PCM extract + `alass` alignment strictly outside `write_tx`, respecting `CancellationToken` |

### Security, Filesystem & Backup Invariants
1. **Strict Public SSRF Guard:** All 6 community providers use `HttpClientFactory::get_or_build_public_only_no_redirects` (blocking private LAN/loopback/cloud-metadata DNS rebinding).
2. **Origin-Bound Secret Anti-Exfiltration:** Saving or testing a subtitle provider checks `same_url_origin(prev.base_url, next.base_url)`; changing `base_url` origin or downgrading `allow_insecure_tls` requires re-supplying `api_key`.
3. **Interactive Session Control Plane:** Creating/editing `subtitle_providers` requires `AuthPolicy::SessionAll(&[Permission::SystemSettings])` (API keys rejected).
4. **Root-Confined Atomic Sidecar Writes:** External subtitles write to `<video_dir>/.<stem>.<uuid>.tmp` via `ensure_within_root` + `open_regular_file_nofollow`, apply configured Unix file permissions & group ownership (`media_fs::permissions`), `rename_noreplace` into `<video_stem>.<lang>[.forced|.sdh].<srt|ass>`, `sync_parent_dir`, and enqueue a debounced `MediaServerEvent` refresh in `outbox_events` inside the DB commit transaction.
5. **Config Backup, Secret Key Rotation & Slice Manifest Parity:**
   - Wire `subtitle_providers.secret_enc` (ChaCha20-Poly1305 AAD `"subtitle_provider:{id}"`) into [`system/backups/key_rotation.rs`](../crates/marquee-core/src/system/backups/key_rotation.rs), and include `subtitle_providers`, `subtitle_profiles`, `subtitle_profile_items`, and `libraries.subtitle_profile_id` in `archive.rs`, `config_restore.rs`, and `validation/mod.rs`.
   - Register `subtitles/` in `SIDECAR_DIRS`, all 6 subtitle tables in `SIDECAR_ENTITIES`, and all new files in `scripts/audit-slices.tsv`.

---

## 6. 3-Wave Vertical Implementation Plan (`<= 1,500` Non-Test Prod Lines per Wave)

- **Wave S1 (`W9`) — Rich Stream Probing, Unflagged Forced-Track Detection, Schema & Sidecar Inventory:**
  - Upgrade `mediainfo::parser` to emit `ProbedSubtitleStream` (`codec`, `forced`, `hearing_impaired`, MKV header `tags.NUMBER_OF_FRAMES*` / `tags.NUMBER_OF_BYTES*` cue/byte density—**never** running slow `ffprobe -count_packets` full-file video/audio scans over NAS mounts) & `ProbedAudioStream` (`stream_index`, `channel_layout`, `is_commentary`, `is_visual_impaired`).
  - **Deterministic Unflagged Embedded Forced-Track Extractor (Core v3.0):** Automatically detects sparse secondary same-language text streams (`1%–15%` cue/byte density of the primary dialogue stream from MKV stream tags, or a fast subtitle-only `ffmpeg -map 0:s:<idx> -c copy -f srt -` pass when multiple same-language text subtitle streams lack MKV stats tags, excluding `Signs`/`Commentary`) where release groups forgot `disposition.forced = 1`, extracting them cleanly to `<stem>.<lang>.forced.srt`.
  - Dual SQLite/PG migration (`subtitle_providers`, `subtitle_profiles*`, `media_subtitles`, `subtitle_history`, `subtitle_blocklist`), backup/key-rotation registration, `FileLifecycleHook` in [`hooks.rs`](../crates/marquee-core/src/hooks.rs), and scanner/importer sidecar inventory sync.
- **Wave S2 (`W10`) — Domain Scorer, Scrubbers & Core REST Providers:**
  - `marquee-domain::subtitles` (64 KiB `moviehash`, release-token scorer, `foreign_parts_only` forced-track matching, `encoding_rs` UTF-8 normalizer, ad/SDH scrubbers).
  - `SubtitleProvider` trait + `opensubtitles.rs`, `subdl.rs`, `gestdown.rs`, and `podnapisi.rs` adapters.
- **Wave S3 (`W11`) — Anime Providers, Pure-Rust `alass` Timing Sync, `subtitles/` Orchestrator & UI:**
  - `jimaku.rs` + `animetosho.rs` (pure-Rust `Read::take(16 MiB)`-bounded `.xz`/`.zip` extraction + `anime_id_mappings` lookup, zero `.7z`).
  - Pure-Rust `alass` audio timing alignment (`ffmpeg` 8 kHz mono PCM + VAD/DP aligner), `subtitles/` sidecar service, adaptive `subtitle_backlog_sweep` & `subtitle_post_import` jobs, `/api/v1/subtitles/*` `utoipa` routes, RBAC matrix tests, Settings → Subtitles UI, and Media Detail interactive Subtitle Picker / Upload / Sync / Blocklist modal.

---

## 7. Back-Burner / `v3.1 Labs` Track — Optional Whisper STT (`SubGen`) & Foreign-Dialogue Forced-Sub Synthesis

> [!NOTE]
> **Parked in `v3.1 Labs`:** Core v3.0 (`Waves S1–S3`) delivers 100% deterministic Bazarr replacement. If optional speech-to-text generation for unsubbed media is pursued later in `v3.1 Labs`, preserve these engineering guardrails:

1. **Dual-Protocol External Whisper Adapter (Zero Bundled ML Weights):**
   - **`whisper_asr` (Self-Hosted LAN `whisper-asr-webservice` / `SubGen`):** Streams mono `16 kHz` `s16le` PCM (`POST {base_url}/asr?encode=false&vad_filter=true&output=srt`) using `get_or_build_no_redirects` + `reject_cloud_metadata_url` + origin-bound secret anti-exfiltration.
   - **`openai_stt` (Speaches / Groq / OpenAI `/v1/audio/{transcriptions,translations}`):** Encodes mono `16 kHz` `24 kbps` VoIP Opus (`~8.1 MiB` per 45m episode, `~21.6 MiB` per 2h movie), using `ffmpeg -af silencedetect=noise=-35dB:d=0.6` around ~80m boundaries to split 3h+ movies `> 24 MiB` without cutting mid-word and stitching timestamps monotonically.
2. **Probed Audio Stream Selection & Post-Whisper Hallucination Guard:**
   - Explicitly `-map` the highest-channel non-commentary, non-visual-impaired stream matching the target or `original_language` (never feeding foreign audio into same-language `transcribe`), strip silence hallucinations (`"Thank you for watching"`, `"Subtitles by Amara.org"`), clamp `> 20s` runaway cues, and mark outputs `is_upgradeable = true` so later community uploads replace them.
3. **Surgical Foreign-Dialogue Forced-Subtitle Synthesis:**
   - Mask out normal English dialogue & `♪` music spans using an in-memory English SDH `.srt`, isolate the `5.1` Center channel (`pan=mono|c0=FC`), and run confidence-gated `verbose_json` translation (`avg_logprob > -0.8`, `no_speech_prob < 0.4`) strictly on uncovered foreign-dialogue windows.
