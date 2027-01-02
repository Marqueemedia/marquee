# Seerr Request & Discover Parity — Multi-Wave Tech Spec

> **Status:** Wave 1 in progress · **Scope:** Full Seerr (Overseerr / Jellyseerr) Request, Issue, Discover & Notification parity (excluding third-party Seerr API compatibility shim).
> **Design Invariants:** Dual SQLite + PostgreSQL parity · Zero-Escape RBAC & live-DB anti-escalation · Strictly 1-way Core-vs-Sidecar boundaries · `ReadDb`-only `GET` handlers · `write_tx_retry` + canonical sorted advisory locks · Mobile-first Tailwind v4 + Reka UI 2 frontend.

---

## Wave Overview

| Wave | Theme | Primary Slices | Migration? |
| :--- | :--- | :--- | :--- |
| **Wave 1** | Moderation Power Tools & Request Lifecycle Parity | `sidecars:requests-invites-and-lists`, `ui:stateful-and-settings` | No |
| **Wave 2** | Media Request Blacklist | `db:migrations-pools-and-rollups`, `sidecars:requests-invites-and-lists`, `ui:stateful-and-settings`, `read-models-and-ui:display-and-shell` | Yes (`media_request_blacklist`) |
| **Wave 3** | Discover Browsing Depth & Bulk Collection Requesting | `catalog-and-targets:metadata-and-crud`, `sidecars:requests-invites-and-lists`, `read-models-and-ui:display-and-shell` | No |
| **Wave 4** | Issue Lifecycle Polish, Requester-Based Routing & Watch Links | `sidecars:requests-invites-and-lists`, `quality-and-routing:rules-and-sync`, `core:jobs-outbox-and-integrations`, `read-models-and-ui:display-and-shell` | Optional (routing JSON / soft-delete) |
| **Wave 5** | Browser WebPush (VAPID) & Per-User Notification Agents | `db:migrations-pools-and-rollups`, `system:backups-and-crypto`, `core:jobs-outbox-and-integrations`, `ui:stateful-and-settings` | Yes (`user_webpush_subscriptions`, `user_notification_channels`) |

---

## Wave 1: Moderation Power Tools & Request Lifecycle Parity

### Goals
Close the highest-leverage workflow gaps between Marquee v2 and Seerr without schema migrations:
1. **Edit pending requests** (`PUT /api/v1/requests/{id}`) — Requesters edit their own pending request (profile, seasons, future-season monitoring, note); managers can additionally set/clear `target_library_id` and edit any pending request.
2. **Edit & Approve modal** — Expose backend-supported `approve_request` overrides (`quality_profile_id`, `target_library_id`, `seasons`, `monitor_future_seasons`) in the UI alongside 1-click approve.
3. **Request on behalf of another user** — Optional `on_behalf_of_user_id` on `POST /api/v1/requests` gated to `requests.manage` with anti-escalation guards (non-Admin managers cannot impersonate Admin targets; profile grants always evaluate against the acting manager; quota checks apply to the target user unless the acting manager holds `requests.unlimited`).
4. **Queue search & requester filter** — Case-insensitive wildcard-escaped `q` title filter on `GET /api/v1/requests` and `GET /api/v1/requests/requesters` (gated to `requests.manage`).
5. **Bulk moderation** — `POST /api/v1/requests/bulk` supporting `approve`, `decline` (optional shared reason), and `delete` over up to 100 deduplicated positive IDs (returning `400` on empty/invalid IDs and `404` when none of the IDs exist).

### API Surface (Wave 1)
| Method | Path | Policy | Purpose |
| :--- | :--- | :--- | :--- |
| `GET` | `/api/v1/requests?q=&user_id=...` | `requests.create` or `requests.manage` (`user_id` honored only for managers) | Title search + requester filter |
| `GET` | `/api/v1/requests/requesters` | `requests.manage` | List users for filter & on-behalf-of pickers |
| `POST` | `/api/v1/requests` | `requests.create` or `requests.manage` (`on_behalf_of_user_id` requires `requests.manage`) | Submit request (optionally delegated) |
| `PUT` | `/api/v1/requests/{id}` | Owner with `requests.create` or `requests.manage` | Edit pending request |
| `POST` | `/api/v1/requests/bulk` | `requests.manage` | Bulk approve / decline / delete |

### Key Invariants
- `update_request` executes under `write_tx_retry` with sorted advisory locks (`marquee:req:user:{owner}`, `marquee:req:target:{scope}:{tmdb_id}`, `marquee:req:id:{id}`).
- `create_request` acquires actor lock + optional target-owner lock + normalized target lock in a single `acquire_tx_advisory_locks` call.
- Non-managers editing their own pending request cannot modify `target_library_id`, cannot add notes when `allow_requester_note` is false, and cannot exceed rolling `Season` quota on season expansion (`429`).
- `EditOrApproveRequestModal` treats the request's own currently assigned profile and seasons as selectable even though `get_request_options` marks them as requested.

### Verification (Wave 1)
- Core tests: `update_request` RBAC/state/library/quota/conflict, `on_behalf_of_user_id` delegation/anti-escalation/disabled target, `q` wildcard safety, `list_requesters`, `bulk_request_action` 4-case ID-array contract.
- HTTP tests: end-to-end checks for all 5 endpoints + negative RBAC (`401`/`403`).
- UI Vitest: `EditOrApproveRequestModal`, `RequestMediaModal` delegation picker, `RequestsView` search/requester/bulk bar.

---

## Wave 2: Media Request Blacklist

### Schema (`media_request_blacklist`)
Dual SQLite + PostgreSQL migration with populated-FK-safe `down()`:
- `id` (PK bigint auto-increment)
- `media_type` (`VARCHAR(16)` `CHECK IN ('movie','series','anime')`, normalized `"movie"` vs `"series"` on lookup so TV/anime share the TMDB TV namespace)
- `tmdb_id` (`INTEGER NOT NULL`, `> 0`)
- `title` (`TEXT NOT NULL`)
- `year` (`INTEGER NULL`)
- `poster_url` (`TEXT NULL`)
- `reason` (`TEXT NULL`)
- `blacklisted_by_user_id` (`TEXT NULL`, FK `users(id) ON DELETE SET NULL`)
- `created_at` (`TIMESTAMPTZ NOT NULL`)
- `UNIQUE (media_type, tmdb_id)`

### API & Enforcement
- `GET /api/v1/requests/blacklist` (`requests.manage`), `POST /api/v1/requests/blacklist` (`requests.manage`), `DELETE /api/v1/requests/blacklist/{id}` (`requests.manage`).
- Enforced inside `get_request_options` (returns `blacklisted: true`, `blacklist_reason`), `create_request` (`403`/`409` unless manager overrides? Fail closed for all requesters; managers must remove from blacklist first), and `watchlist/auto_request` (silently skips blacklisted titles).
- Enforced in `ReadModelService::{discover_shelf_for_actor, discover_detail_for_user}`: hidden from Discover shelves for non-managers; badged for managers with quick unblacklist toggle.

### UI
- Settings / Requests tab panel listing blacklisted items with remove action.
- Blacklist button on `DiscoverDetailView` / Discover card menu for `requests.manage`.
- Clear "Blacklisted" banner in `RequestMediaModal` and `DiscoverDetailView`.

---

## Wave 3: Discover Browsing Depth & Bulk Collection Requesting

### Backend
- Add `GET /api/v1/discover/filters` (static/cached genres, streaming watch providers, certifications, languages, sort options via `TmdbClient`, relay-safe fallback when TMDB relay omits optional endpoints).
- Add `GET /api/v1/discover/explore` backed by `TmdbClient::discover_by_filter_page` with genre, studio/company, network, keyword, certification, original language, year range, min vote average, watch provider, and sort filters, enriched through `enrich_discover_entries_for_user`.
- Extend `DiscoverDetailView` with:
  - `trailers` (YouTube official trailer/teaser keys from TMDB `videos`)
  - `watch_providers` (region-scoped flatrate/rent/buy providers)
  - `similar` / `recommendations` cross-referenced strip
- Add `GET /api/v1/discover/collection/{tmdb_id}` returning collection parts enriched with local library, watchlist, request status, and blacklist status, plus `POST /api/v1/requests/collection` (atomic multi-movie request validating quota across all selected unowned/unrequested parts inside `write_tx_retry`).

### UI
- Filter drawer / explorer route `/discover/explore` with URL-synced query parameters and responsive chip layout.
- Upgraded `DiscoverDetailView.vue`: Trailer modal/embed link, Watch Providers strip, Similar/Recommendations row, Collection link card.
- New `/discover/collection/:tmdbId` view (and link from `CollectionsView.vue` when viewing unowned TMDB collections) with multi-select checklist and "Request Selected" flow.

---

## Wave 4: Issue Lifecycle Polish, Requester-Based Routing & Watch Links

### Issue Lifecycle Polish
- `POST /api/v1/issues/{id}/reopen` (`requests.manage` or original reporter while active policy permits): moves `resolved`/`dismissed` back to `open`, clears `resolved_at`/`resolved_by`, appends system timeline comment, emits `issue.updated`.
- `PUT /api/v1/issues/{id}/comments/{comment_id}` & `DELETE /api/v1/issues/{id}/comments/{comment_id}`: author (or `requests.manage`) edits/deletes non-system comments with audit log entry and `issue.updated` SSE event.
- Optional fine-grained permissions review: evaluate whether splitting `issues.create` / `issues.manage` is warranted vs preserving the 14 canonical permissions (default: keep existing 14 canonical permissions unless requested so role/API-key matrices stay simple and backward compatible).

### Requester-Based Routing Rules
- Extend `marquee-domain::routing` rule matchers with optional `requester_user_ids` and `requester_role_ids` conditions.
- Pass `requester_user_id` and `requester_role_ids` from `requests/fulfill.rs` into `EvaluateRoutingInput`.
- Ignore requester conditions cleanly on non-request adds (scanner, manual admin add, import lists without requester).

### Direct "Watch on Media Server" Links
- Extend `media_servers` adapters (Plex, Jellyfin, Silo) with deep-link builders (`build_item_web_url(server_url, external_item_id, machine_id)`).
- Expose `watch_links: Vec<{ server_id, server_name, server_type, url }>` on `MediaItemDetail` (populated from cached/synced provider mapping, zero blocking external HTTP during `GET`).
- Render compact "Watch on {Server}" buttons on `MediaDetailView.vue`.

---

## Wave 5: Browser WebPush (VAPID) & Per-User Notification Agents

### Browser WebPush (VAPID)
- Generate and persist P-256 VAPID keypair encrypted in `ConfigStore` (ChaCha20-Poly1305 AAD `"vapid_keys"`, included in backup/restore & key rotation).
- Dual SQLite + PG table `user_webpush_subscriptions` (`id`, `user_id` FK cascade, `endpoint` UNIQUE, `p256dh_enc`, `auth_enc`, `user_agent`, `created_at`, `last_used_at`).
- Reuse `marquee-integrations::mobile_push::crypto` (RFC 8291 AES-128-GCM) + ES256 VAPID JWT signing with SSRF-safe public-only HTTP client.
- Endpoints (cookie-session only for mutations):
  - `GET /api/v1/account/webpush/public-key`
  - `GET /api/v1/account/webpush/subscriptions`
  - `POST /api/v1/account/webpush/subscriptions`
  - `DELETE /api/v1/account/webpush/subscriptions/{id}`
  - `POST /api/v1/account/webpush/test`
- Add service worker push handler in `ui/` and toggle card in `ProfileView.vue`.

### Per-User Notification Agents
- Dual SQLite + PG table `user_notification_channels` (`id`, `user_id` FK cascade, `name`, `channel_type` e.g. `discord_dm`/`telegram`/`pushover`/`webhook`, `enabled`, `events_json`, `config_enc` with ChaCha20-Poly1305 AAD `"user_notif_channel:{id}"`, `created_at`, `updated_at`, `last_error`).
- Scoped strictly to `principal.user_id`, cookie-session only (`SessionUser`), reusing `marquee-integrations::notifications` adapters with SSRF protection.
- Dispatched via transactional outbox exclusively for that user's own events (`request_approved`, `request_declined`, `request_available`, `issue_resolved`, and `issue_created` if user has `requests.manage`).
- Managed inside `ProfileView.vue` with per-event checkboxes and "Send Test" button.
