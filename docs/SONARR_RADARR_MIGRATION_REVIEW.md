# Sonarr & Radarr Migration — Step-by-Step Feasibility & Gap Review

> **Status:** Design & Gap Audit for Review  
> **Scope:** Full-stack audit across `marquee-db`, `marquee-domain`, `marquee-integrations`, `marquee-core`, `marquee-server`, and `ui/` identifying every place a Sonarr (v3/v4) or Radarr (v3/v4/v5) migration would currently fail, drop data, or silently change behavior.  
> **Companion Architecture Docs:** [`V2_DESIGN.md`](./V2_DESIGN.md) · [`CODEBASE_MAP.md`](./CODEBASE_MAP.md) · [`EXTERNAL_API_REFERENCE.md`](./EXTERNAL_API_REFERENCE.md)

---

## Executive Summary & Difficulty Rating (1–10 Scale)

### Overall Difficulty: **6.5 / 10** (Live API Migration) · **8 / 10** (If Adding Offline `.zip` SQLite Backup Import)

| Scope / Phase | Difficulty | Effort Estimate | Why |
| :--- | :---: | :--- | :--- |
| **Phase 0 — Prerequisite Fixes** *(DB/Domain/UI gaps)* | **4 / 10** | Small–Medium | Localized dual SQLite/Postgres migrations, a few domain rules, and 3 existing UI bug/gap fixes. |
| **Phase 1 — Live API Migration Wizard** *(Catalog, Files, Monitoring, Quality, Rules, Exclusions, Blocklist, Naming)* | **6.5 / 10** | Medium–Large | Sonarr/Radarr `/api/v3/*` is stable and Marquee already has `prowlarr.rs`, `trash.rs`, `JobEngine`, and Arr-compatible naming. The real difficulty is **fidelity & edge cases**: multi-instance consolidation, Docker path remapping, chunked dual-DB transactions for 50k+ episodes, and preventing a day-1 re-download storm. |
| **Phase 2 — Infrastructure & History** *(Download Clients, Indexers, Notifications, Media Servers, Import Lists, History)* | **5.5 / 10** | Medium | High field-mapping surface area across ~20 `*arr` implementations plus clean UX for re-entering `********` redacted API secrets. |
| **Phase 3 — Offline `.zip` Backup / SQLite Upload** *(Optional)* | **8 / 10** | Large | Parses untrusted `.zip` + undocumented internal `sonarr.db`/`radarr.db` schemas across v3/v4/v5 versions; requires strict security hardening (zip-bomb/traversal/read-only SQLite isolation) and schema-version compatibility layers. |

**Why this is NOT a 9–10/10:** Marquee v2's 82-table schema, `JobEngine`, SSRF/redaction HTTP stack, TRaSH CF/profile converters (`trash.rs`), and Arr-compatible naming engine mean ~70% of the conceptual data model already aligns with Sonarr/Radarr. The hard parts are **correctness under edge cases** and **closing specific schema/UI parity gaps** before importing live user data.

---

## Why Long-Time Sonarr/Radarr Users Need More Than a Disk Scan

A disk scan alone loses years of curated state that never exists on the filesystem:
1. **Monitoring intent:** unreleased/missing titles, dropped shows, and per-episode/per-season unmonitored states.
2. **File provenance (`sceneName` / `originalFilePath` / `releaseGroup`):** once renamed years ago, original release metadata exists only in `*arr`'s database. Losing it drops Custom Format scores and triggers mass unwanted re-downloads.
3. **Curated guardrails:** Quality Profiles, Custom Formats, Release/Delay Profiles, Tags, Import Exclusions, and Download Blocklists.
4. **Multi-instance consolidation:** power users commonly run `Radarr` + `Radarr-4K` and `Sonarr` + `Sonarr-Anime` and want to merge them cleanly into one Marquee instance (either separate Libraries or side-by-side Version Targets).

---

## Step-by-Step Technical Review

Each step below walks through the migration pipeline in execution order: **what `*arr` provides → what Marquee supports today → where it fails → exact fix/decision required**.

---

### Step 1: Source Connection, Auth, Security & Migration Mode

**What `*arr` provides:**
- **Live API Mode:** Read-only REST calls to `/api/v3/*` authenticated via `X-Api-Key` (works for Sonarr v3/v4 and Radarr v3/v4/v5).
- **Offline Backup Mode (Optional Phase 3):** Standard `*arr` `.zip` backup containing `sonarr.db` / `radarr.db` (SQLite) + `config.xml`.

**What Marquee supports today:**
- Reusable SSRF-safe pooled HTTP + resilience + secret redaction stack in [`marquee-integrations/src/http/`](../crates/marquee-integrations/src/http/) and an existing `*arr` REST client template in [`prowlarr.rs`](../crates/marquee-integrations/src/indexers/prowlarr.rs).
- Interactive-session-only Admin RBAC pattern on `/api/v1/system/*` routes.

**Where migration fails / constraints today:**
- **Redacted secrets over Live API:** Sonarr/Radarr `/api/v3/{downloadclient,indexer,notification,importlist}` mask passwords, API keys, and webhook tokens as `********`. Live API migration **cannot** transfer those credentials silently.
- **No migration endpoints or job kind exist yet:** Nothing in `ALL_JOB_SPECS` (`crates/marquee-core/src/jobs/spec.rs`) or `/api/v1/system/*`.
- **Security invariants to uphold:** Must reject `AuthMethod::ApiKey` (interactive Admin session only), never persist the one-shot source `*arr` API key in DB or logs, enforce `reject_cloud_metadata_url` + `MetadataSafeDnsResolver` + `Policy::none()`, and never hold a DB write transaction open across `*arr` HTTP calls.

**Review Decisions:**
- [ ] Launch with **Live API Mode** first (Phase 1+2), deferring `.zip` SQLite backup upload to Phase 3?
- [ ] Enforce one-shot API key entry (held only in memory during the wizard/job, zeroized on finish)?

---

### Step 2: Tags & Global Naming Collisions

**What `*arr` provides:**
- Per-app `/api/v3/tag` lists and independent namespaces across Radarr and Sonarr (so both apps routinely have `"HD-1080p"`, `"Ultra-HD"`, `"qBittorrent"`, `"Discord"`, `"Plex"`, `"Not English"`, etc.).

**What Marquee supports today:**
- First-class `tags` table + 7 join tables: `version_target_tags`, `library_default_tags`, `indexer_tags`, `download_client_tags`, `delay_profile_tags`, `release_profile_tags`, `import_list_tags`.

**Where migration fails today:**
1. **Global `UNIQUE(name)` collisions across Radarr + Sonarr:**
   - `quality_profiles.name`, `custom_formats.name`, `download_clients.name`, `indexers.name`, `notification_channels.name`, `media_servers.name`, `delay_profiles.name`, `tags.name`, and `libraries.name` are all globally `UNIQUE`.
   - Importing Sonarr after Radarr (or importing a 2nd Radarr-4K instance) immediately hits `409 Conflict` unless the migrator supports explicit **merge vs. suffix/prefix** resolution (especially critical for TRaSH Custom Formats that share a name across Radarr v5 and Sonarr v4 but have **different** regex/numeric conditions!).
2. **Missing Tag join tables on 3 entities:**
   - [`notification_channels.rs`](../crates/marquee-db/src/entities/notification_channels.rs) — **no `notification_channel_tags`** (cannot preserve tag-scoped Discord/Webhook alerts, e.g., separate channels for Movies vs. TV or 4K vs. Kids).
   - [`media_servers.rs`](../crates/marquee-db/src/entities/media_servers.rs) — **no `media_server_tags`** (cannot preserve tag-scoped Plex/Jellyfin refresh connections).
   - [`collections.rs`](../crates/marquee-db/src/entities/collections.rs) — **no `collection_tags`** (Radarr monitored collections support tags).

**Fixes / Decisions Needed:**
- [ ] Add conflict policy per category in the wizard: `Reuse existing if identical` / `Rename with source prefix (e.g., "[Sonarr] HD-1080p")` / `Skip`.
- [ ] Decide whether to add `notification_channel_tags` (high value for users with separate Movie/TV Discord channels) and `media_server_tags` in Phase 0 or surface as a dry-run warning.

---

### Step 3: Libraries, Root Folders & Path Remapping

**What `*arr` provides:**
- `/api/v3/rootfolder` (list of root directories) and per-item `path` / `rootFolderPath`.
- Multi-instance setups (e.g., `Radarr` at `/movies` + `Radarr-4K` at `/movies-4k`, or `Sonarr` at `/tv` containing both `standard` TV and `anime` series).

**What Marquee supports today:**
- Multiple `libraries` per `media_type` (`movie`, `series`, `anime`), multiple `root_folders` per library, and native multi-version `version_targets` on a single canonical `media_item`.
- Strict path confinement (`ensure_folder_within_root` in [`targets/validation.rs`](../crates/marquee-core/src/targets/validation.rs#L117-L165)).

**Where migration fails today:**
1. **`root_folders.path` is globally `UNIQUE` + strict `libraries.media_type == media_items.media_type`:**
   - [`root_folders.rs`](../crates/marquee-db/src/entities/root_folders.rs#L10-L11) forbids two libraries from sharing a root path.
   - [`targets/crud.rs`](../crates/marquee-core/src/targets/crud.rs#L112-L120) rejects attaching an `anime` media item to a `series` library (and vice versa).
   - **Failure scenario:** A Sonarr user with one `/tv` root folder holding both `seriesType: "standard"` and `seriesType: "anime"` cannot split those shows into separate Marquee `Series` and `Anime` libraries without moving folders on disk.
2. **Container mount mismatch (Docker/NAS paths):**
   - Radarr sees `/movies/Dune (2021)`, while Marquee sees `/data/media/movies/Dune (2021)`. Without a root-folder path-prefix remapper in the wizard, `ensure_folder_within_root` rejects every single target or creates bogus root paths that don't exist in Marquee's container.
3. **Multi-instance duplicate `(library_id, media_item_id, label)`:**
   - `uq_vt_library_media_label` (`m20261218_000005_wave2_stability.rs`) rejects two targets on the same movie in the same library with the same label (e.g., both defaulting to `"Standard"`).

**Fixes / Decisions Needed:**
- [ ] In the wizard, require explicit mapping of every source `rootFolderPath` → `(Marquee Library, Marquee Root Folder, optional path-prefix rewrite)` plus a **Version Target Label** (e.g., `"1080p"`, `"4K"`, `"Anime"`) when importing into an existing library.
- [ ] For mixed Standard + Anime Sonarr root folders: import into a `series` library preserving `series_details.series_type = "anime"` (which still enables Anime naming/XEM/AniList correlation!) and surface an informational note explaining how to split into a dedicated Anime library later if desired.

---

### Step 4: Quality Definitions, Quality Tiers, Profiles & Custom Formats

**What `*arr` provides:**
- `/api/v3/qualitydefinition` (min/max/preferred MB/min per quality, separate for Radarr vs. Sonarr)
- `/api/v3/customformat` (arbitrary combinations of specifications + `includeCustomFormatWhenRenaming`)
- `/api/v3/qualityprofile` (ordered quality items & groups, cutoff, `upgradeAllowed`, `minFormatScore`, `cutoffFormatScore`, `minUpgradeFormatScore`, `formatItems`, and Radarr's top-level `language`)

**What Marquee supports today:**
- [`trash.rs`](../crates/marquee-integrations/src/quality_sync/sync/mapper/trash.rs) already maps Radarr v5 & Sonarr v4 CF JSON specs (including numeric ID divergence >= 26) and Quality Profiles with groups.
- [`conditions.rs`](../crates/marquee-domain/src/quality/conditions.rs) evaluates Radarr/Sonarr v3 exact required/optional CF grouping semantics.

**Where migration fails today:**
1. **Missing & Collapsed Quality Tiers (`16` canonical tiers vs. `22–30+` in `*arr`):**
   - Look at [`CANONICAL_QUALITIES`](../crates/marquee-domain/src/quality/types.rs#L18-L35) and [`normalize_external_quality`](../crates/marquee-domain/src/quality/resolution.rs#L82-L109):
     - **Dropped (`None`):** `HDTV-2160p`, `Raw-HD`, `BR-DISK`, `Bluray-576p`, `DVD-R`, `REGIONAL`, `Unknown`. If a user's cutoff is `HDTV-2160p`, cutoff mapping fails or shifts.
     - **Collapsed:** `DVD`, `SDTV`, `WEBDL-480p`, `WEBRip-480p`, `Bluray-480p`, `576p` all merge into one **`SD`** tier; `Telesync`, `Telecine`, `DVDSCR`, `BDSCR`, `WEBSCR` merge into **`Telesync`**; `CAM`, `Workprint` merge into **`CAM`**. Users who rank `Bluray-480p > WEBDL-480p > DVD > SDTV` lose separate ordering/cutoffs.
2. **Single global `quality_definitions` table (no `media_type` column):**
   - [`quality_definitions.rs`](../crates/marquee-db/src/entities/quality_definitions.rs#L9-L14) has `UNIQUE(quality_name)`. Importing both Radarr and Sonarr causes the second app's MB/min limits to overwrite the first.
   - Pushing limits into per-profile `quality_profile_items.{min,max}_mb_per_min` works for min/max, but **`quality_profile_items` has no `preferred_mb_per_min`** and [`scorer.rs`](../crates/marquee-domain/src/quality/scorer.rs#L118-L140) does not score `preferred_mb_per_min` tie-breaking.
3. **Missing Custom Format Specification Types:**
   - **`ReleaseTypeSpecification` (Sonarr v4: `SingleEpisode`, `MultiEpisode`, `SeasonPack`):** Widely used in TRaSH Sonarr v4 CFs (`Season Pack`). [`map_trash_implementation`](../crates/marquee-integrations/src/quality_sync/sync/mapper/trash.rs#L243-L255) falls through to `release_title` with raw integer strings (`"3"`), causing false matches!
   - **`YearSpecification` (Radarr v5)** and dedicated **`AudioChannelsSpecification`** do not exist in [`ConditionKind`](../crates/marquee-domain/src/quality/compiled.rs#L137-L172).
4. **Logic Bug in `exceptLanguage` (`LanguageSpecification`):**
   - [`trash.rs`](../crates/marquee-integrations/src/quality_sync/sync/mapper/trash.rs#L78-L96) folds `exceptLanguage: true` into `negate: spec.negate ^ except_lang` on `condition_type: "language"` instead of emitting `condition_type: "language_except"` (even though [`conditions.rs`](../crates/marquee-domain/src/quality/conditions.rs#L288) already implements `ConditionKind::LanguageExcept`!). On dual/multi-audio releases (`English + French`), `exceptLanguage: English` should return `true`, whereas negated `Language: English` returns `false`.
5. **No Advanced Profile-level `language` filter:**
   - Radarr v3/v4/v5 profiles have a top-level `language` (`Any`, `Original`, `English`, `French`, etc.). Marquee's Advanced [`QualityProfile`](../crates/marquee-domain/src/quality/types.rs#L251-L269) has no `language` field (only `simple_config.language` or per-target `preferred_language`).
6. **Regional & Rare Language Gaps:**
   - [`trash.rs`](../crates/marquee-integrations/src/quality_sync/sync/mapper/trash.rs#L342-L375) flattens `Portuguese (Brazil)` → `Portuguese` and `Spanish (Latino)` → `Spanish`.
   - [`map_language_token`](../crates/marquee-domain/src/quality/conditions.rs#L67-L122) omits `Flemish`, `Bosnian`, `Albanian`, `Afrikaans`, `Macedonian`, `Sinhala`, `Gujarati`.
7. **Validation Rejections on Valid `*arr` Profiles/CFs:**
   - [`validate_custom_format_input`](../crates/marquee-core/src/quality/validation.rs#L347-L355) rejects regex patterns `> 4 KiB` (giant release-group alternation CFs).
   - [`validate_profile_input`](../crates/marquee-core/src/quality/validation.rs#L45-L50) rejects `min_upgrade_increment < 1` (older Radarr profiles can have `0`; must clamp to `1`).

**Fixes / Decisions Needed (Phase 0):**
- [ ] Add `ConditionKind::ReleaseType` (`single_episode | multi_episode | season_pack`) to `marquee-domain` and wire into `trash.rs` + `scorer.rs`.
- [ ] Fix `trash.rs` to emit `condition_type: "language_except"` when `exceptLanguage: true` (preserving `spec.negate` separately).
- [ ] Add `HDTV-2160p` (and optionally `DVD` / `SDTV` / `WEBDL-480p` / `Bluray-480p` or keep SD collapse documented as a dry-run warning).
- [ ] When importing a Radarr profile with non-`Any` top-level `language`, auto-attach an equivalent Language CF (or set `preferred_language` on imported targets) and note it in the dry-run summary.
- [ ] Expand `map_language_token` to cover the remaining Radarr/Sonarr languages.

---

### Step 5: Release Profiles, Delay Profiles & Upgrade Policy

**What `*arr` provides:**
- Sonarr `/api/v3/releaseprofile` (`required`, `ignored`, `indexerId`, `tags`, plus v3 legacy `preferred` scored words).
- Sonarr/Radarr `/api/v3/delayprofile` (`enableUsenet`, `enableTorrent`, `preferredProtocol`, `usenetDelay`, `torrentDelay`, `bypassIfHighestQuality`, `bypassIfAboveCustomFormatScore`, `minimumCustomFormatScore`, `tags`).
- Media Management `downloadPropersAndRepacks` (`preferAndUpgrade`, `doNotUpgrade`, `doNotPrefer`).

**Where migration fails today:**
1. **CRITICAL: `delay_profiles` cannot disable a protocol (`enableUsenet` / `enableTorrent`):**
   - [`delay_profiles.rs`](../crates/marquee-db/src/entities/delay_profiles.rs#L13-L19) only has `preferred_protocol IN ('usenet', 'torrent', 'none')`. A migrated "Usenet Only" (`enableTorrent: false`) or "Torrent Only" (`enableUsenet: false`) delay profile **will silently fall back and grab from the forbidden protocol**.
2. **Single global default `delay_profiles` row:**
   - `uq_delay_profiles_single_default` allows only one default delay profile globally (no `media_type` column). A user with a 180m default delay in Sonarr and 0m in Radarr cannot represent both defaults without tagging every item in one of the apps.
3. **`release_profiles` has no `media_type` column:**
   - [`release_profiles.rs`](../crates/marquee-db/src/entities/release_profiles.rs) applies globally to all media types when untagged. Importing an untagged Sonarr Release Profile (e.g., ignoring TV-specific terms) will **accidentally filter Radarr movies too**.
4. **Sonarr v3 legacy `preferred` scored words:**
   - [`release_profiles.rs`](../crates/marquee-domain/src/quality/release_profiles.rs#L35-L43) only stores `required` and `ignored`. (v4 deprecated preferred words, so this only impacts v3 holdouts — could optionally auto-translate into Custom Formats.)
5. **Unconditional `PROPER` / `REPACK` upgrading:**
   - [`upgrade.rs`](../crates/marquee-domain/src/quality/upgrade.rs#L136-L145) always upgrades on `PROPER`/`REPACK` when CF score is `>=` current. TRaSH Guides users who set `downloadPropersAndRepacks = "doNotPrefer"` (managing Repack/Proper via CF scores instead) will experience unintended revision upgrades.

**Fixes / Decisions Needed (Phase 0):**
- [ ] Add `enable_usenet: bool` (default `true`), `enable_torrent: bool` (default `true`), and optional `media_type: 'any' | 'movie' | 'series' | 'anime'` to `delay_profiles` (adjusting default-profile uniqueness per `media_type` or keeping one fallback default).
- [ ] Add `media_type: 'any' | 'movie' | 'series' | 'anime'` to `release_profiles` (default `'any'`, set to `'series'` when migrating untagged Sonarr profiles).
- [ ] Add `propers_repacks_policy: 'prefer_and_upgrade' | 'do_not_upgrade' | 'do_not_prefer'` to `AutomationSettings` (or `MediaManagementConfig`) and honor it in [`upgrade.rs`](../crates/marquee-domain/src/quality/upgrade.rs#L136-L145).

---

### Step 6: Naming Templates & Media Management Settings

**What `*arr` provides:**
- `/api/v3/config/naming` (movie/series/season/specials/standard/daily/anime formats, `colonReplacementFormat`, `customColonReplacementFormat`, `multiEpisodeStyle`, `replaceIllegalCharacters`, `renameMovies`/`renameEpisodes`).
- `/api/v3/config/mediamanagement` (hardlinks, recycle bin, extra files, permissions `chmod`/`chownGroup`, free space, `unmonitorPreviousMovies`/`unmonitorPreviousEpisodes`, `availabilityDelay`, `episodeTitleRequired`, `downloadPropersAndRepacks`).
- `/api/v3/metadata` (Kodi/Emby/Jellyfin `.nfo` + local artwork writers).

**What Marquee supports today:**
- Arr/TRaSH-compatible single-pass template parser in [`naming/template.rs`](../crates/marquee-domain/src/naming/template.rs) and [`MediaManagementConfig`](../crates/marquee-domain/src/naming/config.rs#L40-L78) covering ~80% of common naming/file-handling settings.

**Where migration fails today:**
1. **Missing Naming Tokens in [`template.rs`](../crates/marquee-domain/src/naming/template.rs#L373-L510):**
   - Unsupported tokens silently drop to empty strings:
     - `{Air Date}` (space variant; Marquee only recognizes `{Air-Date}`!)
     - `{Movie TitleFirstCharacter}` / `{Series TitleFirstCharacter}`
     - `{Movie CleanTitleThe}` / `{Series CleanTitleThe}`
     - `{Movie OriginalTitle}` / `{Series OriginalTitle}`
     - `{Movie Certification}`
     - `{Movie Collection}` / `{Movie CollectionThe}`
     - `{Episode Title:N}` / `{Episode CleanTitle:N}` (max-length truncation syntax)
     - `{Custom Formats -ExcludedCF}` (Radarr v5 / Sonarr v4 CF exclusion filter)
     - `{MediaInfo SubtitleLanguages}`
2. **Multi-level folder templates break:**
   - [`naming/mod.rs`](../crates/marquee-domain/src/naming/mod.rs#L24-L31) passes rendered movie/series folder names through `sanitize_segment` (single path segment). Users with `{Movie TitleFirstCharacter}/{Movie Title} ({Release Year})` or `{Movie Collection}/{Movie Title}` get slashes stripped/replaced.
3. **Missing Media Management fields:**
   - No `custom` colon replacement string (`ColonReplacement` only has 5 fixed variants).
   - No `chown_group` (only `chmod_folder` / `chmod_file`).
   - No Radarr **Availability Delay** (±days offset from `minimumAvailability`).
   - No Sonarr **`Episode Title Required`** (`always | bulkSeasonReleases | never` — blocks grabbing "TBA" episodes).
   - **Zero `.nfo` / local artwork Metadata Writers** (Kodi/Emby/Jellyfin `.nfo` files).

**Fixes / Decisions Needed:**
- [ ] Phase 0 (quick wins): Add `{Air Date}` alias, `{Movie/Series CleanTitleThe}`, `{Movie/Series TitleFirstCharacter}`, `{Movie Collection}`, `{Episode Title:N}` truncation, and `{Custom Formats -...}` exclusion syntax to `template.rs`.
- [ ] In the Dry-Run Preview, validate imported naming templates against Marquee's token parser and flag any unsupported tokens or multi-level `/` folder formats before applying!
- [ ] Explicitly note `.nfo` writers, `chown_group`, and `availabilityDelay` as unsupported (dry-run warning) rather than blocking Phase 1.

---

### Step 7: Catalog Seeding, Monitoring State, Collections & Existing Media Files

**What `*arr` provides:**
- Radarr: `/api/v3/movie` (incl. `tmdbId`, `imdbId`, `monitored`, `minimumAvailability`, `qualityProfileId`, `path`, `tags`, `collection`, and embedded `movieFile` with `relativePath`, `sceneName`, `originalFilePath`, `releaseGroup`, `quality`, `edition`, `size`, `mediaInfo`, `indexerFlags`).
- Radarr: `/api/v3/collection` (`tmdbId`, `monitored`, `qualityProfileId`, `rootFolderPath`, `minimumAvailability`, `searchOnAdd`).
- Sonarr: `/api/v3/series` (`tvdbId`, `imdbId`, `tmdbId` on v4, `seriesType`, `seasonFolder`, `monitored`, `monitorNewItems`, `qualityProfileId`, `path`, `tags`, `seasons[]`), `/api/v3/episode?seriesId=...`, `/api/v3/episodefile?seriesId=...`.

**What Marquee supports today:**
- Canonical `media_items` + `media_external_ids` + `seasons` + `episodes` + `version_targets` + `version_target_episodes` + `media_files` (with `original_filename`, `release_group`, `quality_tier`, `quality_source`, `edition`, `custom_format_score`) + `media_file_episodes` + `collections`.
- TVDB-first refresh for TV/Anime via [`refresh/mod.rs`](../crates/marquee-core/src/catalog/refresh/mod.rs#L315-L340).

**Where migration fails today:**
1. **Post-Migration File Rescore Cutoff Drop (Day-1 Re-Download Risk):**
   - [`media_files.rs`](../crates/marquee-db/src/entities/media_files.rs) has **no `indexer_flags` column** and **no explicit `revision` column** (`PROPER`/`REPACK`).
   - During migration, we can write `custom_format_score` directly from `*arr` (and [`rollups.rs`](../crates/marquee-db/src/rollups.rs#L286-L300) trusts `file.custom_format_score` initially) — **however**, on the very first profile edit or metadata refresh (`rescore_files: true`), [`rollups.rs`](../crates/marquee-db/src/rollups.rs#L202-L219) recalculates CF scores from `original_filename` with `indexer_flags: &[]`.
   - Any file whose `*arr` score depended on `IndexerFlagSpecification` (`G_Freeleech`, `G_Internal`), `ReleaseTypeSpecification`, or MediaInfo (when `sceneName`/`originalFilePath` was missing in `*arr`) will drop in score and potentially trigger unwanted upgrades.
2. **Missing `seasons.monitored` and `monitorNewItems` (`all` / `none`):**
   - [`seasons.rs`](../crates/marquee-db/src/entities/seasons.rs) has no `monitored` flag; [`version_targets.rs`](../crates/marquee-db/src/entities/version_targets.rs) has no `monitor_new_items` flag.
   - Existing episode monitoring migrates 1:1 into `version_target_episodes`, but when a future season airs, `sync_seasons_and_episodes_in_tx` backfills new episodes using `monitor_preset` instead of honoring Sonarr's `monitorNewItems: "none"`.
3. **Performance & SQLite Write-Lock Discipline on Large Libraries:**
   - A veteran user can easily have 4,000 movies + 1,000 series + 80,000 episodes.
   - Calling TMDB/TVDB inline during migration would take hours and hit rate limits. Instead, migration **must** seed `media_items`, `seasons`, `episodes`, `version_targets`, `version_target_episodes`, and `media_files` directly from the `*arr` payloads in chunked write transactions (`<= 250–500` rows per TX, zero HTTP inside TX), compute rollups, and enqueue background `metadata_refresh` jobs afterward for posters/credits/ratings.
4. **TVDB-only Sonarr Series when TVDB Relay/Key is Disabled:**
   - If the user turned off the Marquee Metadata Relay and has no personal TVDB v4 key, Sonarr series lacking `tmdbId` will stay unrefreshed until cross-looked up via TMDB `/find/{tvdb_id}?external_source=tvdb_id`.
5. **Radarr legacy `minimumAvailability`:**
   - Older Radarr instances may still have `"tba"` or `"preDB"`; Marquee's DB CHECK only allows `'announced' | 'in_cinemas' | 'released'` (must normalize `"tba"`/`"preDB"` → `'announced'`).

**Fixes / Decisions Needed:**
- [ ] Add optional `indexer_flags_json` (or `indexer_flags`) to `media_files` (or preserve migrated `custom_format_score` floor / warn in dry-run for CFs using `IndexerFlagSpecification`).
- [ ] Add `monitor_new_items` (`'all' | 'none'`, default `'all'`) to `version_targets` and respect it in `sync_seasons_and_episodes_in_tx`.
- [ ] Support **"Shadow / Safe Cutover Mode"** during migration (optionally import targets unmonitored or enable `read_only_mode` / pause automatic sweeps until the user reviews cutoffs).

---

### Step 8: Guardrails — Import Exclusions, Blocklist & Activity History

**What `*arr` provides:**
- Radarr `/api/v3/exclusions` (`tmdbId`, `movieTitle`, `movieYear`)
- Sonarr `/api/v3/importlistexclusion` (`tvdbId`, `title`)
- Sonarr/Radarr `/api/v3/blocklist` (`sourceTitle`, `protocol`, `indexer`, `movieId`/`seriesId`, `episodeIds`, `date`, `message`)
- Sonarr/Radarr `/api/v3/history` (paginated grab/import/failed/deleted/renamed events)

**Where migration fails today:**
1. **HARD FAILURE — Sonarr `import_exclusions` cannot store `tvdbId`:**
   - [`import_exclusions.rs`](../crates/marquee-db/src/entities/import_exclusions.rs#L10) has `tmdb_id: i32 NOT NULL` and `UNIQUE(media_type, tmdb_id)`.
   - [`exclusions.rs`](../crates/marquee-core/src/targets/exclusions.rs#L56-L61) rejects `tmdb_id <= 0`.
   - Every Sonarr exclusion lacks a `tmdbId` and will fail insertion unless the schema supports nullable `tmdb_id` + `tvdb_id` (with dual SQLite/Postgres partial unique indexes) OR resolves every TVDB ID online (still failing for TVDB-only shows).
2. **`download_blocklist` has no `episode_id` column:**
   - [`download_blocklist.rs`](../crates/marquee-db/src/entities/download_blocklist.rs) stores `media_item_id`, `release_title`, `download_id`, `protocol`, `indexer_name`, `reason`. Because [`is_release_blocklisted`](../crates/marquee-core/src/acquisition/history.rs#L140-L160) matches by `release_title` or `download_id`, migrated Sonarr blocklist entries **still block bad releases**, but lose per-episode attribution in the UI.
3. **Activity History event mapping:**
   - [`enums.rs`](../crates/marquee-domain/src/enums.rs#L201-L210) supports `grabbed | imported | upgraded | failed | blocklisted | import_failed | relocated | deleted`. Sonarr/Radarr `episodeFileRenamed`/`movieFileRenamed` or `movieFolderImported` need mapping to `relocated`/`imported` (with original event metadata preserved in `details_json`).

**Fixes / Decisions Needed (Phase 0):**
- [ ] Migrate `import_exclusions` to support nullable `tmdb_id` + nullable `tvdb_id` with `CHECK(tmdb_id IS NOT NULL OR tvdb_id IS NOT NULL)` and dual partial unique indexes on `(media_type, tmdb_id)` and `(media_type, tvdb_id)` (updating `TargetService::is_excluded` and `import_lists` sync checks).

---

### Step 9: Infrastructure — Download Clients, Indexers, Media Servers, Notifications & Import Lists

**Where migration fails / drops functionality today:**

| Category | Supported in Marquee | Missing from Marquee (Skipped with Dry-Run Warning) | Field / Behavior Gaps on Supported Providers |
| :--- | :--- | :--- | :--- |
| **Download Clients** | `qBittorrent`, `Transmission`, `Deluge`, `rTorrent`, `SABnzbd`, `NZBGet`, `TorrentBlackhole`, `UsenetBlackhole` | `DownloadStation` (Synology), `Aria2`, `Flood`, `uTorrent`, `Hadouken`, `FreeboxDownload`, `Vuze`, `Tribler`, `NzbVortex` | Redacted passwords (`********`); no `post_import_category`, qBit `sequential`/`first_and_last`/`force_start`/`tags`/`content_layout`, SAB/NZBGet `recent/older` priority, Transmission custom `directory`. Only **one** category per media type (`movies`/`tv`/`anime`), conflicting when 2 Radarrs (`radarr`, `radarr-4k`) share one client. |
| **Indexers** | `Newznab`, `Torznab`, `TorrentRss` (plus full Prowlarr sync via [`prowlarr.rs`](../crates/marquee-integrations/src/indexers/prowlarr.rs)) | Native `*arr` tracker adapters (`PTP`, `BTN`, `HDBits`, `TorrentLeech`, `IPTorrents`, `Nyaa` direct, `FileList`, `Avistaz`, etc.) | Redacted API keys (`********`); no separate `animeCategories` field; no `failDownloads` / `rejectBlocklistedTorrentHashes`. **Best path:** detect Prowlarr-managed indexers and prompt user to connect Prowlarr directly instead! |
| **Remote Path Mappings** | `host`, `remote_path`, `local_path` | None — 1:1 match! | Deduplicate on `UNIQUE(host, remote_path)` when importing both Radarr & Sonarr. |
| **Media Servers** | `Plex`, `Jellyfin`, `Emby`, `Silo` | `Kodi / XBMC`, `Synology Indexer` | Redacted tokens (`********`); no tag scoping (`media_server_tags`). |
| **Notifications** | `Discord`, `ntfy`, `Gotify`, `Pushover`, `Telegram`, `Webhook`, `Apprise`, `CustomScript`, `Email` | `Notifiarr`, `Slack`, `Pushbullet`, `Matrix`, `Signal`, `Trakt` push, `Kodi`, `Join`, `Prowl`, `Mailgun`, `SendGrid`, `Simplepush` | Redacted webhooks/tokens (`********`); no tag scoping (`notification_channel_tags`); missing event toggles (`onApplicationUpdate`, `onHealthRestored`, `onManualInteractionRequired`, `onAdd`, `onDeleteForUpgrade`); `CustomScript` does not emit `sonarr_*`/`radarr_*` env vars. |
| **Import Lists** | `MDBList`, `Trakt`, `TMDB`, `Plex`, `Letterboxd` (user RSS), `CustomJson`, `CustomRss` | `IMDb` lists/watchlists, `Simkl`, `CouchPotato`, `Letterboxd` `/list/` HTML URLs | Redacted secrets/OAuth tokens; no per-list `monitor_preset` or `minimum_availability` on `import_lists`; no `listSyncLevel` (auto-unmonitor/remove items dropped from list). |

---

### Step 10: Frontend Traps (`ui/src/`) — Bugs That Hide or Destroy Migrated Data

Even before building a migration wizard, **three existing UI issues will actively break or clobber migrated records**:

1. **CRITICAL SILENT DATA LOSS — [`ReleaseProfilesTab.vue`](../ui/src/components/settings/indexers/ReleaseProfilesTab.vue#L25-L61):**
   - The modal only manages `name`, `enabled`, `requiredText`, and `ignoredText` — it does **not** display or submit `tag_ids` or `indexer_id`.
   - [`release_profiles.rs`](../crates/marquee-core/src/quality/release_profiles.rs#L145-L169) overwrites `indexer_id` with `None` and deletes all `release_profile_tags` on update.
   - **Result:** Editing a migrated tag-scoped or indexer-scoped Sonarr Release Profile in the UI and clicking Save **silently wipes its tags and indexer scope**, turning it into a global filter across the whole library.
2. **Broken `<select>` for `language_except` in [`QualitySettingsView.vue`](../ui/src/views/settings/QualitySettingsView.vue#L706-L714):**
   - [`CONDITION_TYPE_OPTIONS`](../ui/src/lib/quality.ts#L102-L115) omits `language_except` (and any new types like `release_type`). Opening a migrated CF containing those conditions renders an unmatched `<select>` and risks corrupting the condition on save.
3. **Truncated Language List in [`VersionTargetFormModal.vue`](../ui/src/components/media/target/VersionTargetFormModal.vue#L26-L28):**
   - [`TARGET_LANGUAGE_OPTIONS`](../ui/src/lib/targets.ts#L6-L33) only contains 27 languages, missing ~20 languages already supported by `*arr` and Marquee's own backend [`conditions.rs`](../crates/marquee-domain/src/quality/conditions.rs#L67-L122).
4. **Discoverability & Wizard UX Gaps:**
   - [`AdvancedModeEditor.vue`](../ui/src/components/quality/editor/AdvancedModeEditor.vue#L498-L530) hides `min_format_score`, `cutoff_format_score`, and `min_upgrade_increment` unless Raw Scores mode is toggled on.
   - Need a dedicated **Settings → System → Migrate from Sonarr / Radarr** wizard with:
     1. Connect & Inventory (detects app type/version, counts items/files/rules, detects Prowlarr-managed indexers).
     2. Mapping & Conflict Resolution (Root Folder → Library/Root Folder + Docker path-prefix rewrite + Version Label; name collision strategy; Shadow/Safe Cutover toggle).
     3. Dry-Run Compatibility Report (exact counts to create/merge/skip + every unsupported CF spec, collapsed tier, unsupported client/notification, and masked secret).
     4. Live Background Job Progress (SSE stream, cancel button, final report + clickable **"Complete Setup" checklist** for any redacted credentials).

---

## Step 11: Recommended Phased Rollout & Action Plan

### Phase 0 — Prerequisite Parity & Bug Fixes *(Do First — 4/10)*
- [ ] **Fix [`ReleaseProfilesTab.vue`](../ui/src/components/settings/indexers/ReleaseProfilesTab.vue)** to render and submit `tag_ids`, `indexer_id`, and `media_type`.
- [ ] **DB migration (`m0025`):**
  - `import_exclusions`: nullable `tmdb_id` + nullable `tvdb_id` + `CHECK` + dual partial unique indexes.
  - `delay_profiles`: add `enable_usenet`, `enable_torrent`, and `media_type`.
  - `release_profiles`: add `media_type`.
  - `version_targets`: add `monitor_new_items` (`'all' | 'none'`).
  - *(Optional)* `media_files`: add `indexer_flags_json` and `revision`; `notification_channel_tags` join table.
- [ ] **Domain & Mapper fixes:**
  - Add `ConditionKind::ReleaseType` (`SingleEpisode`, `MultiEpisode`, `SeasonPack`) + expose `language_except` and `release_type` in [`ui/src/lib/quality.ts`](../ui/src/lib/quality.ts).
  - Fix `exceptLanguage` mapping in [`trash.rs`](../crates/marquee-integrations/src/quality_sync/sync/mapper/trash.rs#L78-L96).
  - Add `HDTV-2160p` to `CANONICAL_QUALITIES` / `normalize_external_quality`.
  - Add `propers_repacks_policy` toggle to `AutomationSettings` and wire into [`upgrade.rs`](../crates/marquee-domain/src/quality/upgrade.rs#L136-L145).
  - Add missing common naming tokens (`{Air Date}`, `{TitleFirstCharacter}`, `{CleanTitleThe}`, `{Movie Collection}`, `{Episode Title:N}`, `{Custom Formats -...}`) to [`template.rs`](../crates/marquee-domain/src/naming/template.rs).
  - Sync [`TARGET_LANGUAGE_OPTIONS`](../ui/src/lib/targets.ts) with backend supported languages.

### Phase 1 — Live API Core Migration Wizard *(Highest User Value — 6.5/10)*
- [ ] **`marquee-integrations/src/arr_import/`:** Read-only SSRF-safe Radarr v3–v5 & Sonarr v3–v4 API client + DTOs + CF/profile/naming translators.
- [ ] **`marquee-core/src/migrations/arr/`:** `inspect`, `dry_run_preview`, and cancellable `JobEngine` handler (`arr_migration`) importing:
  - Tags, Quality Profiles, Custom Formats, Quality Definitions (or per-profile limits), Delay Profiles, Release Profiles
  - Root Folders, Movies / Series / Seasons / Episodes + exact per-episode monitoring + Collections
  - Existing Media Files (preserving `original_filename`, `release_group`, `quality_tier`, `edition`, `custom_format_score`) + atomic rollup recompute + post-migration background metadata refresh
  - Import Exclusions, Download Blocklist, Remote Path Mappings, Naming & Media Management settings
- [ ] **`marquee-server` & `ui/`:** Admin session-only `/api/v1/system/migrations/arr/{inspect,preview,start}` routes + `utoipa`/OpenAPI sync + 4-step Vue Wizard + Shadow/Safe Cutover mode + dual SQLite/Postgres integration tests.

### Phase 2 — Infrastructure & History Migration *(5.5/10)*
- [ ] Import Download Clients, Indexers (with Prowlarr auto-detection bypass), Media Servers, Notifications, and Import Lists (creating credential-requiring entries disabled with a **"Secrets Needed" post-migration checklist**).
- [ ] Optional paginated `/api/v3/history` import into `activity_history` (configurable time window, e.g., 90 days / 1 year / all).

### Phase 3 — Offline `.zip` Backup / SQLite Upload *(Optional — 8/10)*
- [ ] Hardened `.zip` upload (`sonarr.db` / `radarr.db` + `config.xml`) parsed read-only in `spawn_blocking` for retired/offline instances and unredacted credential migration.

---

## Open Review Questions Before Implementation

1. **Scope target for v1:** Start with **Phase 0 + Phase 1** (Live API core catalog, files, monitoring, quality, rules, exclusions, blocklist, naming) and follow with Phase 2 (clients/indexers/notifications/history)?
2. **Quality Definitions (`media_type` split):** Should we split `quality_definitions` into Movie vs. TV/Anime rows, or push per-app MB/min differences onto each migrated Quality Profile's per-tier overrides?
3. **SD Quality Tiers:** Keep Marquee's 16 canonical tiers (plus `HDTV-2160p`) with a clear dry-run warning when `*arr` SD sub-tiers (`DVD`, `SDTV`, `WEBDL-480p`, `Bluray-480p`) collapse into `SD`, or expand canonical tiers?
4. **Notification/Media Server Tag Scoping:** Worth adding `notification_channel_tags` in Phase 0 so users migrating separate Sonarr & Radarr Discord channels can keep them separated by tag/media type?
