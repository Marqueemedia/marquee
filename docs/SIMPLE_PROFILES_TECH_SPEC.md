# Simple Quality Profiles 2.0 — Developer Technical Specification

> **Status:** Approved Design (Decisions Locked In — Ready for v2.0 GA Implementation)  
> **Plain-language overview:** See [SIMPLE_PROFILES_OVERVIEW.md](./SIMPLE_PROFILES_OVERVIEW.md).  
> **Architectural baseline:** Grounded in [AGENTS.md](../AGENTS.md), [V2_DESIGN.md](./V2_DESIGN.md), and [CODEBASE_MAP.md](./CODEBASE_MAP.md).

---

## 1. Goals & Non-Goals

### Goals
1. **TRaSH / Dictionarry / SeaDex outcomes via smart defaults:** Deliver high-accuracy release selection, junk/tint protection, streaming-master tie-breaking, and predictable upgrade lifecycles through plain-English intent controls — zero Custom Format score math required.
2. **100% per-profile isolation in Simple Mode:** Eliminate surprise mutations to global `quality_definitions` and global bad-group feed URLs from inside the per-profile Simple editor.
3. **First-class archetype support across Movies, Anime Movies, Weekly TV, Daily Shows, Anime Series, Foreign Media, and Kids/Family:**
   - Dedicated size curves (`movie`, `tv_weekly`, `tv_daily`, `anime`) in [simple_catalog.json](file:///home/kevin/projects/marquee-v2/crates/marquee-domain/data/simple_catalog.json).
   - Equal-rank Fast-HD grab-once lifecycle + library-level `default_daily_quality_profile_id` auto-assignment for `SeriesType::Daily`.
   - 4 Anime Series presets (including `dub_only`), unified `+3000 / +1500` SeaDex bonuses, and automatic SeaDex + anime-safe rules for mapped **Anime Movies** (`media_type = "movie"`).
   - 50+ Household Primary Languages + Foreign Audio Policy (accepting `{primary, item.original_language, Multi/Dual}` while blocking unrelated 3rd-language dubs).
4. **Seamless v2.0-rc.* upgrade safety & 1:1 `Clone to Advanced` graduation:** Deserialize all existing `v2.0.0-rc.1..rc.30` `simple_config_json` payloads losslessly, preserve existing user profiles on upgrade, and translate 100% of Simple Profiles 2.0 rules into standard Custom Formats on `Clone to Advanced`.

### Non-Goals
- Replacing Advanced Mode, Custom Formats, or `Community Sync` (TRaSH Guides, Dictionarry, Profilarr, Recyclarr `/api/v3/*` push remain first-class citizens for power users).
- Mutating or deleting existing `quality_profiles` rows on `v2.0.0-rc.*` instances during upgrade.

---

## 2. Current Gaps Addressed in Codebase

| Area | Current v2.0-rc.30 Behavior | v2.0 GA Simple Profiles 2.0 Fix |
| :--- | :--- | :--- |
| **Size Strategy Scope** | Step 1 in `SimpleModeEditor.vue` calls `POST /quality/definitions/preset`, overwriting global `quality_definitions` across all profiles. | Add per-profile `SimpleProfileConfig.size_strategy` (`trash`, `balanced`, `compact`, `relaxed`, `inherit`) resolved in domain/core/rollups without touching global `quality_definitions`. |
| **TV/Anime `CUSTOM` Bug** | `preset_size_limits_for_media_type` scales TV/Anime in Rust (`0.6`/`0.75`/`0.85`), while `presets.ts` compares against unscaled Movie tiers in `simple_catalog.json`. | Move explicit calibrated curves (`movie`, `tv_weekly`, `tv_daily`, `anime`) into `simple_catalog.json` as the single source of truth for Rust and UI. |
| **Remux Bundling** | `1080p_bluray` (and TV `4k_bluray`) group `Remux-*` with `Bluray-*`; `insert_seeded_profile_tx` force-enables every sibling sharing an allowed group. | Keep `Remux-1080p` / TV `Remux-2160p` `allowed = false` by default unless `include_remux` / Collector / Archival is chosen; stop force-enabling unchecked group siblings on seed/save. |
| **Same-Stage Cutoff Lock-In** | `effective_cutoff_format_score` returns `0` for non-SeaDex/non-Dual-Audio Simple profiles, blocking `WEBRip 2.0 SDR → WEB-DL DV Atmos` upgrades. | Add `preference_upgrade_mode` (`major_improvements` vs. `tiebreak_only`) computing a bounded major-feature target cutoff and minimum step increment (`>= 100`). |
| **Compact vs. Bad Groups** | `FALLBACK_BAD_GROUPS` and TRaSH `LQ` block `Tigole`/`QxR`, `PSA`, `MeGusta`, `SYNCOPY` even on `Compact`/`H.265` and `Daily` profiles (including the simulator's own 720p HDTV sample). | Partition `COMPACT_SAFE_ENCODER_GROUPS`; auto-exempt them when `size_strategy == "compact"`, `codec == "h265"`, or `archetype == "tv_daily"` unless listed in `avoid_groups`. |
| **Anime Movies & SeaDex Drift** | `resolve_seadex_entry_for_item` returns `None` when `item.media_type != "anime"` (making its `tmdb_movie` query dead code); `AutomationSettings` uses `2000/1000` while Simulator/UI uses `3000/1500`. | Allow `MediaType::Movie` in `resolve_seadex_entry_for_item` via `anilist` / `anime_id_mappings`, set `ScoreContext.is_anime_content`, and unify SeaDex defaults at `3000 / 1500`. |
| **Language & Foreign Shows** | Hardcoded `english_prefer \| english_only \| original \| any`. `english_only` blocks Korean *Squid Game* WEB-DLs; `original` fails to block French dubs of *Dune*. | Replace with `primary_language` (50+ canonical languages) + `foreign_audio_policy` (`original_with_subs`, `prefer_dub`, `require_primary`, `any`). |
| **Daily Shows Routing** | `detect_daily_series` sets `SeriesType::Daily`, but TV libraries have only one `default_quality_profile_id` (Weekly TV). | Add nullable `libraries.default_daily_quality_profile_id` (`ON DELETE SET NULL`), auto-switch in `AddMediaModal`, and honor on Daily requests & list imports. |
| **`Clone to Advanced` Drift** | `simple_clone.rs` omits `WEB-DL` tie-breaker, `subbed_fast`/`archival_bd` CFs, post-title junk tokens, and stereo guard on `DDP 2.0`. | Upgrade `build_simple_translation_specs` to 1:1 behavioral parity across all Simple Profiles 2.0 rules and stamped tier size limits. |

---

## 3. Domain Model & `SimpleProfileConfig` v2 Schema (`marquee-domain`)

### 3.1 `SimpleProfileConfig` Struct & Serde Backward Compatibility

Stored in `quality_profiles.simple_config_json` (no changes required to `quality_profiles` columns). All new fields carry `#[serde(default)]`, and a custom `Deserialize` normalizer upgrades legacy `v2.0.0-rc.1..rc.30` payloads transparently:

```rust
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct SimpleProfileConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,

    /// `"movie"` | `"anime_movie"` | `"tv_weekly"` | `"tv_daily"` | `"anime_series"` | `"kids_family"`
    #[serde(default = "default_archetype")]
    pub archetype: String,

    /// `"trash"` | `"balanced"` | `"compact"` | `"relaxed"` | `"inherit"`
    /// Legacy profiles without `size_strategy` deserialize as `"inherit"` so existing DB behavior never shifts unexpectedly.
    #[serde(default = "default_size_strategy_compat")]
    pub size_strategy: String,

    /// Explicit opt-in for lossless `Remux-1080p` / `Remux-2160p` tiers on non-Collector profiles.
    #[serde(default)]
    pub include_remux: bool,

    /// `"major_improvements"` | `"tiebreak_only"`
    #[serde(default = "default_preference_upgrade_mode")]
    pub preference_upgrade_mode: String,

    /// `"smart"` | `"any"` | `"h264"` | `"h265"` | `"h264_only"`
    #[serde(default = "default_codec")]
    pub codec: String,

    /// `"prefer_dv_hdr10_fallback"` | `"prefer_any_hdr"` | `"neutral"` | `"sdr_only"`
    #[serde(default = "default_hdr_mode")]
    pub hdr_mode: String,

    /// Independent AV1 playback compatibility guard (`true` blocks AV1).
    #[serde(default = "default_true")]
    pub block_av1: bool,

    /// `"any"` | `"streaming_surround"` | `"home_theater_lossless"` | `"stereo_safe"`
    #[serde(default = "default_audio_mode")]
    pub audio_mode: String,

    /// Canonical Marquee language name (`"English"`, `"French"`, `"Spanish (Latino)"`, etc.).
    #[serde(default = "default_primary_language")]
    pub primary_language: String,

    /// `"original_with_subs"` | `"prefer_dub"` | `"require_primary"` | `"any"`
    #[serde(default = "default_foreign_audio_policy")]
    pub foreign_audio_policy: String,

    /// Movie cut preference: `"any"` | `"prefer_special"` | `"prefer_theatrical"`
    #[serde(default = "default_any_str")]
    pub edition_preference: String,

    #[serde(default = "default_true")]
    pub block_junk: bool,
    #[serde(default = "default_true")]
    pub block_known_bad_groups: bool,
    #[serde(default)]
    pub avoid_groups: Vec<String>,
    #[serde(default)]
    pub prefer_groups: Vec<String>,

    /// `"subbed_fast"` | `"dual_audio"` | `"dub_only"` | `"archival_bd"`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anime_preset: Option<String>,
    #[serde(default)]
    pub prefer_seadex: bool,
}
```

#### Legacy v2.0-rc.* JSON Upgrade Mapping (On Deserialize)

| Legacy RC Field Combination | Upgraded v2.0 GA Fields |
| :--- | :--- |
| `size_strategy` absent | `size_strategy = "inherit"` (preserves exact existing global `quality_definitions` behavior for upgraded RC profiles; newly created profiles use preset's explicit strategy) |
| `prefer_hdr: true, avoid_incompatible: true` | `hdr_mode = "prefer_dv_hdr10_fallback"`, `block_av1 = true` |
| `prefer_hdr: true, avoid_incompatible: false` | `hdr_mode = "prefer_any_hdr"`, `block_av1 = false` |
| `prefer_hdr: false, avoid_incompatible: true` | `hdr_mode = "neutral"`, `block_av1 = true` |
| `prefer_hdr: false, avoid_incompatible: false` | `hdr_mode = "neutral"`, `block_av1 = false` |
| `prefer_surround: true` / `false` | `audio_mode = "streaming_surround"` / `"any"` |
| `language: "english_prefer"` | `primary_language = "English"`, `foreign_audio_policy = "prefer_dub"` |
| `language: "english_only"` | `primary_language = "English"`, `foreign_audio_policy = "require_primary"` |
| `language: "original"` | `primary_language = "English"`, `foreign_audio_policy = "original_with_subs"` |
| `language: "any"` | `primary_language = "English"`, `foreign_audio_policy = "any"` |
| `preference_upgrade_mode` absent | `"tiebreak_only"` when legacy payload has no `preference_upgrade_mode` (or `"major_improvements"` on new v2 presets) |

### 3.2 Embedded `simple_catalog.json` v2 Extensions

Bump `"version": 2` in [simple_catalog.json](file:///home/kevin/projects/marquee-v2/crates/marquee-domain/data/simple_catalog.json):

1. **Archetype-Scoped Size Curves (`size_strategies`):**
   - Each strategy (`trash`, `balanced`, `compact`, `relaxed`) provides scoped tier limits under `tiers_by_scope`:
     - `movie` (120m basis; high Blu-ray/Remux ceilings)
     - `tv_weekly` (45m basis; Sonarr-calibrated `0.6×` disc / `0.75×` WEB / `0.85×` HDTV curves, including `HDTV-2160p`)
     - `tv_daily` (45m fallback basis; lower floors `4–8 MB/min` and compact-friendly ceilings so 20m–90m daily broadcasts never false-reject)
     - `anime` (24m basis; lowered floors `3.5–6 MB/min` for flat-shaded 2D 10-bit HEVC + wide Blu-ray ceilings `150–260 MB/min` for 10-bit FLAC encodes)
   - Keep top-level `tiers` populated as an alias of `tiers_by_scope.movie` so existing callers remain backward-compatible.
2. **Stage Group Refinements (`movie_stages`, `tv_stages`, `daily_tv_stages`):**
   - **`movie_stages`:** `1080p_bluray` contains `["Bluray-1080p", "Remux-1080p"]` with `default_allowed_tiers: ["Bluray-1080p"]` so `Remux-1080p` is **unchecked by default** unless `include_remux == true` or preset is `movie_collector`.
   - **`tv_stages`:** `1080p_bluray` and `4k_bluray` mark `Remux-1080p` / `Remux-2160p` unchecked by default unless `include_remux == true` or `archival_bd`.
   - **`daily_tv_stages` (or `tv_daily` stage group override):** Groups the **exact contiguous `CANONICAL_QUALITIES` slice (`7..=13`)** `["WEBDL-1080p", "WEBRip-1080p", "Bluray-720p", "WEBDL-720p", "WEBRip-720p", "HDTV-1080p", "HDTV-720p"]` into one equal-rank `"Fast HD"` group (`canonical: "WEBDL-1080p"`). Including `Bluray-720p` (index 9) guarantees contiguous adjacency for `validate_contiguous_groups` ([validation/profiles.rs](file:///home/kevin/projects/marquee-v2/crates/marquee-core/src/quality/validation/profiles.rs#L178)) and Arr v3 quality-group coalescing ([marquee-arr-v3/src/quality/profiles.rs](file:///home/kevin/projects/marquee-v2/crates/marquee-arr-v3/src/quality/profiles.rs#L59)).
   - **Archetype-Aware Stage Repair & Remux Guard:** Replace `simple_stage_group_for_tier(media_type, tier)` with `simple_stage_group_for_profile(media_type, simple_cfg: Option<&SimpleProfileConfig>, tier)` across `apply_simple_stage_groups`, `validate_profile_input` (normalizing `simple_config` *before* assigning groups), `insert_seeded_profile_tx`, `backfill_simple_profile_groups_tx`, and `repair_simple_profile_stage_groups_tx` so server restarts never overwrite `tv_daily` `"Fast HD"` groups and never force-enable `Remux-1080p` / `Remux-2160p` when `include_remux == false`.
   - **Target-Level `preferred_language` Override (`effective_profile_for_target_language`):** Update [simple/mod.rs](file:///home/kevin/projects/marquee-v2/crates/marquee-domain/src/quality/simple/mod.rs#L112-L147) so per-target `preferred_language` overrides map onto `sc.primary_language = normalize_language(lang)` and set `sc.foreign_audio_policy = "prefer_dub"` (unless already `"require_primary"`), keeping all 6 pipelines (`rollups`, `target_search`, `search/evaluate`, `delayed/execute`, `target_scan`, `importer/organize`) consistent.
3. **Curated Compact/Fast-TV Safe Encoder List (`compact_safe_groups`):**
   - `["Tigole", "QxR", "PSA", "MeGusta", "GalaxyRG", "GalaxyTV", "mSD", "SYNCOPY", "RARBG", "VXT", "ION10", "RMTeam", "Pahe"]`
   - Exempted from `community_bad_groups` *only* when `(cfg.size_strategy == "compact" || cfg.codec == "h265" || cfg.archetype == "tv_daily")` **and** the group is not in `cfg.avoid_groups`.
4. **Starter Presets & Quick-Fill Templates:**
   - **Movies:** `movie_1080p` (*Movies — 1080p*), `movie_4k_living` (*Movies — 4K HDR*), `movie_4k_only` (*4K Only*), `movie_collector` (*4K Collector Remux*), `movie_asap` (*Watch ASAP*), `anime_movie` (*Anime Movies*), `kids_movie` (*Kids & Family Movies*).
   - **TV Series:** `tv_1080p_stream` (*TV — Weekly 1080p*), `tv_airnight` (*TV — Air-Night Fast*), `tv_4k_prestige` (*TV — 4K Prestige*), `tv_1080p_archive` (*TV — 1080p Disc Archive*), `tv_daily` (*TV — Daily & Broadcast*), `kids_tv` (*Kids & Family TV*).
   - **Anime Series (4 Presets):**
     1. `subbed_fast` — *Anime — Weekly Subbed* (`1080p_web`, `tiebreak_only`, rejects `[RAW]` and Dub-only releases)
     2. `dual_audio` — *Anime — Subbed → Dual Audio* (`1080p_web → 1080p_bluray`, `+2000` Dual Audio, `prefer_seadex: true`, `include_remux: false`)
     3. `dub_only` — *Anime — Dub / Dual-Audio Only* (`1080p_web → 1080p_bluray`, `foreign_audio_policy: "require_primary"`, rejects Japanese-only releases lacking `Dual Audio` / `Multi` / `primary_language`)
     4. `archival_bd` — *Anime — Archival / SeaDex Best* (`1080p_web → 1080p_bluray`, `include_remux: true`, `prefer_seadex: true`, 10-bit/FLAC/Uncensored boosts)

---

## 4. Scoring, Same-Stage Upgrade Math & Edge-Case Rules

### 4.1 Rule Weights & Major vs. Minor Tier Separation

To prevent minor tie-breakers from causing upgrade churn while allowing meaningful same-stage upgrades under `preference_upgrade_mode == "major_improvements"`, Simple Mode separates **Major Feature Bonuses (`>= 100` pts)** from **Minor Tie-Breakers (`< 60` pts)**:

| Rule Category | Condition | Score / Verdict | Counts Toward `major_improvements` Cutoff? |
| :--- | :--- | :--- | :--- |
| **Codec (`smart`)** | `<= 1080p` & H.264 -> `+150`; `<= 1080p` & HEVC *(non-anime)* -> `-100`; `2160p` & HEVC -> `+150` | `+150` / `-100` | No (tie-breaker; on `is_anime_content`, 1080p HEVC gets `+0` penalty and 10-bit gets `+100`) |
| **Codec (`h265` / `h264`)** | Matches preferred codec | `+150` | No (tie-breaker) |
| **Codec (`h264_only`)** | Non-H.264 video codec | **Hard Reject** | — |
| **AV1 (`block_av1: true`)** | `AV1` codec | **Hard Reject** | — |
| **HDR (`prefer_dv_hdr10_fallback`)** | `DV` without `HDR10` -> **Hard Reject**; `DV HDR10` / `DV HDR10+` -> `+250`; `HDR10+` -> `+220`; `HDR10` / `HLG` -> `+180` | `+180..+250` or **Reject** | **Yes (`+180` HDR floor)** |
| **HDR (`prefer_any_hdr`)** | `DV*` -> `+250`; `HDR10+` -> `+220`; `HDR10` / `HLG` -> `+180` | `+180..+250` | **Yes (`+180` HDR floor)** |
| **HDR (`sdr_only`)** | Any `parsed.hdr_format` present (`DV`, `HDR10`, `HDR10+`, `HLG`) | **Hard Reject** | — |
| **Audio (`home_theater_lossless`)** | `TrueHD Atmos` / `DTS:X` -> `+250`; `TrueHD` / `DTS-HD MA` / `PCM` -> `+200`; `DDP Atmos` -> `+150`; `5.1..7.1` surround -> `+100` | `+100..+250` | **Yes (`+150` Atmos/Lossless floor)** |
| **Audio (`streaming_surround`)** | `DDP Atmos` / `Atmos` -> `+180`; `5.1..7.1` surround -> `+140` | `+140..+180` | **Yes (`+140` surround floor)** |
| **Audio (`stereo_safe`)** | `TrueHD` / `DTS-HD*` / `DTS:X` -> `-300` (avoids AVR-only passthrough); `AAC` / `AC3` / `DDP` `2.0..5.1` -> `+100` | `+100` / `-300` | No |
| **Source (`WEB-DL` vs `WEBRip`)** | `quality_source == "WEB-DL"` | `+100` *(+ `20` per res step on `tv_daily` Fast-HD)* | **Yes (`+100` when cutoff stage is a WEB group)** |
| **Streaming Master Tie-Breaker** | `ATVP` / `MA` / `BCORE` -> `+35`; `AMZN` / `NF` / `CR` -> `+25` | `+25..+35` | **No** (strictly `< min_increment` so `NF` never churns to `ATVP`!) |
| **Movie Edition (`edition_preference`)** | `prefer_special` (`IMAX`, `Director's Cut`, `Extended`, `Criterion`, `Open Matte`) -> `+150`; `prefer_theatrical` (`Theatrical`) -> `+150` (penalize non-theatrical `-100`) | `+150` | **Yes (`+150` if explicitly configured)** |
| **Favorite / Avoid Groups** | `avoid_groups` -> **Hard Reject**; `prefer_groups` -> `+300`; active `community_bad_groups` (minus context-safe exemptions) -> **Hard Reject** | `+300` or **Reject** | **Yes (`+300` if `prefer_groups` non-empty and no higher cutoff met)** |
| **SeaDex & Anime Dual Audio** | `SeaDex Best` -> `+3000` (or configured); `SeaDex Alt` -> `+1500`; `Anime Dual Audio` -> `+2000` | `+1500..+5000` | **Yes (existing SeaDex / Dual-Audio semantics)** |

#### Effective Same-Stage Upgrade Formula (`QualityProfile`)
When `simple_cfg.enabled == true`:
1. **`preference_upgrade_mode == "tiebreak_only"`:**
   - `effective_cutoff_format_score` remains `0` (except `dual_audio` -> `2000` and active `prefer_seadex` -> `seadex_best_bonus`, preserving exact v2 semantics).
2. **`preference_upgrade_mode == "major_improvements"`:**
   - Sum the floor scores of **user-enabled major features** applicable to the profile's cutoff stage:
     - `+ 100` if the cutoff stage is a grouped `WEB` stage (`WEBDL` over `WEBRip`)
     - `+ 180` if `hdr_mode` is `prefer_dv_hdr10_fallback` or `prefer_any_hdr` and cutoff resolution is `2160p`
     - `+ 140` (for `streaming_surround`) or `+ 150` (for `home_theater_lossless`) if surround audio is enabled
     - `+ 2000` if `anime_preset == "dual_audio"`, `+ seadex_best_bonus` if `seadex_active && prefer_seadex`
   - Enforce an effective Simple `min_upgrade_increment` of **`100`** inside `is_upgrade_with_policy` whenever `simple_cfg.enabled && preference_upgrade_mode == "major_improvements"`.
   - **Result:**
     - `4K WEBRip SDR 2.0` (`score = 0`) → `4K NF WEB-DL DV/HDR10 DDP5.1 Atmos` (`score = 100 + 250 + 180 + 25 = 555`, delta `+555 >= 100`): **Upgrades cleanly!**
     - Once `4K NF WEB-DL DV/HDR10 DDP5.1 Atmos` (`555 >= effective_cutoff 460`) is on disk, `4K ATVP WEB-DL DV/HDR10 DDP5.1 Atmos` (`565`, delta `+10 < 100` and `current >= cutoff`): **Does NOT churn!**

### 4.2 Household Language + Foreign Audio Truth Table

Let:
- `P` = normalized `cfg.primary_language` (default `"English"`).
- `O` = normalized `ctx.original_language` (when known; defaults to `P` when unknown).
- `is_foreign_title` = `O != P`.
- Release language flags from `parsed.languages` / `parsed.dual_audio`:
  - `has_multi_or_dual`: `parsed.dual_audio` or `Multi` / `Dual Audio` token present.
  - `has_primary`: `has_multi_or_dual` or any token matches `P` (note: parser defaults untagged Western releases to `["English"]`; when `is_foreign_title` and filename had *no* explicit language token, treat untagged WEB-DL/BluRay as carrying `O` rather than a false English dub!).
  - `has_original`: `has_multi_or_dual` or any token matches `O` or release has no explicit foreign-dub tag on a foreign item.
  - `has_unrelated_third_lang`: `parsed.languages` contains an explicit language token matching **neither** `P` **nor** `O` (and not `Multi`/`Dual`).

| `foreign_audio_policy` | Native Title (`O == P`, e.g. *Dune* for English user) | Foreign Title (`O != P`, e.g. Korean *Squid Game* for English user) |
| :--- | :--- | :--- |
| **`original_with_subs`** *(Default)* | Reject if `has_unrelated_third_lang && !has_primary` (blocks French-only *Dune*). Boost `+100` on `P`. | **Reject** if `has_unrelated_third_lang && !has_original && !has_primary` (blocks Russian/French dub of *Squid Game*!). Boost `Original` / `Dual/Multi` (`+150`) over `P`-dub-only (`+50`). |
| **`prefer_dub`** | Same as above (reject foreign-only dubs; `+100` on `P`). | Reject unrelated 3rd-language dubs. Boost `P` or `Dual/Multi` (`+250`) over `Original`-only (`+75`), still accepting `Original` if no dub exists. |
| **`require_primary`** | **Hard Reject** unless `has_primary` (blocks any release without `P` or `Dual/Multi`). | **Hard Reject** unless explicit `P` or `Dual/Multi` is present (powers **Kids & Family** and **Anime Dub Only**!). |
| **`any`** | Accept all languages (`+0`). | Accept all languages (`+0`). |

### 4.3 Anime Sub-Only Protection & Anime Movies Hybrid Context

1. **`Subbed Fast` Dub-Only Protection:**
   - When `anime_preset == "subbed_fast"`, reject releases explicitly tagged as single-language dub-only (e.g. `[Dub]`, `DUBBED`, `ENGLISH DUB`, or explicit `English` audio tag *without* `Dual Audio`, `Multi`, or `Japanese`).
2. **`ScoreContext` Extensions:**
   - Add `pub is_anime_content: bool` and `pub is_daily_series: bool` to `ScoreContext<'a>`.
   - `is_anime_content` is `true` when `item.media_type == "anime"`, `series_type == "anime"`, `profile.media_type == "anime"`, `cfg.archetype == "anime_movie"`, **or** `seadex_entry.is_some()` / `item` has an `anilist` / `anime_id_mappings` row.
   - When `is_anime_content == true` on a standard Movie Simple profile (`Movies — 1080p` / `Movies — 4K HDR`):
     - Do not apply the `-100` 1080p HEVC penalty under `codec == "smart"`; award `+100` for `10-bit`.
     - Enforce the unsubbed anime `[RAW]` / `NOSUB` block when `block_junk == true`.
     - Apply SeaDex Best (`+3000`) / Alt (`+1500`) bonuses if a `seadex_match` is present (without raising offline rollup `cutoff_format_score`, preventing endless sweep loops on unindexed movies).
3. **Daily Show Missing-Runtime Fallback & Explicit Delay-Profile Bypass:**
   - When `(cfg.archetype == "tv_daily" || ctx.is_daily_series)` and `ctx.runtime_mins.is_none_or(|m| m <= 0)`, use a fallback runtime of `45` minutes for `min_mb_per_min` micro-junk floor checks while skipping `max_mb_per_min` ceiling rejections on unknown-runtime air-night episodes.
   - In `AcquisitionService::hold_or_grab_release` ([delayed/mod.rs](file:///home/kevin/projects/marquee-v2/crates/marquee-core/src/acquisition/grab/delayed/mod.rs#L167-L203)), set `daily_fast_bypass = item.series_type.as_deref() == Some("daily") || domain_prof.simple_config.is_some_and(|c| c.enabled && c.archetype == "tv_daily")` and pass `highest_quality_bypass || cf_bypass || daily_fast_bypass` to `compute_delay_minutes`, bypassing quality-wait hold timers while still enforcing `enable_usenet` / `enable_torrent` protocol gates and `min_usenet_age_mins` propagation safety.
4. **Offline Rollup Parity (`marquee-db/src/rollups/`):**
   - `load_domain_quality_profile_in_tx` and `QualityProfile::with_resolved_size_limits(&global)` apply the Simple profile's `(archetype, size_strategy)` curve whenever `size_strategy != "inherit"` before falling back to global `quality_definitions`.
   - `recompute_target_rollups_with_policy` ([rollups/mod.rs](file:///home/kevin/projects/marquee-v2/crates/marquee-db/src/rollups/mod.rs#L136)) checks whether `target.media_item_id` has an `anilist` row in `media_external_ids` or `anime_id_mappings` and passes `is_anime_content` into `evaluate_file_simple` ([rollups/scoring.rs](file:///home/kevin/projects/marquee-v2/crates/marquee-db/src/rollups/scoring.rs#L163)), guaranteeing identical scores for mapped Anime Movies between offline rollups and live search/import.

---

## 5. Dual-DB Schema Migration & Daily Show Auto-Routing (`marquee-db` & `marquee-core`)

### 5.1 Migration `m20270102_000033_library_daily_quality_profile.rs`

Activate `.agents/skills/marquee-migration-and-parity` before authoring:

- **Table:** `libraries`
- **Column added:** `default_daily_quality_profile_id` (`BIGINT NULL`, FK → `quality_profiles(id)` `ON DELETE SET NULL`).
- **Index added:** `idx_libraries_default_daily_quality_profile_id` on `(default_daily_quality_profile_id)`.
- **Dual-DB execution:**
  - **PostgreSQL:** `ALTER TABLE libraries ADD COLUMN default_daily_quality_profile_id BIGINT NULL REFERENCES quality_profiles(id) ON DELETE SET NULL` + `CREATE INDEX`. `down()` drops the index and column cleanly without deleting child rows.
  - **SQLite:** Use `ALTER TABLE libraries ADD COLUMN default_daily_quality_profile_id INTEGER NULL REFERENCES quality_profiles(id) ON DELETE SET NULL` + `CREATE INDEX` in `up()`, and rebuild `libraries` via [sqlite_rebuild.rs](file:///home/kevin/projects/marquee-v2/crates/marquee-db/src/migration/sqlite_rebuild.rs) in `down()` (preserving every existing column, `UNIQUE(name)`, `default_quality_profile_id` & `scan_quality_profile_id` FKs, and indexes, verified by `assert_sqlite_migration_down_up_preserves_tables`).

### 5.2 Lock Ordering, Validation & Resolution Precedence

1. **Canonical PG Lock Order (`libraries -> quality_profiles`):**
   - Update `QualityService::update_profile` and `QualityService::delete_profile` ([profiles.rs](file:///home/kevin/projects/marquee-v2/crates/marquee-core/src/quality/profiles.rs#L164-L250)) so the `libraries` row-lock query includes `.add(libraries::Column::DefaultDailyQualityProfileId.eq(id.as_i64()))`, and `find_incompatible_profile_ref_tx` blocks narrowing a profile's `media_type` away from `series`/`any` while referenced by `default_daily_quality_profile_id`.
   - On `LibraryService::create` / `update`, validate `default_daily_quality_profile_id` via `ensure_quality_profile_exists(tx, qp, MediaType::Series, "default_daily_quality_profile_id")` (rejecting non-`series` libraries if `default_daily_quality_profile_id.is_some()` with `400 Validation`).
2. **Profile Resolution Order Across All 6 `SeriesType::Daily` Callsites:**
   - Centralize inherited library profile selection in a helper (`resolve_library_default_profile_id(&lib, series_type)`) and wire all 6 target/request/scan paths:
     1. **`targets/crud/mod.rs`** (`create_target` when `quality_profile_id == None && inherit_library_defaults == true`).
     2. **`targets/quick_add.rs`** (resolve `lib.default_daily_quality_profile_id.or(lib.default_quality_profile_id)` when `media_item.series_type == Some(SeriesType::Daily)` before calling `create_target_with_routing`).
     3. **`import_lists/sync/library_add.rs` + initial `catalog::refresh` hydration:** Resolve `default_daily_quality_profile_id` when adding an already-known Daily series; if a newly stubbed series (`SeriesType::Standard` before first TMDB/TVDB fetch) hydrates to `SeriesType::Daily` during initial metadata refresh and its target still has `inherit_library_defaults == true` and `quality_profile_id == lib.default_quality_profile_id`, promote it cleanly to `default_daily_quality_profile_id`.
     4. **`scanner/scan_indexing.rs`:** Pass `library.default_daily_quality_profile_id.or(library.default_quality_profile_id)` as the tie-break fallback to `select_best_matching_simple_profile` when `item.series_type == Some("daily")`.
     5. **`requests/fulfill.rs` & `requests/options.rs`:** Include `|| lib.default_daily_quality_profile_id == Some(quality_profile_id.as_i64())` in `fulfill.rs` library matching (line 707), and annotate `GrantedProfileOption` with `is_daily_preset: bool` so `RequestModal.vue` auto-preselects a granted Daily profile when a user requests a Daily series.
     6. **Config Backup & Restore Parity:** Full SQLite `.zip` DB archive backups preserve `libraries.default_daily_quality_profile_id` natively alongside `libraries.default_quality_profile_id`; JSON KV snapshots in [config_restore.rs](file:///home/kevin/projects/marquee-v2/crates/marquee-core/src/system/backups/config_restore.rs) cover `ConfigStore` settings rows only (not `libraries` entities).
3. **Arr v3 Compatibility Bridge (`marquee-arr-v3/src/quality/profiles.rs`):**
   - `profile_to_arr_json` reports effective language (`primary_language` when `foreign_audio_policy == "require_primary"`, else `"Any"`) and `effective_cutoff_format_score` for Overseerr/Jellyseerr/nzb360 consumers.
   - External pushes to `/radarr/api/v3/qualityprofile` (`VirtualMediaType::Movie`) and `/sonarr/api/v3/qualityprofile` (`VirtualMediaType::Series`) continue stamping their scoped `media_type` so pushed Profilarr/Recyclarr profiles land directly in the `Movies` or `TV & Daily` tab; legacy unscoped `/api/v3/qualityprofile` (`media_type == "any"`) profiles render in both `Movies` and `TV & Daily` tabs badged `SHARED`.

---

## 6. 1:1 `Clone to Advanced` Translation Matrix (`simple_clone.rs`)

`QualityService::clone_simple_to_advanced` translates a Simple Profile into a standalone Advanced Profile with zero silent rule loss:

1. **Tier Size Limits:** Stamp the Simple Profile's resolved per-tier `(min_mb_per_min, max_mb_per_min, preferred_mb_per_min)` (from its `size_strategy` curve when `size_strategy != "inherit"`) directly onto the cloned profile's `quality_profile_items`.
2. **Cutoff & Upgrade Increment:** Copy `qualities` (including `allowed` flags where `Remux` remains unchecked if `include_remux == false`), set `cutoff_format_score = domain_profile.effective_cutoff_format_score_with_seadex(false)`, and set `min_upgrade_increment = 100` when `preference_upgrade_mode == "major_improvements"` (else `1`).
3. **Generated `marquee-simple:*` Custom Formats:**
   - `marquee-simple:webdl` (`source = WEB-DL`, `+100`) + `marquee-simple:streaming-tier-1` (`ATVP|MA|BCORE`, `+35`) + `marquee-simple:streaming-tier-2` (`AMZN|NF|CR`, `+25`).
   - `marquee-simple:smart-codec-hd-h264` (`<=1080p` + `H.264`, `+150`), `marquee-simple:smart-codec-hd-hevc` (`<=1080p` + `HEVC`, `-100`), `marquee-simple:smart-codec-4k-hevc` (`2160p` + `HEVC`, `+150`) — or direct codec CFs.
   - 4-way HDR CFs (`DV+HDR10` `+250`, `HDR10+` `+220`, `HDR10/HLG` `+180`, `DV-only` `-10000`, or `SDR-only` `-10000` on any HDR) + `marquee-simple:block-av1` (`-10000`).
   - 4-way Audio CFs with `audio_channels` (`5.1|7.1` required for non-object `DDP`/`AC3`/`DTS` so `DDP 2.0` stereo is never mis-scored!).
   - Household Language + Foreign Audio CFs (`language` + `language_except` CFs).
   - Edition CFs, Anime CFs (`Dual Audio`, `10-bit`, `FLAC`, `Uncensored`, `[RAW]` block, Dub-only block), and chunked `< 4 KiB` content-hashed `release_group` CFs (pre-filtering `compact_safe_groups` when exempted!).

---

## 7. HTTP API & OpenAPI 3.1 Contract (`/api/v1/*`)

All changes maintain RBAC parity (`RequireLibraryView` for read/simulate, `RequireSystemSettings` for profile/library mutations) and regenerate `ui/openapi.json` → `ui/src/api/schema.d.ts`:

1. **`GET /api/v1/quality/simple-catalog`:**
   - `SimpleCatalog` adds `size_strategies[].tiers_by_scope` (`movie`, `tv_weekly`, `tv_daily`, `anime`), `daily_tv_stages`, `compact_safe_groups`, `supported_languages: Vec<String>`, 4 `anime_presets`, and expanded presets/quick-fill templates.
2. **`POST /api/v1/quality/simulate`:**
   - Request `SimulateProfileBody` adds optional `scenario: Option<String>` (`"standard"` | `"daily"` | `"foreign"` | `"anime_movie"`).
   - Response `SimulationResponse` adds `upgrade_journey: Vec<SimulatedJourneyStep>`:
     ```rust
     pub struct SimulatedJourneyStep {
         pub step: usize,
         pub phase_label: String, // e.g. "Initial Grab", "Upgrade", "Final Cutoff Met"
         pub release_label: String,
         pub raw_title: String,
         pub quality_label: String,
         pub size_gb: f64,
         pub reason: String,
     }
     ```
3. **`POST /api/v1/quality/profiles/seed-anime`:**
   - Idempotent `RequireSystemSettings` endpoint invoking `seed_recommended_anime_profiles(&state.runtime.db)` and returning the current `anime` profiles list, powering the 1-click *"Enable Recommended Anime Profiles"* CTA on the `Anime` tab even before an Anime library exists or after presets were deleted.
4. **`GET/POST/PATCH /api/v1/libraries*`:**
   - `LibraryResponse`, `CreateLibraryRequest`, and `UpdateLibraryRequest` include optional `default_daily_quality_profile_id: Option<String>`.

---

## 8. Frontend Architecture (`ui/src/`)

Keep every `.vue` and `.ts` file focused on one cohesive responsibility (state/fetching in `composables/`, modals/cards in `components/`, layout orchestration in `views/` — no arbitrary line-count splits):

0. **High-Level Media-First Tabs on `/settings/quality` (`QualitySettingsView.vue`):**
   - Replace the single mixed `Profiles` bucket + 4 low-level engine tabs with a **media-first top `PageTabs` bar**:
     1. **`Movies`** (`id: 'movies'`, count of `media_type IN ('movie', 'any')` profiles) — Movie profile cards strip + inline `QualityProfileEditor` + `+ New Movie Profile` action pre-locked to `media_type = 'movie'`.
     2. **`TV & Daily`** (`id: 'tv'`, count of `media_type IN ('series', 'any')` profiles) — Weekly & Daily TV profile cards strip (with Weekly vs. Daily library-routing callout) + inline `QualityProfileEditor` + `+ New TV Profile` action pre-locked to `media_type = 'series'`.
     3. **`Anime`** (`id: 'anime'`, count of `media_type === 'anime'` profiles) — Anime Series profile cards + inline `QualityProfileEditor` + `+ New Anime Profile` pre-locked to `media_type = 'anime'` (with a 1-click *"Seed Recommended Anime Profiles"* empty-state CTA when count is `0`, plus a note that mapped Anime Movies in `Movies` libraries are handled automatically).
     4. **`Community Sync`** (`id: 'sync'`) — TRaSH Guides / Dictionarry / Profilarr sync sources, Bad-Groups feed configuration, Direct Paste YAML/JSON, External `/radarr` + `/sonarr` Push helper, and SeaDex sync status (synced profiles appear automatically inside their matching `Movies`, `TV & Daily`, or `Anime` tab).
     5. **`Advanced Rules`** (`id: 'advanced'`) — Houses secondary sub-tabs for low-level engine plumbing (`Custom Formats`, `Global Size Table`, `Release & Delay`), while preserving seamless query-param compatibility for existing deep links (`?tab=profiles` → `'movies'`, and `?tab=formats` / `?tab=definitions` / `?tab=rules` → `'advanced'` with the corresponding sub-tab active).
   - **1-Click Scoped `Import TRaSH / Dictionarry` Drawer/Modal Inside Each Media Tab:** Each media tab (`Movies`, `TV & Daily`, `Anime`) also surfaces an **`Import TRaSH / Dictionarry…`** button right next to `+ New <Media> Profile` that reuses `listQualityCatalog` + `importQualityCatalog` (and optional `createSyncSource` when *Keep Auto-Synced* is checked) pre-locked to that tab's `media_type` — hiding raw GitHub `repo_url` / `branch` inputs behind a collapsed *"Custom GitHub fork"* disclosure so importing official Dictionarry/Profilarr or TRaSH profiles takes 2 clicks.
   - **Locked `media_type` per Profile:** Simple Profiles are always created inside their matching media tab (`"movie"`, `"series"`, or `"anime"` — never `"any"`), removing the error-prone mid-edit `media_type` switcher from Simple Mode.
   - **Strict Dropdown Isolation & Split Quick-Fills:** `LibraryFormModal.vue` and `AddMediaModal.vue` filter strictly to compatible `media_type` profiles, and household Quick-Fill templates provide distinct Movie (`Kids & Family — Movies`) and TV (`Kids & Family — TV`) templates in `simple_catalog.json`.
1. **Simple Profile Editor Decomposition (`ui/src/components/quality/editor/`):**
   - Pass a **single typed reactive `draft: SimpleProfileConfig` controller/object** (never 30 scalar props + 20 `update:*` emits) into cohesive step components, and keep per-tab modal/error state localized per tab rather than dumping 50+ refs into a parent composable:
   - `SimpleModeEditor.vue` (thin coordinator) orchestrating:
     - `SimpleStrategyAndTimelineStep.vue` — Per-profile `size_strategy` cards (with media-scoped detection & live runtime GB estimates), interactive stage grid, `Include Lossless Remuxes` toggle, Target Cutoff selector, and 2-choice `Preference Upgrade` radio cards.
     - `SimplePlaybackAndLanguageStep.vue` — `Video Codec` (with `Smart` default), `HDR & Display`, `Block AV1` toggle, `Audio Setup`, `Primary Household Language` + `Foreign Title Policy`, and 4 `Anime Preset` cards + `SeaDex` toggle.
     - `SimpleGroupsAndExtrasStep.vue` — Per-profile `Auto-block low-quality groups` toggle (showing active group count, context-aware compact/daily exemption notice, and link to `Community Sync` tab — zero global feed mutation!), `Favorite` / `Extra Avoid` group chip inputs, and optional Movie `Edition Preference`.
2. **Live Release Simulator 2.0 (`LiveReleaseSimulator.vue`):**
   - Scenario pill bar (`Standard`, `Daily Show`, `Foreign Title`, `Anime Movie` / `Anime Weekly`).
   - Collapsible/compact **Upgrade Journey** stepper above the ranked candidate list.
   - Custom filename + GB tester.
3. **Library, Onboarding, Target, Request & Mode-Switch UX Parity:**
   - `LibraryFormModal.vue` & `SetupView.vue`: Preselect matching Simple profile (`Movies — 1080p`, `TV — Weekly 1080p`, `Anime — Weekly Subbed`, calling `POST /quality/profiles/seed-anime` if needed) on new library creation in **both** the First-Run Setup Wizard and `Settings → Libraries`, plus `Default Daily Show Profile` (`TV — Daily & Broadcast`) when `media_type === 'series'`.
   - `useAddMediaRouting.ts`, `AddMediaModal.vue`, `VersionTargetFormModal.vue`, & `RequestModal.vue`: Track `profileTouched`; when `!profileTouched` and `seriesType === 'daily'`, switch to `library.default_daily_quality_profile_id` (or the granted `tv_daily` profile on Requests) and show an inline smart-default hint.
   - `ProfileGrantsPicker.vue` (`Settings → Requests`): Group profile grant checkboxes under **Movies**, **TV & Daily**, and **Anime** headings.
   - `QualitySettingsView.vue`: Make `Clone to Advanced` the primary graduation action on Simple profiles, display legacy `media_type === 'any'` Advanced profiles in both `Movies` and `TV & Daily` with a `SHARED` badge, and derive `toggleProfileMode` fallback configs from `defaultSimpleConfigForMedia(p.media_type)` instead of hardcoded v1 fields.

---

## 9. Vertical Implementation Waves (`<= 1,500` Non-Test Prod Lines Each — Tests Excluded)

1. **Wave 1 (`marquee-domain`):** `SimpleProfileConfig` v2 + RC compat deserializer, `simple_catalog.json` v2 curves/presets, cohesive in-place `simple/rules.rs` & same-stage `major_improvements` upgrade math, and `simulator.rs` scenarios + `upgrade_journey` (no artificial file-count splits).
2. **Wave 2 (`marquee-db` rollups + `marquee-core` + `marquee-server` quality):** Per-profile size resolution, Simple-first bootstrap seeding, SeaDex `+3000/+1500` unification + `MediaType::Movie` Anime Movie SeaDex lookup, `/quality/simulate` DTO updates, and 1:1 `Clone to Advanced`.
3. **Wave 3 (Migration `m0033` + Daily Auto-Routing):** Dual-DB `libraries.default_daily_quality_profile_id` migration + `sqlite_rebuild.rs`, PG lock-order & delete guards, request/import-list/target Daily profile fallback, backup/restore parity, and `LibraryFormModal` / `AddMediaModal` smart defaults.
4. **Wave 4 (`ui/` Simple Editor 2.0 & Full CI Gate):** Split `SimpleModeEditor` subcomponents, `LiveReleaseSimulator` scenario pills + Upgrade Journey, media-scoped `FileSizeLimitsTab` detection fix, OpenAPI/TS schema sync, `CODEBASE_MAP.md` + `changelog.json`, Vitest specs, and `./scripts/ci-check.sh`.

---

## 10. Verification & Test Matrix

1. **RC Upgrade Deserialization:** Proptest + unit fixtures covering all `v2.0.0-rc.1..rc.30` `SimpleProfileConfig` JSON combinations.
2. **Dual-DB Migration & PG Concurrency:** Populated-FK `libraries` + `quality_profiles` `Migrator::down()` → `up()` preservation on SQLite & PostgreSQL 17, invalid/incompatible `default_daily_quality_profile_id` (`[999_999_999]`, `movie` profile on `series` library → `400`/`404`), and concurrent profile delete vs. library update lock-order test.
3. **Archetype Behavioral Suite:** End-to-end scoring & upgrade tests for Movies (1080p vs 4K HDR vs Remux exclusion), Anime Movies in Movie libraries (SeaDex + 10-bit HEVC + `[RAW]` block), Weekly TV, Daily Shows (Fast-HD 0-delay + `None` runtime + `SYNCOPY`/`MeGusta` exemption + no churn), 4 Anime presets (`dub_only` & `subbed_fast` dub-block), and Foreign 3rd-language dub blocking.
4. **1:1 `Clone to Advanced` Parity:** Assert identical `accepted` and relative rank order between every Simple preset and its `clone_simple_to_advanced` output across all simulator sample packs.
5. **Frontend & Guard Checks:** `sidecar_boundaries.rs` (`//!` module headers & slice coverage), OpenAPI parity, `npm run i18n:check`, Vitest (`quality-profile-editor.spec.ts`, `add-media-modal.spec.ts`), and `./scripts/ci-check.sh`.
