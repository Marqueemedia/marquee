# Marquee v3.0 — Household Discovery, Matchmaker & Marquee Rewind Specification

> **Status:** Approved Design (Decisions Locked In — Milestones `v3.0-M1` & `v3.0-M5`)  
> **Parent Blueprint:** [`V3_DESIGN.md`](./V3_DESIGN.md) · **Watch-State Dependency:** [`V3_RETENTION_TECH_SPEC.md`](./V3_RETENTION_TECH_SPEC.md) · **Baseline:** [`AGENTS.md`](../AGENTS.md)

> [!IMPORTANT]
> **Goal:** Leverage Marquee v3.0's unified catalog, multi-version targets, live CDH telemetry, requests, watchlists, and per-user `media_watch_state` (built in [`V3_RETENTION_TECH_SPEC.md`](./V3_RETENTION_TECH_SPEC.md)) to deliver fast, 100% deterministic household discovery and watch recaps—replacing **SuggestArr, Recommendarr, and Wrapperr** with zero LLM/AI dependencies and near-zero schema bloat.

---

## 1. Live "Time-to-Couch" Request Progress Pill (`requests/` + `cdh` SSE)

### UX & Security Design
Instead of leaving users staring at an opaque `"Processing"` badge after requesting a movie or episode, Media Detail and My Requests display a live consumer-grade status pill:
`Searching...` → `Downloading (68% • Ready in ~2 min)` → `Importing...` → `Ready to Watch!`

- **Zero Extra Polling & Zero DB Writes:** Computed in-memory during existing CDH queue poll ticks (`AcquisitionService`) by joining active `tracked_downloads` (`version_target_id`) against live `QueueItem.{progress_pct, download_rate_bps, eta_secs}` and broadcast via `DomainEvent::RequestProgressUpdated`.
- **Non-Admin Sanitization Invariant (Critical):** Payloads delivered to callers without `Permission::QueueView` contain **only** `{ request_id, version_target_id, episode_id?, stage, progress_pct, eta_secs }`—stripping `release_title`, `indexer_name`, `client_name`, `download_url`, `info_hash`, and `output_path` so tracker/indexer secrets never leak to `Requester` / `Viewer` roles.

---

## 2. Deterministic Personal Taste Shelves (`read_models/taste.rs` — `ReadDb` Only, Zero AI)

Extends [`read_models/discover.rs`](../crates/marquee-core/src/read_models/discover.rs) with instant per-actor personalized shelves (`SelfServiceRead`), **filtering out every `media_item_id` the caller has already watched (`play_count > 0` in `media_watch_state`)**:

1. **"Because You Watched `{Title}`":** Samples the caller's 3 most recently completed high-rated titles and pulls ETag-cached `TmdbClient::recommendations` (`http_metadata_cache`, 30-day TTL), minus watched items.
2. **"More From `{Director / Actor}`":** Ranks `people` across `media_item_credits` by the caller's completed `media_watch_state` count (`>= 2` completed titles) and surfaces unwatched titles (highlighting items *Already on Server* first).
3. **"Unwatched Server Gems For You":** Pure SQL query over local `version_targets` (`file_count > 0`) matching the caller's top 3 watched `genres` with `IMDb >= 7.3`, `0` plays by the caller, and not currently on their watchlist.

---

## 3. "Movie Night Matchmaker" (`read_models/matchmaker.rs` + Ephemeral SSE Swipe Rooms)

```mermaid
flowchart LR
    PICK["Pick 2-5 Opted-In Household Users"] --> VENN["Instant SQL Watchlist Venn Diagram (Unwatched by All, Shared >= 2)"]
    PICK --> ROOM["Start 60s Live Swipe Room (6-Char Code, AppRuntime Moka TTL Cache)"]
    ROOM --> DECK["15-20 Card Deck (Available Now / Max Runtime / Genre Filter)"]
    DECK --> SWIPE["Mobile Swipe or Keyboard Yes / Maybe / Pass over SSE"]
    SWIPE --> MATCH["Unanimous 'Yes' -> DomainEvent::MatchmakerMatched + Deep Link to Play/Request"]
```

1. **Household Privacy Consent:** Users control `share_watch_profile_in_household: bool` (default `true`) in Account Preferences (`SelfServiceSession`). Users who opt out cannot have their watch history or watchlist queried by other non-admin users in Matchmaker.
2. **Instant Watchlist Overlap (`GET /api/v1/discover/matchmaker/overlap` — `ReadDb` Only):**
   - Single SQL `GROUP BY` over `user_watchlist_items` + `import_list_items` (personal lists) for opted-in `user_ids` (`2..=6`), excluding any title where *any* selected user has `play_count > 0` in `media_watch_state`, ordered by `(shared_user_count DESC, is_available_now DESC, imdb_rating DESC)`.
3. **Ephemeral Live Swipe Rooms (Zero DB Tables, Zero `OnceLock` Globals):**
   - Stored in an instance-owned `moka::future::Cache<String, Arc<RwLock<MatchmakerRoom>>>` on `AppRuntime` (`30m` idle TTL, max `64` concurrent rooms, max `8` participants per room).
   - 6-character unambiguous room codes (`ABCDEFGHJKLMNPQRSTUVWXYZ23456789`) protected by per-IP/user failed-join rate limiting.
   - Mobile-first (`390px` & `768px`) card UI with accessible **Yes / Maybe / Pass** buttons + keyboard shortcuts alongside touch gestures (zero hover-only controls).

---

## 4. Franchise & Sequel Auto-Pilot (`requests/sequels.rs`)

1. **Missing-Prequel Nudge on Request (`ReadDb` Enrichment in `GET /api/v1/requests/options`):**
   - When a user opens `RequestMediaModal` for a Movie in a TMDB `collections` franchise (or an Anime with `AniListRelation::Prequel`), Marquee checks `collection_parts` / `anime_id_mappings` for earlier released installments (`release_date < selected.release_date`) that have `file_count == 0` and no active request.
   - Surfaces a non-intrusive banner: *"Earlier installments aren't on the server yet: **28 Days Later (2002)** — [Also request missing prequels]"* (validated atomically against the user's remaining request quota).
2. **Opt-In Sequel Warm-Up (`AutomationSettings::sequel_warmup_enabled`, default `false`):**
   - When `watch_activity_sync` records a user completing installment $N$ of a TMDB Collection (or Season $N$ of an ongoing TV/Anime series where Season $N+1$ is aired and unmonitored), optionally auto-monitors/requests installment $N+1$ (respecting `import_exclusions` and `max_auto_grabs_per_hour` so binge-watchers never trigger runaway grabs).

---

## 5. Built-In "Marquee Rewind" & Tastemaker Stats (`read_models/rewind.rs`)

Replaces external **Wrapperr / Tautulli-recap** containers using pure `ReadDb` SQL aggregations over `media_watch_state`, `media_files`, `media_item_credits`, `genres`, and `media_requests`:
- **Personal Cinema Recap (`GET /api/v1/account/rewind?period=2027|month`, `SelfServiceRead`):**
  - Total runtime hours & titles completed, format mix (`4K HDR` vs `1080p`), top 5 genres, #1 Actor & #1 Director watched, fastest series binge, and oldest vs. newest release year watched.
- **Privacy-Safe "Tastemaker Score":**
  - Aggregates across titles requested by `principal.user_id` (`media_requests`): *"Your 14 requests were watched **39 times** by household members — your #1 crowd-pleaser was **The Pitt** (5 viewers)!"*
  - **Privacy Invariant:** Reports *aggregate* distinct viewer counts (`COUNT(DISTINCT external_account_key)` excluding the requester), never exposing individual watch logs of other household users.

---

## 6. Back-Burner / `v3.1 Labs` Track — Optional BYO-LLM "Vibe Search" & Native Scoped MCP

> [!NOTE]
> **Parked in `v3.1 Labs`:** Core v3.0 excludes LLM/AI prompts and MCP agent endpoints so v3.0 ships strictly deterministic media automation. If explored later in `v3.1 Labs`, enforce these security & anti-hallucination guardrails:

1. **Optional BYO-Key "Vibe Search" (`POST /api/v1/discover/vibe`):**
   - Opt-in OpenAI-compatible `/v1/chat/completions` client (`SessionAll(&[SystemSettings])`, `get_or_build_no_redirects` + `reject_cloud_metadata_url` + origin-bound secret anti-exfiltration).
   - Every LLM candidate (`max 12` JSON items) must be verified against local `ReadDb` + cached TMDB `/search` (dropping any hallucinated title that fails TMDB resolution) and filtered against `media_watch_state`.
2. **Native Scoped MCP Endpoint (`POST /api/v1/mcp`):**
   - Stateless Streamable HTTP JSON-RPC 2.0 (`GET /api/v1/mcp` → `405 Method Not Allowed`, JSON-RPC notifications → `202 Accepted` empty body).
   - Authenticates **exclusively** via scoped `mqk_...` API keys (`AuthMethod::ApiKey`), **unconditionally rejecting `AuthMethod::SessionCookie` (`401`)**, validating `Origin` when present, and omitting/blocking all interactive-session-only IAM/security/deletion control-plane tools.
