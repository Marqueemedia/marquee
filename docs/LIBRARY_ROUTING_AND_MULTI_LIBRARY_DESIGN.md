# Versions, Multi-Library & Routing Rules — Implementation Blueprint

> **Status:** Agreed Blueprint (Phase-by-Phase Implementation with Review Checkpoints)
> **Scope:** `marquee-domain`, `marquee-db`, `marquee-core`, `marquee-arr-v3`, `marquee-server`, and `ui/src/`
> **Related Spec:** [`docs/V2_DESIGN.md`](./V2_DESIGN.md)

---

## 1. Problem Statement & Design Goals

Many media servers maintain separate physical libraries on disk for the same media type—for example:

- **Movies** (`/mnt/data/movies`) — 1080p standard library
- **4K Movies** (`/mnt/data/4kmovies`) — 2160p library kept separate to avoid transcoding
- **Kids Movies** (`/mnt/data/kids-movies`) — family-friendly library exposed to restricted Plex/Jellyfin profiles

Marquee v2’s database already supports this cleanly because **`media_items`** is pure canonical catalog identity (deduplicated globally by `media_external_ids`) and **`version_targets`** holds per-library/per-version intent (`library_id`, `root_folder_id`, `folder_path`, `quality_profile_id`, `label`, `edition`, tags).

However, five things are still missing to make multi-library setups effortless:

1. **Automated Library Routing Rules** tied directly to the `version_targets` lifecycle—so adding a 4K version, tagging a movie `#kids`, or upgrading a 1080p movie to 2160p automatically routes to the right library and path.
2. **Configurable Same-Library Multi-Version Folder Layout** (`shared_folder` vs `separate_folders`) in **Settings → Versions & Multi-Library**, plus sibling-file ownership isolation in `ScannerService` so both layouts work safely.
3. **Safe Cross-Library Target Relocation (`Move Target`)**—moving an existing version target (and optionally its files) between libraries as an async `disk_io` job with post-commit cleanup and dual-path media server refresh.
4. **One-Click Multi-Library Add & Multi-Version Collision Handling**—letting users add a title to multiple libraries at once (e.g., `Movies` + `4K Movies`), while catching accidental overlaps with clear warnings and three choices (`Keep Both`, `Replace`, `Pin/Cancel`).
5. **Multi-Library Hero & Library UX Polish**—showing which library each version card belongs to on the single Media Hero page, preserving `?target=` selection from library views, and making destructive Hero actions multi-library-aware.

### Architectural Invariants Preserved

- Strict 6-crate one-way DAG (`marquee-domain` remains pure Rust with zero DB/HTTP/Tokio dependencies).
- Dual **SQLite + PostgreSQL** compatibility on every migration, constraint, and query.
- Compile-time `ReadDb` purity on all `GET` and simulation/preview endpoints; zero `OnceLock` globals.
- No filesystem I/O inside DB write transactions; all file moves run as `CancellationToken`-aware async jobs (`queue_class = 'disk_io'`) and emit media server refreshes via `outbox_events`.
- 100% `utoipa` OpenAPI 3.1 coverage synced into `ui/src/api/schema.d.ts`, mobile-first responsive UI (`390px` / `768px`, `text-base sm:text-sm`, no hover-only actions).

---

## 2. Core Mental Model & User Workflows

```mermaid
flowchart TD
    MI["Canonical media_items\n(e.g., Toy Story, TMDB #862)"]
    MI --> T1["Version Target #1\nMovies · /mnt/data/movies\n1080p · Auto"]
    MI --> T2["Version Target #2\n4K Movies · /mnt/data/4kmovies\n2160p HDR · Auto"]
    MI --> T3["Version Target #3\nKids Movies · /mnt/data/kids-movies\n1080p · Pinned"]

    T1 & T2 & T3 --> HERO["Single Media Hero Page (/media/:id)\nAll versions shown with Library Badge, Path & Specs"]
```

### The Four Core Workflows

#### Workflow A — Add-Version / Add-Title Routing (Primary Case)
1. User already owns *Inception (2010)* in `Movies` (`1080p`).
2. User clicks **Add Version** on the Hero page and selects their `4K Remux` Quality Profile (or in `AddMediaModal`, picks *Toy Story* and attaches tag `#kids`).
3. Routing Rules evaluate live:
   - A `Resolution = 2160p` rule matches because every allowed quality tier in `4K Remux` is `2160p`.
   - The modal auto-fills **Library: `4K Movies`**, **Root Folder: `/mnt/data/4kmovies`**, and **Label: `4K`** (with a pill: `Matched rule: 4K Movies`).
4. The user can accept the routed destination (`routing_mode = 'auto'`) or manually pick a different library (`routing_mode = 'pinned'`).

#### Workflow B — Import-Time Relocation on Upgrade
1. User has a single target for *Inception (2010)* in `Movies` (`/mnt/data/movies`) with a mixed quality profile (`1080p → upgrade to 2160p`).
2. At Add time, the profile is mixed (allows both `1080p` and `2160p`), so the `2160p` resolution rule does **not** force it into `4K Movies` prematurely.
3. Later, a `2160p` upgrade downloads. During `ImportService::import_file`, the file is parsed/probed as `2160p`.
4. The `2160p → 4K Movies` rule (with `relocate_on_import = true`) matches:
   - The new `2160p` file is transferred **directly** into `/mnt/data/4kmovies/Inception (2010)/...` (single transfer—no double copy).
   - The superseded `1080p` file is deleted/recycled from `/mnt/data/movies/Inception (2010)/...`, and empty parent directories are pruned.
   - `version_targets` is updated atomically (`library_id`, `root_folder_id`, `routed_by_rule_id`), and `ActivityEventType::Relocated` is logged.
   - Two `outbox_events` (`media_server.refresh`) are enqueued in the same transaction: one for the **old** path and one for the **new** path.

#### Workflow C — Tagging an Existing Title / Manual "Move to Library"
1. User adds tag `#kids` to an existing movie target in `Movies`.
2. Marquee never moves multi-GB files inline during `PATCH /targets/{id}`. Instead:
   - The response includes a lightweight `routing_suggestion` when a rule now points to a different library.
   - The UI shows a clear banner/prompt (*"Matches rule 'Kids Movies' → `/mnt/data/kids-movies`. Move now?"*)—or, if the rule opts into `auto_move_on_retag`, enqueues a `target_move` background job (subject to Read-Only Safe Mode and collision checks).
3. Users can also invoke **Move to Library…** explicitly from any version target’s edit/actions menu.

#### Workflow D — Dry-Run Preview & Batch Reconcile
1. After creating or reordering routing rules, the user clicks **Preview Reconcile** on `Settings → Routing Rules`.
2. Marquee evaluates all non-pinned targets (`routing_mode = 'auto'`) using `ReadDb` and returns a diff table:
   - Current library & path → Proposed library & path, matched rule name, file count/size, and any **Collision Warning**.
3. User reviews, adjusts individual items (`Keep Both`, `Replace`, or `Skip/Pin`), and clicks **Apply Selected**, which enqueues an async `routing_reconcile_apply` `disk_io` job.

---

## 3. Rule Evaluation & Collision Semantics

### 3.1 Priority & Matching Rules

- Rules are evaluated in ascending `(priority, id)` order (**first-match-wins**).
- Within a single rule, all non-empty condition groups combine with **AND**; multiple values inside one condition group combine with **OR** (e.g., `tag in [#kids, #family] AND content_rating in [G, PG]`).
- **Dual-Stage Resolution Matching** (one rule works for both Add-Time and Import-Time):
  - **Add-Time / Target-Intent Stage:** A `resolutions` condition (e.g., `["2160p"]`) matches if the target’s selected `QualityProfile` is **strictly scoped** to those resolutions (i.e., every allowed tier in the profile maps to a resolution in the rule’s list, such as `Remux-2160p`, `Bluray-2160p`, `WEBDL-2160p`). Mixed profiles (`1080p` + `2160p`) do **not** match `resolutions` at Add-Time and instead defer to Import-Time.
  - **Import-Time Stage:** `resolutions` and `hdr_formats` match against the **actual probed/parsed metadata** of the incoming file.
  - **Reconcile Stage:** Matches against the target’s existing `best_resolution` / `best_hdr` (if files exist) or strict profile resolution (if no files exist yet).

### 3.2 Media Type Guardrails (Movies vs. Series/Anime)

- **Add-Time, Tag/Metadata Move, and Manual Move** work uniformly for **Movies, Series, and Anime**.
- **Import-Time Relocation** (`relocate_on_import`) applies to **Movies** (1 primary file per target, atomic relocation). For **Series/Anime**, a `version_target` owns an entire show folder across many episodes, so single-episode imports will **not** relocate a partially upgraded show mid-season; the UI clearly notes that `relocate_on_import` applies to movie targets only (preventing split-library show folders).

### 3.3 Auto vs. Pinned (`routing_mode`)

Every `version_targets` row has `routing_mode`:
- **`auto`** (default): Eligible for rule evaluation on Add, Import-Time relocation, Tag-change prompts, and Batch Reconcile.
- **`pinned`**: Set automatically whenever a user explicitly overrides a matched rule or chooses **Pin Here** in a conflict prompt. Pinned targets are never relocated by rules unless the user switches them back to `auto`.

### 3.4 Multi-Version Folder Layout & Collision Detection

#### Same-Library Folder Layout Setting (`versions.folder_layout` in `ConfigStore`)
When a title has versions in **different libraries** (e.g., `Movies` vs `4K Movies`), each version naturally lives under its own library root folder. When multiple versions coexist in the **same library**, users can choose their preferred layout in **Settings → Versions & Multi-Library**:

- **`shared_folder`** *(default — Plex, Jellyfin & TRaSH Guides compatible)*: Coexisting versions share the canonical title folder (`Title (Year) {tmdb-...}/`) and are differentiated by filename suffix/tags (`Title (Year) - [4K HDR].mkv`, `Title (Year) - [1080p].mkv`). Required by Jellyfin to auto-group versions into a single library entry and supported natively by Plex.
- **`separate_folders`** *(optional — Plex Editions / isolated folders)*: Each additional version in the same library gets its own folder (e.g., `Title (Year) {edition-Director's Cut}/` or `Title (Year) [4K]/`). Recommended when keeping distinct Plex editions with per-edition trailers/extras or when strict folder isolation is preferred.

> **Mandatory Scanner Invariant (`ScannerService::scan_target`):** When two or more `version_targets` share the same `(root_folder_id, folder_path)`, `scan_target` must exclude any `relative_path` already owned in `media_files` by a sibling target sharing that directory. This prevents cross-target file stealing, double-counted sizes/rollups, and accidental sibling deletion during movie upgrades (`replace_existing = true`) or `delete_target`.

#### Collision Severity Levels

Having multiple targets in the same library is **valid** in Marquee (e.g., `4K HDR` + `4K SDR` in `4K Movies`). Collision detection therefore distinguishes **two severity levels**:

| Collision Level | Condition | Example |
| :--- | :--- | :--- |
| **`none`** | No other target for `media_item_id` exists in `dest_library_id` | Moving *Inception* from `Movies` to `4K Movies` (first 4K copy) |
| **`library_sibling`** *(soft warning)* | Another target exists in `dest_library_id`, **and** labels/editions/filenames are distinct | Adding `4K SDR` alongside `4K HDR` in `4K Movies`; or tagging a `Movies` copy `#kids` when `Kids Movies` already has a copy |
| **`path_or_label_collision`** *(hard warning)* | Another target exists in `dest_library_id` at the same `root_folder_id` + `folder_path` **and** would collide on rendered filename or shares an undifferentiated `"Default"` label | Two `"Default"` targets landing in `/mnt/data/kids-movies/Toy Story (1995)` |

#### Interactive Resolution (UI Modals & Reconcile Drawer)
Whenever `library_sibling` or `path_or_label_collision` is detected, the UI displays the existing sibling target(s) in the destination library (label, resolution/HDR, profile, size) and offers three explicit actions:

1. **Keep Both (Coexist as Versions):** Place/move into the destination library as a sibling version, with inline inputs to set/update **Version Label**, **Edition**, and **Tags** (blocking submission only if the resulting label/filename still collides).
2. **Replace / Overwrite Existing:** Move the source target into the destination library and remove/recycle the selected existing target (respecting recycle bin settings and Read-Only Safe Mode).
3. **Keep Here (Pin / Cancel):** Abort the move and optionally mark the target `routing_mode = 'pinned'`.

#### Unattended Resolution (Background Import-Time Relocation)
Each rule configures `import_conflict_policy`:
- **`warn_keep_current`** *(default, safest)*: Complete the import into the target’s current library without overwriting or creating an unlabeled sibling; record a warning in `activity_history` and surface it on the Hero page.
- **`keep_both_disambiguate`**: Move into the destination library as a sibling target, auto-deriving a disambiguating label (e.g., `2160p DV`, `2160p SDR`, or rule `default_label` + HDR/edition) so `importer.rs` writes a distinct filename. Falls back to `warn_keep_current` if the exact destination file path already exists on disk.
- **`replace_existing`**: Replace the existing sibling target in the destination library (explicit opt-in only, and only when exactly one sibling target exists in that library).

### 3.5 Arr v3 Precedence (`marquee-arr-v3`)

- **Library-scoped endpoints (`/arr/library/{library_id}/api/v3/*`):** Strictly bound to `{library_id}`. Routing rules **never** override an explicit library scope (targets created here default to `routing_mode = 'pinned'` unless configured otherwise).
- **Unified endpoints (`/radarr/api/v3`, `/sonarr/api/v3`, `/api/v3`):**
  - If the caller **omits** `rootFolderPath`, Marquee evaluates Routing Rules to pick the destination library and root folder.
  - If the caller passes an explicit `rootFolderPath` (as Overseerr/Jellyseerr typically do), Marquee honors it by default; a rule overrides an explicit unified `rootFolderPath` **only** if `apply_to_unified_arr = true` (which defaults to `false` to avoid unexpectedly hijacking external root-folder mappings).

---

## 4. Database Schema & Migration (`marquee-db`)

Add a new incremental migration `crates/marquee-db/src/migration/m20261215_000002_library_routing.rs` registered in `Migrator::migrations()`. All types, `CHECK` constraints, and indexes are strictly SQLite + PostgreSQL compatible.

### 4.1 New Tables

1. **`library_routing_rules`**
   - `id BIGINT PK` (auto-increment)
   - `name VARCHAR(128) NOT NULL UNIQUE`
   - `priority INT NOT NULL DEFAULT 50`
   - `enabled BOOLEAN NOT NULL DEFAULT true`
   - `media_type VARCHAR(16) NOT NULL CHECK (media_type IN ('movie', 'series', 'anime'))`
   - `target_library_id BIGINT NOT NULL FK → libraries(id) ON DELETE CASCADE`
   - `target_root_folder_id BIGINT NOT NULL FK → root_folders(id) ON DELETE CASCADE` *(avoids a `CASCADE` + `RESTRICT` diamond when deleting a library; `LibraryService::delete_root_folder` checks `library_routing_rules` explicitly before deleting a standalone root folder and returns a clear `409 Conflict` message)*
   - `default_label VARCHAR(64)` *(optional; e.g., `"4K"`, `"4K HDR"`, `"Kids"`)*
   - `conditions_json TEXT NOT NULL DEFAULT '{}'` *(scalar/value conditions: `resolutions`, `hdr_formats`, `hdr_mode` (`any|hdr_only|sdr_only`), `content_ratings`, `original_languages`, `edition_regex`)*
   - `relocate_on_import BOOLEAN NOT NULL DEFAULT false`
   - `auto_move_on_retag BOOLEAN NOT NULL DEFAULT false`
   - `import_conflict_policy VARCHAR(32) NOT NULL DEFAULT 'warn_keep_current' CHECK (import_conflict_policy IN ('warn_keep_current', 'keep_both_disambiguate', 'replace_existing'))`
   - `apply_to_unified_arr BOOLEAN NOT NULL DEFAULT false`
   - `created_at TIMESTAMPTZ NOT NULL`
   - `updated_at TIMESTAMPTZ NOT NULL`
   - Indexes: `(enabled, media_type, priority, id)`, `(target_library_id)`, `(target_root_folder_id)`

2. **Normalized Reference Join Tables** *(preserves v2 referential integrity — deleting a tag, genre, or profile never leaves orphan IDs in JSON)*
   - `library_routing_rule_tags (rule_id BIGINT FK → library_routing_rules(id) ON DELETE CASCADE, tag_id BIGINT FK → tags(id) ON DELETE CASCADE, PRIMARY KEY (rule_id, tag_id))`, `INDEX (tag_id)`
   - `library_routing_rule_genres (rule_id BIGINT FK → library_routing_rules(id) ON DELETE CASCADE, genre_id BIGINT FK → genres(id) ON DELETE CASCADE, PRIMARY KEY (rule_id, genre_id))`, `INDEX (genre_id)`
   - `library_routing_rule_profiles (rule_id BIGINT FK → library_routing_rules(id) ON DELETE CASCADE, quality_profile_id BIGINT FK → quality_profiles(id) ON DELETE CASCADE, PRIMARY KEY (rule_id, quality_profile_id))`, `INDEX (quality_profile_id)`

### 4.2 Alterations to `version_targets`

- Add `routing_mode VARCHAR(16) NOT NULL DEFAULT 'auto' CHECK (routing_mode IN ('auto', 'pinned'))`
- Add `routed_by_rule_id BIGINT NULL` (FK → `library_routing_rules(id) ON DELETE SET NULL`, `INDEX (routed_by_rule_id)`)
- *Dual-engine note:* SeaORM’s `Table::alter().add_foreign_key(...)` emits `ALTER TABLE ... ADD CONSTRAINT ... FOREIGN KEY`, which is invalid in SQLite. Use inline column-level `ALTER TABLE version_targets ADD COLUMN routed_by_rule_id BIGINT NULL REFERENCES library_routing_rules(id) ON DELETE SET NULL` (valid on both SQLite and PostgreSQL) or backend-branched DDL inside `marquee-db`.

### 4.3 Entities & Tags Usage Count

- Generate/add SeaORM entities under `crates/marquee-db/src/entities/` (`library_routing_rules.rs`, `library_routing_rule_tags.rs`, `library_routing_rule_genres.rs`, `library_routing_rule_profiles.rs`) and update `version_targets.rs`.
- Include `library_routing_rule_tags` in `TagService` usage counts (`GROUP BY tag_id`) so the Tags UI accurately reflects tags referenced by routing rules.

---

## 5. Pure Domain Layer (`marquee-domain`)

### 5.1 Typed IDs & Enums

- `crates/marquee-domain/src/ids.rs`: `define_id!(RoutingRuleId);`
- `crates/marquee-domain/src/enums.rs`:
  - `RoutingMode`: `Auto => "auto"`, `Pinned => "pinned"`
  - `ImportConflictPolicy`: `WarnKeepCurrent => "warn_keep_current"`, `KeepBothDisambiguate => "keep_both_disambiguate"`, `ReplaceExisting => "replace_existing"`
  - `RoutingStage`: `Add => "add"`, `Import => "import"`, `Retag => "retag"`, `Reconcile => "reconcile"`
  - `HdrMatchMode`: `Any => "any"`, `HdrOnly => "hdr_only"`, `SdrOnly => "sdr_only"`

### 5.2 Pure Rule Evaluator (`crates/marquee-domain/src/routing.rs`)

Zero DB/HTTP/Tokio dependencies—fast, deterministic, and reusable across live UI preview, `ImportService`, `Arr v3`, and batch reconcile:

```rust
pub struct RoutingConditions {
    pub tag_ids: Vec<TagId>,
    pub genre_ids: Vec<GenreId>,
    pub quality_profile_ids: Vec<QualityProfileId>,
    pub resolutions: Vec<String>,        // e.g. ["2160p"]
    pub hdr_mode: HdrMatchMode,          // any | hdr_only | sdr_only
    pub hdr_formats: Vec<String>,        // e.g. ["DV", "HDR10"]
    pub content_ratings: Vec<String>,    // e.g. ["G", "PG"]
    pub original_languages: Vec<String>, // e.g. ["ja", "en"]
    pub edition_regex: Option<String>,
}

pub struct RoutingEvalContext<'a> {
    pub stage: RoutingStage,
    pub media_type: MediaType,
    pub tag_ids: &'a [TagId],
    pub genre_ids: &'a [GenreId],
    pub quality_profile_id: Option<QualityProfileId>,
    pub profile_strict_resolutions: &'a [String], // derived via profile_strict_resolutions()
    pub file_resolution: Option<&'a str>,         // set on Import / Reconcile (when file exists)
    pub file_hdr_format: Option<&'a str>,         // set on Import / Reconcile (when file exists)
    pub content_rating: Option<&'a str>,
    pub original_language: Option<&'a str>,
    pub edition: Option<&'a str>,
}
```

Key pure functions:
- `profile_strict_resolutions(profile: &QualityProfile) -> Vec<String>` — inspects allowed `QualityTierConfig` items in `profile.qualities` (used by both simple-mode and advanced-mode profiles) and extracts canonical resolution tokens (`2160p`, `1080p`, `720p`, `SD`; `Telesync` and `CAM` map to `SD`, and unknown tiers prevent a strict match). Returns empty if the profile has no allowed tiers.
- `evaluate_routing_rules(rules: &[RoutingRuleSpec], ctx: &RoutingEvalContext) -> RoutingEvaluationResult` — returns the winning rule (if any) **plus** per-rule trace reasons (`matched`, `skipped_disabled`, `failed_conditions: Vec<&'static str>`) so the Settings **Live Simulator** can explain *why* each rule matched or didn’t. Any `edition_regex` is compiled with `regex::RegexBuilder::new(&pat).size_limit(...)` to guard against regex DoS.
- `assess_target_collision(...) -> CollisionAssessment` — classifies `None | LibrarySibling | PathOrLabelCollision` and suggests a disambiguated label/folder based on the configured `VersionFolderLayout` (`shared_folder` vs `separate_folders`).

---

## 6. Core Services & Async Workflows (`marquee-core`)

### 6.1 `RoutingService` (`crates/marquee-core/src/routing.rs`)

Owned by `AppRuntime` (no global caches):
- **CRUD & Ordering:** `list_rules(ReadDb)`, `get_rule(ReadDb)`, `create_rule`, `update_rule`, `delete_rule`, `reorder_rules(Vec<RoutingRuleId>)`.
  - Validates that `target_root_folder_id` belongs to `target_library_id`, `target_library.media_type == rule.media_type`, `edition_regex` compiles cleanly (bounded length), and referenced tags/genres/profiles exist.
  - Also validates at least one condition is configured so a rule cannot silently act as an accidental catch-all unless explicitly intended (or clearly warns if empty).
- **Read-Only Evaluation (`ReadDb`):**
  - `evaluate_for_context(EvaluateRoutingInput) -> EvaluateRoutingOutput` — resolves profile strict resolutions, evaluates all enabled rules, runs `assess_target_collision` if `media_item_id` is supplied, and returns the winning destination + rule trace + existing sibling targets.
  - `preview_reconcile(ReconcilePreviewFilter) -> Vec<ReconcileItemPreview>` — loads all `routing_mode = 'auto'` targets (optionally filtered by library/media_type), evaluates rules, filters to targets whose matched `(library_id, root_folder_id)` differs from current, and annotates each row with collision status and file size.

### 6.2 Cross-Library Target Relocation (`TargetService::move_target` + `JOB_TARGET_MOVE`)

New service method + `JobHandler` registered on `JobEngine` (`queue_class = QueueClass::DiskIo`):

- **Input:** `MoveTargetRequest { version_target_id, dest_library_id, dest_root_folder_id, dest_folder_path: Option<String>, new_label: Option<String>, new_edition: Option<Option<String>>, new_tag_ids: Option<Vec<TagId>>, routing_mode: RoutingMode, routed_by_rule_id: Option<RoutingRuleId>, collision_action: MoveCollisionAction (Fail | KeepBoth | ReplaceExisting { replace_target_id }), move_files: bool }`
- **Execution Steps (strictly following v2 safety invariants):**
  1. **Pre-flight (ReadDb):** Check `read_only_mode`, verify destination library matches `media_item.media_type`, verify `dest_root_folder_id` belongs to `dest_library_id`, validate `ensure_within_root`, check for active conflicting jobs/downloads on the target, re-check collisions, and check `check_minimum_free_space` if moving across filesystems.
  2. **Filesystem Transfer (`spawn_blocking`, outside any DB transaction):**
     - Handle both directory-based targets and standalone-file movie targets (`resolve_target_base_dir` / `is_standalone_file`, updating `folder_path` when needed).
     - If `move_files == true` and target has files on disk: move owned files (and sidecars) from old target dir to new target dir using `atomic_transfer_file` (fast `rename` on same filesystem; staged copy + atomic replace + cleanup on cross-filesystem), recording transfer records so partial failures/cancellations can roll back cleanly.
     - Respect `versions.folder_layout` (`shared_folder` vs `separate_folders`) when `collision_action == KeepBoth`, rendering disambiguated filenames or a versioned subfolder so no file in the destination folder is overwritten.
  3. **Atomic DB Commit (`write_tx`):**
     - Update `version_targets.(library_id, root_folder_id, folder_path, label, edition, routing_mode, routed_by_rule_id, updated_at)` and `version_target_tags` if changed.
     - Update `media_files.relative_path` if filenames were disambiguated; delete replaced target if `ReplaceExisting`.
     - Run `recompute_target_rollups`.
     - Insert `activity_history` row (`event_type = 'relocated'`, `details_json` recording old/new library & path).
     - Enqueue **two** `outbox_events` (`OUTBOX_TOPIC_MEDIA_SERVER_REFRESH`) with distinct `dedup_key`s: `old_abs_dir` (`"event": "delete"`) and `new_abs_dir` (`"event": "import"`).
     - If `write_tx` fails, roll back transferred files on disk (matching `importer.rs`).
  4. **Post-Commit Cleanup (`spawn_blocking`, only after `write_tx` succeeds):**
     - If `collision_action == ReplaceExisting`: move replaced target’s files to recycle bin (or delete if recycle bin unset).
     - Prune empty old directories up to the old root folder (`prune_empty_dirs_up_to`).
  5. **Event Bus:** Publish `DomainEvent::MediaUpdated` so open UI clients refresh immediately via SSE.

### 6.3 `ImportService::import_file` Integration (Import-Time Relocation)

Inserted in [crates/marquee-core/src/importer.rs](../crates/marquee-core/src/importer.rs#L321) immediately after `extract_file_metadata(...)` and **before** `prep_and_transfer`:

1. Check eligibility: `ctx.target.routing_mode == "auto"` && `ctx.media_item.media_type == "movie"`.
2. Call `routing.evaluate_for_import(...)` using the probed/parsed `meta.resolution`, `meta.hdr_format`, target tags, item genres/rating/language, and `ctx.target.edition`.
3. If a rule matches with `relocate_on_import == true` AND `(rule.target_library_id, rule.target_root_folder_id) != (ctx.target.library_id, ctx.target.root_folder_id)`:
   - Assess collisions against sibling targets in `rule.target_library_id`.
   - Apply `rule.import_conflict_policy`:
     - `WarnKeepCurrent` (on collision): keep current target destination and attach a warning note to `activity_history.details_json`.
     - `KeepBothDisambiguate`: set effective destination root folder to `rule.target_root_folder`, compute disambiguated label/edition if needed, and proceed.
     - `ReplaceExisting` (if single sibling target): mark sibling target for recycle/removal post-transfer.
   - **Single-hop transfer:** Transfer `req.source_path` directly into the **new** destination root folder, recycle superseded files from the **old** root folder (and prune empty old folder), update `version_targets.(library_id, root_folder_id, routed_by_rule_id)` inside the import commit transaction, and enqueue outbox refreshes for both old and new paths.

### 6.4 Tag-Change Evaluation Hook (`TargetService::update_target`)

When `update_target` modifies `tag_ids`, `quality_profile_id`, or `edition` on an `auto` target:
- After committing the target update, run read-only rule evaluation.
- Return optional `routing_suggestion` in the response DTO (non-breaking additive field) when a rule now recommends a different library/root folder.
- If the matched rule has `auto_move_on_retag == true`, `read_only_mode == false`, and collision level is `none`, enqueue `JOB_TARGET_MOVE` automatically and return its `job_id` in the suggestion payload.

### 6.5 Batch Reconcile Job (`JOB_ROUTING_RECONCILE_APPLY`)

- `queue_class = QueueClass::DiskIo`, deduplicated (`dedup_key = "routing_reconcile"`).
- Iterates over approved reconcile entries, honoring `CancellationToken` between items, updating `progress_current / progress_total / progress_message`, delegating each item to `TargetService::move_target`, and returning a structured `ReconcileApplyReport` (`moved`, `replaced`, `skipped`, `errors`).

### 6.6 Config Backup & Restore

`SystemService`'s `BackupSnapshot` currently backs up `ConfigStore` settings rows (`versions.folder_layout` is therefore included automatically). Exporting/importing `library_routing_rules` as a backward-compatible `#[serde(default)]` snapshot field is optional and resolves against *already-present* libraries/root folders/tags/profiles by name/path on restore (skipping unresolved rules with a warning rather than failing restore).

---

## 7. REST API Contract (`/api/v1/*`, `marquee-server`)

New router module `crates/marquee-server/src/routes/routing.rs`, 100% `utoipa`-annotated, mounted under `/api/v1/routing`:

| Method & Path | Permission | DB Pool | Purpose |
| :--- | :--- | :--- | :--- |
| `GET /api/v1/routing/settings` | `library.view` | `ReadDb` | Read Versions & Multi-Library preferences (`folder_layout`: `shared_folder` \| `separate_folders`, `default_label_from_library`) |
| `PUT /api/v1/routing/settings` | `system.settings` | `write_tx` | Update Versions & Multi-Library preferences in `ConfigStore` |
| `GET /api/v1/routing/rules` | `library.view` | `ReadDb` | List all routing rules ordered by `(priority, id)` |
| `POST /api/v1/routing/rules` | `system.settings` | `write_tx` | Create a routing rule |
| `PATCH /api/v1/routing/rules/{id}` | `system.settings` | `write_tx` | Update a routing rule |
| `DELETE /api/v1/routing/rules/{id}` | `system.settings` | `write_tx` | Delete a routing rule (`routed_by_rule_id` sets NULL) |
| `PUT /api/v1/routing/rules/reorder` | `system.settings` | `write_tx` | Atomically update rule priorities from ordered ID array |
| `POST /api/v1/routing/evaluate` | `library.view` | `ReadDb` | Pure simulation for Add modal, Version modal, and Live Simulator (returns matched rule, trace, destination, and sibling collision info) |
| `GET /api/v1/routing/reconcile/preview` | `library.manage` | `ReadDb` | Dry-run diff of all `auto` targets that don’t match current rules |
| `POST /api/v1/routing/reconcile/apply` | `library.manage` (+ `library.delete` if any item uses `ReplaceExisting`) | `write_tx` | Enqueue `routing_reconcile_apply` (`202 Accepted` `{ job_id }`) |
| `POST /api/v1/targets/{id}/move` | `library.manage` (+ `library.delete` if `ReplaceExisting`) | `write_tx` | Enqueue `target_move` (`202 Accepted` `{ job_id }`) for a single target (supports `KeepBoth` / `ReplaceExisting` / `move_files`) |

Additive response fields on existing endpoints:
- `VersionTargetSummaryResponse`: add `routing_mode: RoutingMode`, `routed_by_rule_id: Option<RoutingRuleId>`.
- `PATCH /api/v1/targets/{id}` response: include optional `routing_suggestion` when a rule now recommends a different library.

After backend routes are added:
1. Regenerate `ui/src/api/schema.d.ts` via `npm --prefix ui run api:gen`.
2. Add typed client module `ui/src/api/routing.ts` and extend `ui/src/api/targets.ts`.

---

## 8. Frontend UX & Component Design (`ui/src/`)

### 8.1 New Settings Page: `Settings → Versions & Multi-Library`

- **Navigation:** Add `versions` item (**Versions & Multi-Library**) under `media-libraries` in [ui/src/lib/navigation.ts](../ui/src/lib/navigation.ts#L88-L120) (`/settings/versions`, right after `Libraries`), add route in `ui/src/router/`, and add i18n keys to `ui/src/i18n/locales/en.json`.
- **View:** `ui/src/views/settings/VersionsSettingsView.vue` with a compact **Version Storage & Defaults** header card plus three focused tabs:
  - **Version Storage & Defaults Card:**
    - **Same-Library Multi-Version Folder Layout:** Segmented/radio selector between **Shared folder per title** *(Default — Plex, Jellyfin & TRaSH compatible; disambiguated filenames in one folder)* and **Separate folder per version** *(Plex Editions / isolated folders per version)*, with a live path example preview.
    - **Default Version Label:** Toggle to use the owning Library name (e.g., `4K Movies`, `Kids Movies`) instead of `"Default"` for multi-library titles when a rule has no custom label.
  1. **Routing Rules (Priority-Ordered):**
     - Clear numbered priority badges, condition summary chips (`2160p`, `#kids`, `Family`, `G/PG`), destination arrow (`→ 4K Movies · /mnt/data/4kmovies`), behavior pills (`Relocate on Import`, `Conflict: Warn`), enable toggle, and touch-friendly **Move Up / Move Down** buttons (no hover-only controls).
     - `RoutingRuleFormModal.vue`: clean condition builder (Resolution chips, HDR mode/chips, Quality Profiles, Tags, Genres, Content Ratings, Language, Edition regex) + Destination Library & Root Folder + Default Label + Import Relocation & Conflict Policy toggles.
  2. **Live Rule Simulator:**
     - Pick an existing catalog title **or** enter ad-hoc inputs (Media Type, Quality Profile, Resolution, HDR, Tags, Genres, Rating).
     - Calls `POST /api/v1/routing/evaluate` and displays the winning rule, resolved path, sibling collision warning (if testing an existing item), and a rule-by-rule match/skip trace.
  3. **Reconcile Preview Drawer / Tab:**
     - Lists every non-pinned target whose current library differs from its matched rule.
     - Shows `Current Path → New Path`, file size, collision badge, and per-row resolution selector (`Keep Both + edit label`, `Replace Existing`, `Skip / Pin`).
     - Batch **Apply Selected** queues the async job and surfaces progress via `useJobsStore` + SSE.

### 8.2 Multi-Library Upgrades to Existing Media & Library Views

These changes make multi-library versions coherent across the rest of the app:

1. **`SignalChainCard.vue` & `VersionTargetStrip.vue`** ([VersionTargetStrip.vue](../ui/src/components/media/VersionTargetStrip.vue#L315-L530)):
   - Show a **Library badge** (e.g., `4K Movies`, `Kids Movies`) and compact root/folder path on every version card, plus an **Auto / Pinned** indicator.
   - In the **Add Version Target** modal, place **Quality Profile**, **Tags**, and **Edition** *above* **Library & Root Folder**, calling `POST /api/v1/routing/evaluate` live so the destination auto-fills with a `Matched rule: …` indicator. Manual changes flip `routing_mode` to `pinned`.
   - If the destination library already has a sibling target, render the inline **Collision Panel** (`Keep Both + customize label/edition/tags`, `Replace Existing`, or `Cancel`).
   - Add a **Move to Library…** button in the active target control strip opening `MoveTargetModal.vue` (reusing the same collision panel).

2. **`AddMediaModal.vue`** ([AddMediaModal.vue](../ui/src/components/media/AddMediaModal.vue#L395-L527)):
   - **One-Click Multi-Library Add:** When multiple libraries exist for the selected media type (e.g., `Movies`, `4K Movies`, `Kids Movies`), allow checking **one or more destination libraries** so a user can add e.g. `Movies (1080p)` + `4K Movies (2160p)` in a single submit (each library using its default root folder & quality profile, or overridden per row).
   - When a candidate is selected (or Profile / Tags change), evaluate routing rules live to auto-select the recommended Library + Root Folder + Version Label (with clear rule badge and manual override).
   - If `hit.local_media_item_id` already exists in the catalog, display which libraries already contain it (e.g., `Already in: Kids Movies`) so adding a second library version from Search/Discover is crystal clear.

3. **`LibraryView.vue`** ([LibraryView.vue](../ui/src/views/library/LibraryView.vue#L124-L130)):
   - Pass `?target=${card.version_target_id}` when navigating to `/media/${card.media_item_id}` so clicking *Toy Story* from `Kids Movies` opens the Hero page with the `Kids Movies` target active and `← Kids Movies` in the back-link.
   - When viewing **All Libraries** (`libraryId == null`), show the owning library name chip on poster plates so multi-library entries are immediately distinguishable.

4. **`MediaDetailView.vue` & `MediaHero.vue`** ([MediaDetailView.vue](../ui/src/views/media/MediaDetailView.vue#L379-L430)):
   - Make the Hero **Delete** modal multi-library-aware: when `targets.length > 1`, list every library copy and let the user choose **"Remove from [Active Library] only"** vs **"Delete title from all libraries"**.
   - Display a non-blocking action banner whenever a tag/profile edit triggers a `routing_suggestion` (*"Matches rule 'Kids Movies' → Move now / Dismiss & Pin"*).
   - Clearly indicate active-target scope on Hero search actions when multiple targets exist.

---

## 9. Phased Implementation Plan (With Review Checkpoints)

Each phase is self-contained, stops for review before proceeding to the next phase, and keeps both SQLite and PostgreSQL CI green:

### Phase 1 — Multi-Library Hero, Navigation Polish & One-Click Multi-Library Add (No Schema Changes)
- Show Library badge + folder path on `SignalChainCard` / `VersionTargetStrip`.
- Pass `?target=` from `LibraryView` to `MediaDetailView`; badge library names in All Libraries view.
- Upgrade Hero Delete modal to support **Remove active library copy** vs **Delete from all libraries**.
- Add **One-Click Multi-Library Add** to `AddMediaModal.vue` (select one or more libraries of the same media type to create coexisting `version_targets` in one submit, plus `Already in: …` library badges).
- **Checkpoint:** Review UX, test frontend (`i18n:check`, `typecheck`, `test`, `build`), verify at `390px` & `768px`.

### Phase 2 — Domain Engine, Scanner Safeguard & Database Schema (`marquee-domain` + `marquee-db` + `scanner.rs`)
- Add `RoutingRuleId`, `RoutingMode`, `ImportConflictPolicy`, `RoutingStage`, `HdrMatchMode`, `VersionFolderLayout` (`shared_folder` | `separate_folders`).
- Implement pure `marquee-domain::routing` evaluator, `profile_strict_resolutions`, and collision classifier with exhaustive unit tests (including `RegexBuilder::size_limit`).
- Add sibling-file ownership filtering to `ScannerService::scan_target` so `shared_folder` coexisting targets never claim each other’s files.
- Add `m20261215_000002_library_routing` migration (inline `REFERENCES` DDL for SQLite + Postgres, `ON DELETE CASCADE` on `target_root_folder_id`) + SeaORM entities + `TagService` usage count update + `LibraryService::delete_root_folder` routing-rule check; test on both SQLite and PostgreSQL.
- **Checkpoint:** Review schema, domain tests, and scanner multi-version test cases.

### Phase 3 — Core Routing, Move Job & Import Relocation (`marquee-core` + `marquee-arr-v3`)
- Implement `RoutingService` (CRUD, reorder, read-only evaluate, reconcile preview, `ConfigStore` settings for `versions.folder_layout` & default label) on `AppRuntime`.
- Implement `TargetService::move_target`, `JOB_TARGET_MOVE`, and `JOB_ROUTING_RECONCILE_APPLY` with safe cross-FS transfer, post-commit recycle bin cleanup, standalone-file support, active-job guards, and dual-path outbox media-server refresh (`delete` on old path, `import` on new path).
- Integrate import-time movie relocation into `ImportService::import_file` + tag-change suggestions into `TargetService::update_target`.
- Wire unified Arr v3 rule fallback in `marquee-arr-v3` (honoring explicit `rootFolderPath` unless `apply_to_unified_arr = true`).
- Add integration tests covering Add-time, Import-time upgrade relocation, collision policies (`warn`, `keep_both`, `replace`), and cross-library moves on SQLite & PostgreSQL.
- **Checkpoint:** Review core services, edge cases, and full `cargo test` + `cargo clippy`.

### Phase 4 — REST API & Typed Frontend Contract (`marquee-server` + `ui/src/api`)
- Implement `/api/v1/routing/*` (including `GET/PUT /api/v1/routing/settings`) and `POST /api/v1/targets/{id}/move` with full `utoipa` schemas and RBAC checks (including `library.delete` enforcement for `ReplaceExisting`).
- Regenerate `ui/src/api/schema.d.ts` and add `ui/src/api/routing.ts`.
- **Checkpoint:** Review OpenAPI diff, RBAC tests, and route integration tests.

### Phase 5 — `Settings → Versions & Multi-Library` UI, Live Simulator & Reconcile UX (`ui/src/`)
- Build `Settings → Versions & Multi-Library` (`VersionsSettingsView.vue`, folder layout selector with live path preview, `RoutingRuleFormModal.vue`, Live Simulator, Reconcile Drawer).
- Wire live rule evaluation + collision modal into `VersionTargetStrip.vue`, `AddMediaModal.vue`, and `MoveTargetModal.vue`.
- Verify full suite: `cargo test` (SQLite + Postgres), `cargo clippy --all-targets -- -D warnings`, `npm --prefix ui run i18n:check`, `typecheck`, `test`, `build`, and responsive checks at `390px` & `768px`.

---

## 10. Confirmed Decisions

1. **Same-Library Multi-Version Folder Layout:** Default to **`shared_folder`** (auto-groups versions in both Jellyfin and Plex, matches TRaSH Guides), with a user-configurable toggle to **`separate_folders`** (ideal for Plex Editions with per-edition extras or strict folder isolation) in `Settings → Versions & Multi-Library`.
2. **Tag-Change Default Behavior:** **Prompt in UI** by default (`auto_move_on_retag = false`), with an optional per-rule opt-in for automatic background moves.
3. **Import-Time Relocation Scope:** **Movies only** for v1 (keeping Series/Anime routing at Add-Time, Tag-Move, and Manual/Batch Move so episodes never split across libraries mid-season).
4. **Settings Placement:** Dedicated **`Settings → Versions & Multi-Library`** page (`/settings/versions`) under `Media & Libraries`.
5. **Default Version Labels:** Default to the owning **Library name** (e.g., `4K Movies`, `Kids Movies`) instead of `"Default"` for multi-library titles when a rule doesn’t set `default_label`.
6. **One-Click Multi-Library Add:** Included in `AddMediaModal` (Phase 1) so users can add a title to multiple libraries (e.g., `Movies` + `4K Movies`) in one submit.
