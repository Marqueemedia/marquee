# Marquee v3.0 — Media Issue Reporting & 1-Click Auto-Remediation Specification (`requests/issues/`)

> **Status:** Approved Design (Decisions Locked In — Milestone `v3.0-M1`)  
> **Parent Blueprint:** [`V3_DESIGN.md`](./V3_DESIGN.md) · **Baseline:** [`AGENTS.md`](../AGENTS.md)

> [!IMPORTANT]
> **Goal:** Complete 100% of **Overseerr / Jellyseerr / Seerr** user-facing workflows inside the `requests/` 1-way sidecar—and surpass standalone request portals by turning multi-app manual admin firefighting into **1-click automated remediation** (*Blocklist File → Recycle Bin → Auto-Search Replacement → Auto-Resolve & Notify Reporter on Import*).

---

## 1. End-to-End Issue & Auto-Remediation Flow

```mermaid
flowchart TD
    USR["User Reports Playback Issue on Media Detail (video / audio / subtitle / wrong_content)"] --> DEDUP{"Open Issue Already Exists for Target/Episode + Category?"}
    DEDUP -- "Yes" --> SUB["Attach Reporter as Watcher (+1 Affected User, Zero Ticket Spam)"]
    DEDUP -- "No" --> NEW["Create media_issues Row ('open') + Outbox Staff Alert (on_issue_created)"]
    NEW --> TRIAGE{"Staff 1-Click Action"}
    TRIAGE -- "1-Click Replace Release" --> REP["Verify Live library.delete + queue.manage -> Blocklist Release + Mark Forced Upgrade (or Optional Immediate Recycle) + Enqueue target_search ('remediating')"]
    TRIAGE -- "1-Click Fix Subtitles" --> SUBFIX["Verify Live library.manage -> alass Timing Sync OR Blocklist Sub & Re-Search Providers ('remediating')"]
    TRIAGE -- "Manual Pick / Resolve / Dismiss" --> MAN["InteractiveReleasePickerModal or Close with Note"]
    REP --> HOOK["FileLifecycleHook::on_file_imported_tx Fires on Replacement Import"]
    SUBFIX --> SUBHOOK["Subtitle Write Commit Fires on Replacement .srt/.ass"]
    HOOK --> CLOSE["Auto-Transition 'remediating' -> 'resolved' + Notify All Watchers (on_issue_resolved)"]
    SUBHOOK --> CLOSE
```

---

## 2. User Reporting UX & Anti-Spam Design

1. **Inclusive Household Reporting (`Permission::LibraryView`):**
   - Any authenticated user who can view the library (`RequireAll(&[Permission::LibraryView])`)—including `Viewer`-role family members who aren't granted `requests.create` to add brand-new titles—can click **"Report an Issue"** on an **available** Movie or TV/Anime Episode (`file_count > 0` / `has_file == true`).
   - Unfulfilled/missing media cannot have playback issues opened against it.
2. **Multi-Version & Episode Granularity:**
   - **Movies with Multiple Versions** (e.g., `4K HDR` + `1080p`): Prompt lets the user pick which version had the problem (or *"Not sure"*, attaching `media_item_id` while leaving `version_target_id` nullable for staff triage).
   - **TV / Anime:** Scoped to a specific `(season_number, episode_id)` (or whole season).
3. **Duplicate Coalescing & Privacy:**
   - If another household user already opened an active (`open` or `remediating`) issue on the same `(media_item_id, coalesce_episode_id, category)`, Media Detail displays a subtle banner (*"Known audio issue — replacement in progress"*) with a **"Notify me when fixed"** button (`media_issue_watchers`) instead of creating duplicate tickets.
   - Non-staff users (`!requests.manage`) never see *who* else reported or watched an issue—strictly their own reports and staff public status updates.
   - **Abuse Caps:** Per-user ops rate limit + hard cap of `20` open issues per non-staff user.

---

## 3. Staff 1-Click Remediation & Anti-Escalation Invariants

Because `requests/` is a 1-way sidecar, a Moderator holding `requests.manage` does **not** automatically hold `library.delete` or `queue.manage`. Every 1-click remediation action reloads live actor permissions inside `write_tx` via `IamService::resolve_live_principal_tx`:

| Remediation Action | Required Live Permissions (`write_tx`) | Exact Atomic & Post-Commit Steps |
| :--- | :--- | :--- |
| **1-Click Replace Release** | `requests.manage` + `library.delete` + `queue.manage` *(Interactive `SessionAll`)* | 1. Lookup linked `media_file` + most recent `grabbed`/`imported` row in `activity_history` to extract release title, `indexer_id`, `guid`, and `info_hash`.<br>2. Insert `download_blocklist` (+ `download_blocklist_episodes`) so the broken encode cannot be re-grabbed.<br>3. **Zero-Gap Default (`recycle_immediately = false`):** Mark the linked `media_file` eligible for forced upgrade replacement while keeping it playable on disk until CDH imports a replacement (preventing `"0 playable copies"` if indexers have no alternative). When staff explicitly check **"Recycle broken file immediately"** (`wrong_content` / unplayable encode), retire `media_file` to [`recycle_bin.rs`](../crates/marquee-core/src/media_fs/recycle_bin.rs) with `suppress_unmonitor = true` (`read_only_mode == false`, never unmonitoring the target/episode even when `unmonitor_deleted_media == true`).<br>4. Transition issue `open -> remediating` (`remediation_kind = 'replace_release'`) and enqueue scoped `target_search` (`target_search_scoped_dedup_key` for single episode/season). |
| **1-Click Interactive Replace** | `requests.manage` + `library.delete` + `queue.manage` *(Interactive `SessionAll`)* | Opens `InteractiveReleasePickerModal` pre-scoped to the broken target/episode with *"Blocklist & recycle current file before grab"* pre-checked; marks issue `remediating`. |
| **1-Click Timing Sync (`alass`)** | `requests.manage` + `library.manage` | Enqueues `subtitle_sync_timing` on external subtitles for the target `media_file_id`; marks issue `remediating`. |
| **1-Click Replace Subtitle** | `requests.manage` + `library.manage` | Blocklists current external `media_subtitles` entry in `subtitle_blocklist`, removes bad `.srt`/`.ass`, and triggers `subtitle_post_import` across enabled community subtitle providers. |
| **Resolve / Dismiss Ticket** | `requests.manage` | Transitions issue to `resolved` or `dismissed` with optional public note and notifies watchers via `outbox_events`. |

### Automatic Resolution via `FileLifecycleHook`
When `FileLifecycleHook::on_file_imported_tx(tx, target_id, media_file_id, _)` runs inside `ImportService`:
- Finds any `media_issues` row with `status = 'remediating'` matching `version_target_id` (and matching `episode_id` via `media_file_episodes` for TV/Anime).
- Atomically transitions `status = 'resolved'`, appends a system timeline comment (*"Automatically resolved: replacement file imported"*), enqueues `on_issue_resolved` notifications/emails in `outbox_events`, and emits `DomainEvent::IssueUpdated` post-commit.

---

## 4. Database Schema (Dual SQLite + PostgreSQL Parity — 3 Tables)

1. **`media_issues`**
   - `id` (`BIGINT` PK), `media_item_id` (FK `media_items(id) ON DELETE CASCADE`), `version_target_id` (nullable FK `version_targets(id) ON DELETE SET NULL`), `season_number` (nullable `i32`), `episode_id` (nullable FK `episodes(id) ON DELETE CASCADE`), `media_file_id` (nullable FK `media_files(id) ON DELETE SET NULL`), `reported_by_user_id` (nullable UUID FK `users(id) ON DELETE SET NULL`), `category` (`CHECK IN ('video','audio','subtitle','wrong_content','other')`), `status` (`CHECK IN ('open','remediating','resolved','dismissed')`), `remediation_kind` (nullable `VARCHAR(64)`), `description` (`VARCHAR(1000)`), `resolution_note` (nullable `VARCHAR(1000)`), `resolved_by_user_id` (nullable UUID FK `users(id) ON DELETE SET NULL`), `created_at` (`TIMESTAMPTZ`), `updated_at` (`TIMESTAMPTZ`), `resolved_at` (nullable `TIMESTAMPTZ`).
   - Indexes: `(status, created_at DESC)`, `(media_item_id, status)`, `(reported_by_user_id, created_at DESC)`.
2. **`media_issue_watchers`**
   - `issue_id` (FK `media_issues(id) ON DELETE CASCADE`), `user_id` (UUID FK `users(id) ON DELETE CASCADE`), `created_at` (`TIMESTAMPTZ`), `PRIMARY KEY (issue_id, user_id)`.
3. **`media_issue_comments`**
   - `id` (`BIGINT` PK), `issue_id` (FK `media_issues(id) ON DELETE CASCADE`), `author_user_id` (nullable UUID FK `users(id) ON DELETE SET NULL`; `NULL` = automated system timeline event), `is_staff_only` (`bool`, default `false` — stripped from non-`requests.manage` responses), `body` (`VARCHAR(1000)`), `created_at` (`TIMESTAMPTZ`).

### Notification Channels & Backup Parity ([`notifications/types.rs`](../crates/marquee-core/src/notifications/types.rs), [`system/backups/`](../crates/marquee-core/src/system/backups/mod.rs))
- Add `on_issue_created: bool` (default `true` on admin channels) and `on_issue_resolved: bool` (default `false` on broadcast channels; direct email sent to `media_issue_watchers` when user email notifications are enabled), wired into config backup/restore alongside `SIDECAR_ENTITIES` & `scripts/audit-slices.tsv` coverage.

---

## 5. Single Vertical Wave Delivery (`<= 1,200` Non-Test Production Lines)

- **Wave I1 (`W2` — `requests:issues-and-remediation`):**
  - Dual SQLite/PG migration (`media_issues`, `media_issue_watchers`, `media_issue_comments` + `notification_channels.{on_issue_created,on_issue_resolved}`).
  - `requests/issues/{mod,create,remediate,queries}.rs` + `FileLifecycleHook` auto-resolution + outbox notification/email templates.
  - `/api/v1/issues/*` `utoipa` OpenAPI routes, Zero-Escape RBAC & anti-escalation integration tests, Media Detail **"Report Issue"** modal, and Requests → **Issues** triage tab with 1-click remediation buttons.
