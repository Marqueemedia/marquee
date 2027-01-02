# Marquee Mobile Companion Apps — Backend API, Device Sessions & E2E Push Specification

> **Status:** Approved Design Blueprint (Ready for Backend Wave Execution)  
> **Architectural Baseline:** [`AGENTS.md`](../AGENTS.md) · [`V2_DESIGN.md`](./V2_DESIGN.md) · [`V3_DESIGN.md`](./V3_DESIGN.md) · [`CODEBASE_MAP.md`](./CODEBASE_MAP.md)  
> **Companion Relay Spec:** [`MOBILE_PUSH_RELAY_SPEC.md`](./MOBILE_PUSH_RELAY_SPEC.md) *(Cloudflare Worker `/push/v1/*` on `https://metadata.getmarquee.org`)*

> [!IMPORTANT]
> **Goal:** Power true native **iOS (Swift 6 + SwiftUI)** and **Android (Kotlin + Jetpack Compose)** companion apps talking **100% directly** to Marquee's unified `/api/v1/*` contract (`ui/openapi.json` — 430 operations), with interactive Device Sessions (solving Forward-Auth, OIDC, Plex, Jellyfin, and Silo onboarding), a server-side notification inbox, zero-relay Android UnifiedPush, and optional RFC 8291 end-to-end encrypted APNs/FCM push delivery hosted alongside the existing Marquee Metadata Relay (`https://metadata.getmarquee.org/push/v1/*`).

---

## 1. Product Thesis, Adaptive Personas & Architecture

Existing third-party companion apps (`nzb360`, `LunaSea`, `Ruddarr`) are constrained by the fragmented `*arr` v3 model: separate endpoints and static API keys for Radarr, Radarr-4K, Sonarr, Prowlarr, Bazarr, Overseerr, and download clients, with zero shared RBAC and zero household UX. Because Marquee unifies those capabilities behind a single binary, **14-permission RBAC** ([`permissions.rs`](../crates/marquee-domain/src/permissions.rs)), an **RBAC-filtered SSE stream** ([`events.rs`](../crates/marquee-server/src/routes/events.rs)), and **immutable sized artwork caching** ([`artwork.rs`](../crates/marquee-server/src/routes/media/artwork.rs)), one native app adapts cleanly to whoever signs in via `/api/v1/auth/me`:

| Persona | Primary Permissions | Native Mobile Workflows |
| :--- | :--- | :--- |
| **Household / Requester** | `library.view`, `requests.create`, `lists.personal` | Discover & Personal Taste shelves; 1-tap requests with quota/tier/season picker; OS Share Sheet resolver; sanitized Live **Time-to-Couch** progress (iOS Live Activity / Android Live Updates + Plex/Jellyfin/Infuse/Silo deep links); **Leaving Soon** 1-tap Keep/Watchlist rescue; 2-tap couch Issue Reporting; native gesture Matchmaker Swipe Rooms & Marquee Rewind. |
| **Admin / Operator** | `library.manage`, `queue.manage`, `requests.manage`, `system.settings` | Unified multi-version title screen (4K Remux + 1080p Stream side by side); actionable lock-screen **Approve / Decline** and 1-click **Replace Release / Fix Subtitles (`alass`)**; interactive release search with Simple/Advanced scorer breakdown & delay bypass; live Queue, Unmatched triage, Subtitles, Orphan `/downloads` reclaim, Health/Outbox dead-letter alerts; multi-server & LAN/WAN failover. |

> **Scope Discipline:** Target ~90% of daily workflows natively. Rare high-complexity server configuration (Custom Format editors, Routing Rule matrices, OIDC/Forward-Auth proxy settings, full DB backup restores) intentionally opens the authenticated web UI.

```mermaid
flowchart TD
    IOS["Native iOS App (Swift 6 / SwiftUI / CryptoKit)"]
    AND["Native Android App (Kotlin / Compose / javax.crypto)"]
    SRV["User's Marquee Server (/api/v1/* + /api/v1/events SSE)"]
    INBOX["user_notifications Inbox (direct_poll — Always On)"]
    UP["User's UnifiedPush Distributor (ntfy / Gotify / NextPush)"]
    RELAY["Marquee Metadata Relay (metadata.getmarquee.org/push/v1/*)"]
    APNS["Apple APNs (Alerts + Live Activities)"]
    FCM["Google FCM HTTP v1"]

    IOS <-->|"Direct HTTPS + Bearer mqd_... + RFC 8291 Key"| SRV
    AND <-->|"Direct HTTPS + Bearer mqd_... + RFC 8291 Key"| SRV
    SRV --> INBOX
    SRV -->|"100% Direct (RFC 8291 aes128gcm)"| UP
    UP --> AND
    SRV -->|"Optional E2E Ciphertext (or Numeric Live Activity)"| RELAY
    RELAY --> APNS
    RELAY --> FCM
    APNS --> IOS
    FCM --> AND
```

99.9% of traffic (browsing, search, artwork, SSE live updates, requests, approvals, queue, subtitles, and Matchmaker) flows **strictly directly** between the phone and the user's Marquee server. Only sleeping-device push wakeups touch UnifiedPush or the stateless Metadata Relay.

---

## 2. Interactive Device Sessions & Onboarding Auth (`marquee-core/src/auth/`)

### Why Device Sessions Instead of API Keys or Browser Cookies

Today's server authentication model has two intentional invariants that block native apps if left unchanged:

1. In [`extractors.rs`](../crates/marquee-server/src/middleware/extractors.rs), `Authorization: Bearer` delegates strictly to `authenticate_api_key`, yielding `AuthMethod::ApiKey { scoped }`.
2. In [`principal.rs`](../crates/marquee-core/src/auth/principal.rs) and [`csrf.rs`](../crates/marquee-server/src/middleware/csrf.rs), `SessionUser`, `SessionAll`, `SessionAdmin`, and `SelfServiceSession` unconditionally reject `AuthMethod::ApiKey`—blocking personal lists, preferences, account links, 1-click issue replace, retention rules, invites, IAM, and personal-list SSE. Relying on browser `HttpOnly` cookies + `X-Requested-With: Marquee` + `Origin` + OIDC/Plex cookies in native HTTP clients is fragile and breaks behind Forward-Auth (Authelia, Authentik, Cloudflare Access, Tailscale).

### 2.1 Prefix-Distinct Tokens & Single-Use Refresh Rotation

| Credential | Prefix | Entropy | Storage | Lifetime | Accepted Transport |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **API Key** *(existing)* | `mqk_` | 256-bit base64url | `api_keys.key_hash` (SHA-256) | Optional expiry | `X-Api-Key`, `Authorization: Bearer`, `/MediaCover* ?apikey=` |
| **Device Access Token** | `mqd_` | 256-bit base64url | `sessions.token_hash` (SHA-256) | **24 hours** | **`Authorization: Bearer mqd_...` only** (rejected in `X-Api-Key`, `?apikey=`, cookies) |
| **Device Refresh Token** | `mqr_` | 256-bit base64url | `sessions.refresh_token_hash` (SHA-256) | **90 days** sliding | `POST /api/v1/auth/device/refresh` JSON body only |

- **Strict Atomic Rotation & Replay Detection (`POST /api/v1/auth/device/refresh`):**
  - Inside `db.write_tx_retry(...)` with `lock_exclusive_pg(tx)` on the `sessions` row:
    - Match `sha256_hex(refresh_token)` against `sessions.refresh_token_hash`. On match (and `refresh_expires_at > now`, user exists & `!user.disabled`): issue fresh `mqd_` (24h) + `mqr_` (90d), shift old hash into `sessions.previous_refresh_token_hash`, update `last_seen_at`, invalidate old cached access token via `SessionStore`, and return the new pair.
    - **Replay Detection:** If `sha256_hex(refresh_token)` matches `sessions.previous_refresh_token_hash`, treat it as a stolen/replayed token: immediately **delete the entire session** (cascading `user_push_devices` & `user_live_activities`), broadcast `AuthInvalidation::Session`, record audit event `security.device_refresh_replay`, and return `401 Unauthorized`.

### 2.2 `AuthMethod::DeviceSession` Principal Semantics

Add `AuthMethod::DeviceSession` alongside `AuthMethod::Session` and `AuthMethod::ApiKey { scoped: bool }` in [`principal.rs`](../crates/marquee-core/src/auth/principal.rs):

- **`is_interactive_session(&self) -> bool`:** Returns `true` for `AuthMethod::Session | AuthMethod::DeviceSession` (satisfies `SessionUser`, `SessionAll`, `SessionAdmin`, `SelfServiceSession`, personal-list SSE, `/account/*`, `/requests/issues/*`, `/retention/*`, `/security/*`).
- **`require_web_session(&self) -> Result<(), CoreError>` (`WebSessionOnly` extractor):** Allows **only** `AuthMethod::Session` (browser cookie). Gate full destructive server-recovery endpoints behind `WebSessionOnly`:
  - `POST /api/v1/system/backups/{id}/restore`
  - `POST /api/v1/system/backups/{id}/stage-db-restore`
  - `POST /api/v1/system/backups/staged-db-restore`
  - `POST /api/v1/system/backups/restore-upload`
  - `POST /api/v1/auth/change-password`
- **Extractor Routing (`extractors.rs`):**
  - Inspect `Authorization: Bearer <token>` **before** cookies.
  - If `<token>` starts with `mqd_`, route exclusively to `authenticate_device_session` (which verifies `client_kind != 'web'` and `expires_at > now`).
  - Otherwise route to `authenticate_api_key` (rejecting any `mqr_` refresh token).
  - **Never** fall back to the session cookie when an `Authorization` header is present.
- **CSRF Middleware (`csrf.rs`):** Browsers never ambiently attach `Authorization: Bearer`, so verified `mqd_` Bearer requests are exempt from cookie `Origin` checks—native apps still send `X-Requested-With: Marquee` (with no `Origin`/`Referer`) for defense-in-depth. Any cookie-authenticated request continues to enforce full CSRF checks.
- **Audit Logging:** Record `auth_method = "device_session"` in `audit_logs` and session lists.

### 2.3 Four Onboarding Flows (100% Self-Hosted Coverage)

1. **Web-Initiated QR / Quick Connect *(Primary — Solves Forward-Auth, OIDC, Plex, Jellyfin, Silo, Local)*:**
   - `POST /api/v1/auth/device/pair` (`SessionUser`): Mints a single-use 8-char Crockford Base32 code (`XXXX-XXXX`, 5-minute TTL, SHA-256 hashed into `device_pairing_codes`, max `5` active pending codes per user) and returns `{ code, expires_at, qr_payload }` where `qr_payload` is:
     `marquee-pair://v1?url=<percent_encoded_public_url>&code=<XXXX-XXXX>&instance_id=<uuid>`
   - `POST /api/v1/auth/device/claim` (`Public`, `auth_rate_limit_middleware`): Accepts `{ code, device_name, device_model, platform, app_version }`. Atomically transitions `pending -> claimed` inside `write_tx_retry`, re-verifies `user` exists & `!user.disabled`, inserts the `sessions` row (`client_kind = 'mobile_ios' | 'mobile_android'`), records `security.device_paired`, and returns `{ access_token, refresh_token, access_expires_at, refresh_expires_at, session_id, principal }`.
2. **Device-Initiated Quick Connect *(Couch / No-Camera Flow)*:**
   - `POST /api/v1/auth/device/code` (`Public`, `auth_rate_limit_middleware`): Accepts `{ device_name, device_model, platform, app_version }`, creates `device_pairing_codes` row (`flow = 'device_code'`, 10-minute TTL), returns `{ device_code_secret, user_code: "XXX-XXX", expires_at, poll_interval_secs: 5 }`.
   - `POST /api/v1/auth/device/approve` (`SessionUser`): Authenticated web user enters/confirms `user_code` (or declines with `approve: false`); attaches `user_id` and transitions `pending -> approved | denied`.
   - `POST /api/v1/auth/device/poll` (`Public`, `auth_rate_limit_middleware`): Accepts `{ device_code_secret }`. Returns `{ status: "pending" | "approved" | "expired" | "denied" }`; on `approved`, atomically transitions `approved -> claimed` and issues `{ access_token, refresh_token, ... }` exactly once.
3. **Direct Credential Login *(Local / Jellyfin / Silo)*:**
   - `POST /api/v1/auth/device/login` (`Public`, `auth_rate_limit_middleware`) and `POST /api/v1/auth/device/jellyfin/login` (`Public`, `auth_rate_limit_middleware`): Reuse existing Argon2id bounded semaphore, account lockout checks, and Jellyfin/Silo auth services; return `{ access_token, refresh_token, ... }` JSON without issuing `Set-Cookie`.
4. **Native OIDC & Plex System-Browser Handoff (`ASWebAuthenticationSession` / Android Custom Tabs):**
   - `POST /api/v1/auth/device/oidc/start` & `POST /api/v1/auth/device/oidc/callback` (`Public`, `auth_rate_limit_middleware`): Stores ephemeral PKCE state in an instance-owned `moka` cache on `AppRuntime` (10-minute TTL, bound by a returned opaque `handshake_nonce`—zero browser cookie required). Strictly allowlists mobile redirect URI `marquee://auth/oidc/callback` (zero open-redirect surface); admins must register `marquee://auth/oidc/callback` in their IdP redirect URI list.
   - `POST /api/v1/auth/device/plex/start` & `POST /api/v1/auth/device/plex/poll` (`Public`, `auth_rate_limit_middleware`): Returns `poll_nonce` in the JSON response instead of the `marquee_plex_pin` cookie; issues `mqd_`/`mqr_` once the Plex PIN is authorized.

### 2.4 Lifecycle, Active Sessions & Forward-Auth Edge Guidance

- `POST /api/v1/auth/device/logout` (`SessionUser` / `DeviceSession`): Deletes the calling session (cascading linked `user_push_devices` and `user_live_activities`), evicts `SessionStore`, and broadcasts `AuthInvalidation::Session`.
- Extend `GET /api/v1/security/sessions` ([`security.rs`](../crates/marquee-server/src/routes/security.rs)) to return `client_kind`, `device_name`, `device_model`, `app_version`, and `last_seen_at` (`ReadDb`-only).
- **Debounced `last_seen_at` touch:** Mirror `api_key_touch_cache` (`moka`, 5-minute TTL) so `GET` handlers stay strictly `ReadDb`-only; persist `last_seen_at` asynchronously outside the request path via a bounded tracked task.
- **Reverse-Proxy Forward-Auth Documentation:** Users fronting Marquee with Authelia, Authentik, or Cloudflare Access should configure a standard edge bypass rule routing `/api/v1/*` directly to Marquee (where Zero-Escape RBAC enforces every call). Optional custom HTTP request headers, mTLS, and Tailscale work transparently in the native client layer.

---

## 3. Mobile Ergonomic Endpoints & SSE Background Resume (`ReadDb`-Only)

### 3.1 Persistent `system.instance_id`
- UUIDv4 generated once during `bootstrap` if absent and stored under `system.instance_id` in `settings`.
- Registered in [`settings_registry.rs`](../crates/marquee-core/src/system/backups/settings_registry.rs) as `BackupPolicy::Include` (`encrypted: false`) so migrating hardware preserves mobile app server identity and local SQLite/artwork caches.

### 3.2 `GET /api/v1/mobile/handshake` (`Public`, `ReadDb`-Only)
Allows apps to validate compatibility, subpath routing, and push capabilities before onboarding:

```json
{
  "instance_id": "0195f3c8-7a2e-7b31-9d4f-8e2c1a0b3c4d",
  "instance_name": "Living Room Marquee",
  "server_version": "2.1.0-rc.1",
  "api_version": 1,
  "min_ios_version": "0.1.0",
  "min_android_version": "0.1.0",
  "public_url": "https://marquee.example.com/marquee",
  "mounted_base_path": "/marquee",
  "initialized": true,
  "auth_providers": {
    "local_enabled": true,
    "oidc_enabled": true,
    "oidc_display_name": "Authentik",
    "plex_enabled": true,
    "jellyfin_enabled": false,
    "forward_auth_enabled": false
  },
  "push": {
    "inbox_enabled": true,
    "unified_push_enabled": true,
    "relay_enabled": true,
    "relay_configured": true
  },
  "activity_monitor_enabled": true
}
```

### 3.2b Streaming Activity Monitors (`Tracearr` & `Tautulli`)
When `handshake.activity_monitor_enabled` is `true`, mobile clients can surface a **Streaming** tab backed by:
- `GET /api/v1/activity/status` (`queue.view`, `ReadDb`-only) — enabled monitors and capabilities.
- `GET /api/v1/activity/summary` (`queue.view`) — cached (10s TTL) aggregate `active_streams_count`, `direct_play_count`, `direct_stream_count`, `transcode_count`, bandwidth, and `queue.manage`-gated `recent_violations_count`.
- `GET /api/v1/activity/streams` (`queue.view`) — aggregated live sessions & bandwidth, enriched with `media_server_type`, `position_secs`, `duration_secs`, `media_item_id`, `tmdb_id`, and safe Marquee-relative `poster_url`/`user_avatar_url` (never raw LAN URLs or API keys); `ip_address` redacted unless caller holds `queue.manage`/`system.audit`.
- `POST /api/v1/activity/streams/terminate` (`queue.manage`) — stop an active stream (`{ monitor_id, stream_id, reason? }`), audited in `audit_logs` and invalidating summary cache + emitting `activity.updated`.
- `GET /api/v1/activity/history?page=1&page_size=25&mine=false` (`queue.view`; `mine=true` also allowed for `library.view`/`requests.create`, strictly scoped to caller's local + linked federated usernames) — returns `monitor_id`, `monitor_type`, `items` (enriched with `media_item_id`/`tmdb_id`/`poster_url`/`user_avatar_url`), `total`, `page`, `page_size`, `has_more`.
- `GET /api/v1/activity/{stats,users}` (`queue.view`; moderation fields gated behind `queue.manage`) and `GET /api/v1/activity/violations` (`queue.manage`, Tracearr only; `supported: false` on Tautulli).
- `GET /api/v1/activity/monitors/{id}/artwork?path=...` (`queue.view` or `library.view`) — same-origin subpath-pinned raster artwork proxy (`Authorization: Bearer mqd_...`).
- **Home Widget / Badge:** `GET /api/v1/mobile/home` folds cached `active_streams_count` and `active_transcode_count` into `admin_summary` when caller holds `queue.view`.
- **Real-Time SSE:** `GET /api/v1/events` emits `activity.updated` (`queue.view`) on stream start/stop/state/decision transitions or monitor CRUD (never per-second progress ticks).
- **Push Category & Deep Link:** `activity_violation` registered in `/api/v1/mobile/preferences` (gated on `queue.manage`); deep link `marquee://activity` (or `marquee://media/{id}`).

### 3.3 `GET /api/v1/mobile/resolve-url?url=...` (`RequireAll(&[LibraryView])`, `ReadDb`-Only)
Powers OS Share Sheet extensions without duplicating URL parsing across Swift and Kotlin:

> [!IMPORTANT]
> **Zero-SSRF Invariant:** `resolve-url` **never** performs outbound HTTP requests to the caller-supplied `url`. It strictly parses the URL string with deterministic host/path parsers and queries local `media_external_ids` / `anime_id_mappings` plus configured metadata provider APIs (TMDB/TVDB/AniList).

Supported inputs:
- IMDb (`imdb.com/title/tt\d+`)
- TMDB (`themoviedb.org/{movie,tv}/{id}`)
- TVDB (`thetvdb.com/series/{slug}`, `thetvdb.com/movies/{slug}`, numeric `id`)
- AniList (`anilist.co/anime/{id}`) & MyAnimeList (`myanimelist.net/anime/{id}`)
- Trakt (`trakt.tv/{movies,shows}/{slug}`)
- Letterboxd (`letterboxd.com/film/{slug}`)
- Deep links (`marquee://media/{id}`, `marquee://request/{id}`, `marquee://issue/{id}`)

Response schema:

```json
{
  "matched": true,
  "source": "imdb",
  "media_type": "movie",
  "tmdb_id": 693134,
  "tvdb_id": null,
  "imdb_id": "tt15239678",
  "anilist_id": null,
  "media_item_id": "412",
  "title": "Dune: Part Two",
  "year": 2024,
  "poster_url": "/api/v1/artwork/media/412/poster?size=250&v=a1b2c3d4e5f6",
  "in_library": true,
  "targets_count": 2,
  "request_status": "available"
}
```

### 3.4 `GET /api/v1/mobile/home` (`SelfServiceRead`, `ReadDb`-Only)
Single cellular-friendly round-trip returning permission-filtered dashboard state:
- `in_flight_requests`: Caller's active requests with sanitized Time-to-Couch progress (no indexer/tracker/client fields unless `queue.view`).
- `leaving_soon`: Upcoming retention candidates (requires `library.view`).
- `upcoming_calendar`: Next 7 days of releases (requires `calendar.view`).
- `unread_notifications_count`: Unread count from `user_notifications`.
- `admin_summary: Option<{ pending_requests_count, open_issues_count, queue_active_count, queue_failed_count, health_warning_count, dead_outbox_count }>` — populated strictly according to caller's live permissions (`requests.manage`, `queue.view`, `system.settings`).

### 3.5 SSE Background Resume (`GET /api/v1/events`)
Mobile OSes suspend open sockets 15–30 seconds after backgrounding. To avoid missed events or full-screen reload storms:
- Add an instance-owned bounded ring buffer (`512` events + `boot_id: Uuid` generated on `AppRuntime` init—**zero `OnceLock` globals**) alongside the broadcast `EventBus` ([`events.rs`](../crates/marquee-core/src/events.rs)).
- Assign each emitted event a monotonic `seq: u64` and send `id: <boot_id>:<seq>` on the SSE wire.
- Honor the `Last-Event-ID` header (with `?last_event_id=` query fallback):
  - If `boot_id` matches and `seq` is still inside the ring buffer, replay missed events filtered through the caller's live `event_allowed_for_principal` + `sanitize_event_for_principal` checks before transitioning to live broadcast.
  - Otherwise (server restarted or gap `> 512`), emit `event: system.resync` (`id: <boot_id>:<head_seq>`, `data: {"resync": true, "reason": "<reason>"}`) so the client performs one clean refresh without resync loops or historical replay—strictly zero DB writes.

---

## 4. Notification Inbox, Multi-Transport E2E Push & `OutboxDispatcher` (`mobile_push/`)

### 4.1 Three Per-Device Push Transports

| Transport | Platform | Relay Required? | Privacy / Crypto | Notes |
| :--- | :--- | :--- | :--- | :--- |
| **`direct_poll`** | iOS & Android | **No** | Same direct TLS session | Always enabled. Powers the in-app **Notification Bell**, app-open catch-up, and best-effort `BGAppRefreshTask` / `WorkManager` polling on air-gapped servers (`GET /api/v1/mobile/inbox?since=...`). |
| **`unified_push`** | Android (FOSS / Play) | **No** | RFC 8291 `aes128gcm` | Marquee's `OutboxDispatcher` posts directly to the user's UnifiedPush distributor (`ntfy`, `Gotify`, `NextPush`, `Sunup`). |
| **`relay`** | iOS APNs + Live Activities & Android FCM | Optional (`metadata.getmarquee.org/push/v1/send`) | RFC 8291 `aes128gcm` (numeric-only for Live Activities) | Controlled independently from metadata via `settings.mobile.push_relay_enabled` (default `true` when relay URL is configured). Overridable via `MARQUEE_PUSH_RELAY_URL` / `MARQUEE_PUSH_RELAY_TOKEN`. |

> [!WARNING]
> **UnifiedPush SSRF Guard:** Non-admin users may only register `https://` UnifiedPush endpoints that resolve to public IP addresses via `PublicOnlyDnsResolver`. Self-hosted homelab servers (e.g., LAN/Tailscale `ntfy`) require the server Admin to explicitly allowlist their origin in `settings.mobile.unified_push_allowed_origins` so household users can never probe internal LAN services.

### 4.2 RFC 8291 (`aes128gcm`) End-to-End Encryption

Every standard notification sent over `unified_push` or `relay` is end-to-end encrypted inside `marquee-integrations/src/mobile_push/crypto.rs` using **RFC 8291** (`P-256 ECDH` + `HKDF-SHA256` + `AES-128-GCM`, `aes128gcm` content coding):
- **Pure Rust, 100% `rustls`, Zero OpenSSL:** Uses pure-Rust `p256`, `hkdf`, and `aes-gcm` crates (verified against **RFC 8291 Appendix A** test vectors).
- **Zero Third-Party Mobile Crypto Libraries:** Decrypted natively with Apple `CryptoKit` (iOS `UNNotificationServiceExtension`) and `java.security` + `javax.crypto` (Android `FirebaseMessagingService` / `UnifiedPush` receiver).
- **Plaintext Envelope (`<= 2048` UTF-8 bytes before encryption; padded/encrypted output `<= 3072` bytes):**

```json
{
  "v": 1,
  "id": 9042,
  "category": "request_pending",
  "title": "New Request: Dune: Part Two",
  "body": "Requested by Alex (4K HDR)",
  "deep_link": "marquee://request/42",
  "media_item_id": 412,
  "request_id": 42,
  "version_target_id": 81,
  "artwork_path": "/api/v1/artwork/media/412/poster?size=250&v=a1b2c3d4e5f6",
  "actions": ["approve", "decline"],
  "stage": "downloading",
  "progress_pct": 68,
  "eta_secs": 140
}
```

> **Note:** Entity IDs (`id`, `media_item_id`, `request_id`, `issue_id`, `version_target_id`) are JSON integers (`int64`), matching OpenAPI `MobileNotificationDto.id`. `stage`, `progress_pct`, and `eta_secs` are optional fields (omitted when unset) for Android 16/17 Live Updates progress notifications. Canonical category values are snake_case (`request_pending`, `request_approved`, `request_declined`, `request_available`, `issue_created`, `issue_resolved`, `download_failed`, `health_issue`, `leaving_soon`, `matchmaker_invite`, plus `test`).

### 4.3 iOS Live Activities Privacy Design (Critical Platform Invariant)

> [!CAUTION]
> Apple **ActivityKit** does **not** invoke `UNNotificationServiceExtension` for `apns-push-type: liveactivity` pushes. Therefore, the iOS app **must** start the Live Activity locally with the cached title/poster while the user is in the app, and server-side Live Activity pushes send **strictly sanitized numeric/enum state only**—never movie titles, usernames, release names, or server URLs:
> `{ "stage": "downloading", "progress_pct": 68, "eta_secs": 140 }`
> Enforced on **both** the Marquee server and the Metadata Relay ([`MOBILE_PUSH_RELAY_SPEC.md`](./MOBILE_PUSH_RELAY_SPEC.md) §2.2).

- **Throttling:** Emit a Live Activity outbox push only when `|progress_pct - last_progress_pct| >= 5`, OR `now - last_pushed_at >= 15s`, OR `stage` enters a terminal state (`available` | `failed`, sent with `event: "end"`).

### 4.4 Notification Categories, RBAC Gating & Zero-Secret Outbox

| Category | Default Audience / Required Live Permission | Action Buttons |
| :--- | :--- | :--- |
| `request_pending` | Users holding `requests.manage` | `approve`, `decline` |
| `request_approved` / `request_declined` / `request_available` | Request owner (`user_id`) | `open_media` / `watch` |
| `issue_created` | Users holding `requests.manage` | `replace_release`, `open_issue` |
| `issue_resolved` | Issue watchers (`media_issue_watchers`) | `open_media` |
| `download_failed` | Users holding `queue.view` | `open_queue` |
| `health_issue` | Users holding `system.settings` | `open_health` |
| `leaving_soon` | Users with `library.view` who watchlisted or requested the title | `keep_watchlist` |
| `matchmaker_invite` | Invited household member | `join_room` |

- **Outbox Topic:** Add `OUTBOX_TOPIC_MOBILE_PUSH = "mobile.push_send"` to [`outbox/mod.rs`](../crates/marquee-core/src/outbox/mod.rs) and include it in `is_user_pii_topic()` so dead-letter inspection requires `system.users` alongside `system.settings`.
- **Zero-Secret Outbox Payload Invariant:** `outbox_events.payload_json` holds **only opaque IDs**:
  - Alert: `{ "kind": "notification", "notification_id": 9042, "device_id": 17 }`
  - Live Activity: `{ "kind": "live_activity", "activity_id": 5, "stage": "downloading", "progress_pct": 68, "eta_secs": 140 }`
- **`MobilePushOutboxHandler`:**
  1. Loads `user_notifications` + `user_push_devices` in memory (verifying recipient `!disabled` and live category permission).
  2. Decrypts `endpoint_or_token_enc` and `e2e_auth_secret_enc` with canonical per-row AAD.
  3. Encrypts the JSON envelope with RFC 8291 and dispatches through `marquee-integrations/src/mobile_push/` (isolated `HttpResilience` key `push_relay:<origin>` so push outages never trip `tmdb_relay`/`tvdb_relay`/`relay:oauth` circuit breakers).
  4. On `410 Gone` or `404 Not Found` (`token_unregistered`), immediately deletes the stale `user_push_devices` / `user_live_activities` row and marks the outbox event done (zero retry storms).

### 4.5 Canonical `marquee://` Deep Links on Existing Channels

Add opt-in `include_mobile_deep_links: bool` (default `false` so existing web-URL links are never unexpectedly altered) on [`ntfy.rs`](../crates/marquee-integrations/src/notifications/ntfy.rs), [`pushover.rs`](../crates/marquee-integrations/src/notifications/pushover.rs), and [`gotify.rs`](../crates/marquee-integrations/src/notifications/gotify.rs) to attach native `click`/`url` actions:

| Target Screen | URI |
| :--- | :--- |
| Media Detail | `marquee://media/{media_item_id}` |
| Request Detail | `marquee://request/{request_id}` |
| Issue Detail | `marquee://issue/{issue_id}` |
| Download Queue | `marquee://queue` |
| Leaving Soon Shelf | `marquee://leaving-soon` |
| Calendar | `marquee://calendar` |
| Matchmaker Room | `marquee://matchmaker/{room_code}` |
| OIDC Native Callback | `marquee://auth/oidc/callback` |

Android package IDs: FOSS APK = `com.marquee.app.foss`, Play APK = `com.marquee.app`. Pairing deep link URI: `marquee-pair://v1?url=<percent_encoded_base_url>&code=<XXXX-XXXX>&instance_id=<uuid>`.

### 4.6 Housekeeping Job (`ALL_JOB_SPECS`)
Register `mobile_cleanup` (runs hourly) in `marquee-core/src/jobs/spec.rs`:
- Deletes expired `device_pairing_codes` (`expires_at < now - 1h`).
- Deletes expired `user_live_activities` (`expires_at < now`).
- Deletes `user_notifications` older than `30 days`.
- Deletes stale `user_push_devices` with no successful delivery or session activity for `90 days`.

---

## 5. Dual SQLite + PostgreSQL Database Schema (`m0040` & `m0041`)

Both migrations follow [`AGENTS.md`](../AGENTS.md) §2.2 & §5 rules: identical schemas on SQLite and PostgreSQL, PG-safe `VARCHAR(N)` bounds, `CHECK` constraints (zero PG-only `CREATE TYPE`), full `sqlite_rebuild.rs` index/unique/FK recreation, and populated-FK `Migrator::down()->up()` preservation.

### 5.1 `m20270109_000040_mobile_device_sessions.rs`

1. **Extend `sessions`** *(rebuilt via `sqlite_rebuild.rs` on SQLite so `CHECK`, unique indexes, and FK match Postgres 1:1)*:
   - `client_kind VARCHAR(24) NOT NULL DEFAULT 'web'` (`CHECK (client_kind IN ('web', 'mobile_ios', 'mobile_android'))`)
   - `device_name VARCHAR(128) NULL`
   - `device_model VARCHAR(128) NULL`
   - `app_version VARCHAR(32) NULL`
   - `refresh_token_hash VARCHAR(64) NULL` (unique index on non-null values)
   - `previous_refresh_token_hash VARCHAR(64) NULL`
   - `refresh_expires_at TIMESTAMPTZ NULL`
   - `last_seen_at TIMESTAMPTZ NULL`
2. **Create `device_pairing_codes`:**
   - `id BIGINT PK` (auto-increment)
   - `flow VARCHAR(24) NOT NULL` (`CHECK (flow IN ('web_qr', 'device_code'))`)
   - `code_hash VARCHAR(64) NOT NULL UNIQUE`
   - `device_secret_hash VARCHAR(64) NULL UNIQUE`
   - `user_id UUID NULL REFERENCES users(id) ON DELETE CASCADE`
   - `status VARCHAR(16) NOT NULL` (`CHECK (status IN ('pending', 'approved', 'claimed', 'denied', 'expired'))`)
   - `device_name VARCHAR(128) NULL`, `device_model VARCHAR(128) NULL`
   - `platform VARCHAR(16) NULL` (`CHECK (platform IN ('ios', 'android'))`)
   - `app_version VARCHAR(32) NULL`
   - `expires_at TIMESTAMPTZ NOT NULL`, `created_at TIMESTAMPTZ NOT NULL`
   - Indexes: `(user_id, status)`, `(expires_at)`.

### 5.2 `m20270110_000041_mobile_push_and_inbox.rs`

1. **Create `user_push_devices`** *(hard cap: `10` devices per user)*:
   - `id BIGINT PK`
   - `user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE`
   - `session_id UUID NOT NULL REFERENCES sessions(id) ON DELETE CASCADE` *(revoking session cascades push registration immediately)*
   - `platform VARCHAR(16) NOT NULL` (`CHECK (platform IN ('ios', 'android'))`)
   - `transport VARCHAR(24) NOT NULL` (`CHECK (transport IN ('direct_poll', 'unified_push', 'relay'))`)
   - `push_provider VARCHAR(24) NOT NULL` (`CHECK (push_provider IN ('none', 'unified_push', 'apns', 'fcm'))`)
   - `apns_environment VARCHAR(16) NOT NULL DEFAULT 'production'` (`CHECK (apns_environment IN ('production', 'sandbox'))`)
   - `endpoint_or_token_enc TEXT NULL` *(ChaCha20-Poly1305 AAD `"mobile_push_device:{id}"`)*
   - `e2e_p256dh_b64 VARCHAR(128) NULL` *(uncompressed P-256 public key, base64url)*
   - `e2e_auth_secret_enc TEXT NULL` *(ChaCha20-Poly1305 AAD `"mobile_push_device:{id}"`)*
   - `app_version VARCHAR(32) NULL`
   - `last_error VARCHAR(255) NULL`
   - `last_delivered_at TIMESTAMPTZ NULL`, `created_at TIMESTAMPTZ NOT NULL`, `updated_at TIMESTAMPTZ NOT NULL`
   - Indexes: `(user_id)`, `(session_id)`.
2. **Create `user_push_preferences`:**
   - `user_id UUID PK REFERENCES users(id) ON DELETE CASCADE`
   - `enabled BOOLEAN NOT NULL DEFAULT true`
   - `categories_json TEXT NOT NULL` *(per-category booleans)*
   - `quiet_hours_start_min INT NULL` (`0..=1439`), `quiet_hours_end_min INT NULL` (`0..=1439`), `quiet_hours_tz VARCHAR(64) NULL`
   - `updated_at TIMESTAMPTZ NOT NULL`
3. **Create `user_live_activities`:**
   - `id BIGINT PK`
   - `user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE`
   - `device_id BIGINT NOT NULL REFERENCES user_push_devices(id) ON DELETE CASCADE`
   - `version_target_id BIGINT NOT NULL REFERENCES version_targets(id) ON DELETE CASCADE`
   - `episode_id BIGINT NULL REFERENCES episodes(id) ON DELETE CASCADE`
   - `push_token_enc TEXT NOT NULL` *(ChaCha20-Poly1305 AAD `"mobile_live_activity:{id}"`)*
   - `last_stage VARCHAR(32) NULL`, `last_progress_pct INT NULL`, `last_pushed_at TIMESTAMPTZ NULL`
   - `expires_at TIMESTAMPTZ NOT NULL`, `created_at TIMESTAMPTZ NOT NULL`
   - Indexes: `(version_target_id, episode_id)`, `(expires_at)`.
4. **Create `user_notifications`:**
   - `id BIGINT PK`
   - `user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE`
   - `category VARCHAR(48) NOT NULL`
   - `title VARCHAR(200) NOT NULL`
   - `body VARCHAR(500) NOT NULL`
   - `deep_link VARCHAR(255) NULL`
   - `metadata_json TEXT NULL`
   - `read_at TIMESTAMPTZ NULL`, `created_at TIMESTAMPTZ NOT NULL`
   - Indexes: `(user_id, read_at, id DESC)`, `(created_at)`.

---

## 6. Zero-Escape RBAC Route Matrix, Backup/Crypto & CI Guard Parity

| Method | Path | `AuthPolicy` | DB Mode | Rate Limit |
| :--- | :--- | :--- | :--- | :--- |
| `POST` | `/api/v1/auth/device/pair` | `SessionUser` | `WriteDb` | User ops |
| `POST` | `/api/v1/auth/device/claim` | `Public` | `WriteDb` | `auth_rate_limit_middleware` |
| `POST` | `/api/v1/auth/device/code` | `Public` | `WriteDb` | `auth_rate_limit_middleware` |
| `POST` | `/api/v1/auth/device/approve` | `SessionUser` | `WriteDb` | User ops |
| `POST` | `/api/v1/auth/device/poll` | `Public` | `WriteDb` | `auth_rate_limit_middleware` |
| `POST` | `/api/v1/auth/device/login` | `Public` | `WriteDb` | `auth_rate_limit_middleware` |
| `POST` | `/api/v1/auth/device/jellyfin/login` | `Public` | `WriteDb` | `auth_rate_limit_middleware` |
| `POST` | `/api/v1/auth/device/oidc/{start,callback}` | `Public` | `WriteDb` | `auth_rate_limit_middleware` |
| `POST` | `/api/v1/auth/device/plex/{start,poll}` | `Public` | `WriteDb` | `auth_rate_limit_middleware` |
| `POST` | `/api/v1/auth/device/refresh` | `Public` | `WriteDb` | `auth_rate_limit_middleware` |
| `POST` | `/api/v1/auth/device/logout` | `SessionUser` *(incl. `DeviceSession`)* | `WriteDb` | — |
| `GET` | `/api/v1/mobile/handshake` | `Public` | `ReadDb` | — |
| `GET` | `/api/v1/mobile/resolve-url` | `RequireAll(&[LibraryView])` | `ReadDb` | — |
| `GET` | `/api/v1/mobile/home` | `SelfServiceRead` | `ReadDb` | — |
| `GET` | `/api/v1/mobile/inbox` | `SelfServiceRead` | `ReadDb` | — |
| `POST` | `/api/v1/mobile/inbox/read` | `SelfServiceSession` | `WriteDb` | — |
| `GET` | `/api/v1/mobile/devices` | `SelfServiceSession` | `ReadDb` | — |
| `POST` / `PATCH` / `DELETE` | `/api/v1/mobile/devices`, `/api/v1/mobile/devices/{id}` | `SelfServiceSession` *(owner-scoped)* | `WriteDb` | User ops |
| `POST` | `/api/v1/mobile/devices/{id}/test` | `SelfServiceSession` *(owner-scoped)* | `ReadDb` + enqueue | Tight per-device limit |
| `GET` / `PUT` | `/api/v1/mobile/preferences` | `SelfServiceSession` | `ReadDb` / `WriteDb` | — |
| `POST` / `DELETE` | `/api/v1/mobile/live-activities`, `/api/v1/mobile/live-activities/{id}` | `SelfServiceSession` *(owner-scoped + `library.view`)* | `WriteDb` | User ops |
| `GET` / `PUT` | `/api/v1/settings/mobile` | `SessionAll(&[SystemSettings])` | `ReadDb` / `WriteDb` | — |
| `POST` | `/api/v1/system/backups/{id}/{restore,stage-db-restore}` & `restore-upload` & `staged-db-restore` | **`WebSessionOnly`** *(Admin browser cookie only)* | `WriteDb` | — |

### Backup, Key Rotation & Boundary Guard Checklist
- **Key Rotation ([`key_rotation.rs`](../crates/marquee-core/src/system/backups/key_rotation.rs)):** Register `user_push_devices` (`endpoint_or_token_enc`, `e2e_auth_secret_enc`, AAD `"mobile_push_device:{id}"`) and `user_live_activities` (`push_token_enc`, AAD `"mobile_live_activity:{id}"`).
- **Settings Registry ([`settings_registry.rs`](../crates/marquee-core/src/system/backups/settings_registry.rs)):** Add `system.instance_id` (`encrypted: false`, `BackupPolicy::Include`) and `settings.mobile` (`push_relay_enabled`, `unified_push_allowed_origins`, `include_mobile_deep_links`, `encrypted: false`, `BackupPolicy::Include`).
- **Portable Backup Exclusion:** Never export ephemeral `device_pairing_codes`, `user_push_devices`, `user_live_activities`, or `sessions` into portable JSON config backups.
- **Boundary Guards ([`sidecar_boundaries.rs`](../crates/marquee-core/tests/sidecar_boundaries.rs) & [`audit-slices.tsv`](../scripts/audit-slices.tsv)):** Place `mobile_push/` in Core Kernel (`crates/marquee-core/src/mobile_push/`), wire notification/inbox creation via narrow Core hooks or service calls, allowlist `read_models/mobile.rs` (`ReadDb`-only), and map all new files into `scripts/audit-slices.tsv` (`auth:sessions-providers-and-edge`, `db:migrations-pools-and-rollups`, `core:jobs-outbox-and-integrations`, `read-models-and-ui:display-and-shell`).

---

## 7. Two-Wave Backend Implementation Roadmap

Each wave targets `<= 1,500` non-test production lines (tests excluded per [`AGENTS.md`](../AGENTS.md) §5):

- **Wave M1 — Device Sessions, Pairing, Handshake & SSE Resume:**
  - Migration `m20270109_000040_mobile_device_sessions.rs` + `sqlite_rebuild.rs` parity + populated-FK `down()`/`up()` test.
  - `AuthMethod::DeviceSession`, `mqd_`/`mqr_` single-use rotation & replay revocation, `WebSessionOnly` on backup restores.
  - QR/Code Quick Connect, direct local/Jellyfin login, cookie-free OIDC/Plex PKCE/PIN device flows.
  - `system.instance_id`, `/api/v1/mobile/{handshake,resolve-url,home}`, SSE `boot_id:seq` ring buffer (`Last-Event-ID` + `system.resync`).
  - Active Sessions device columns + Vue **Pair Mobile Device (QR)** modal in Account/Security settings.
  - Verify `rbac_zero_escape_matrix.rs`, `auth_and_session_security.rs`, `postgres_parity`, OpenAPI/TS codegen.
- **Wave M2 — Notification Inbox, RFC 8291 E2E Push & Relay Dispatch:**
  - Migration `m20270110_000041_mobile_push_and_inbox.rs` + populated-FK `down()`/`up()` test.
  - `marquee-integrations/src/mobile_push/` (pure-Rust RFC 8291 `aes128gcm` verified against Appendix A vectors, UnifiedPush client, Metadata Relay `/push/v1/send` client with isolated `push_relay:<origin>` circuit breaker).
  - `marquee-core/src/mobile_push/` (device CRUD, preferences, inbox, Live Activity registration & throttling, `MobilePushOutboxHandler`, `mobile_cleanup` job).
  - `key_rotation.rs` + `settings_registry.rs` + opt-in `marquee://` deep links on `ntfy`/`pushover`/`gotify` + Vue Mobile Push settings UI.
  - Run one cohesive dual-frontier post-feature audit (`./scripts/audit-risk-tier.sh --feature-brief <pre_wave_1_sha> --spec docs/MOBILE_API_TECH_SPEC.md`) with `"Gemini Carbon (High)"` + `"Gemini Neon (High)"`, fix findings, and stamp `Audit-Slices:`.

---

## 8. Native Companion App Contract Summary (iOS & Android Handoff)

Checklist for the follow-on SwiftUI and Jetpack Compose repositories:
1. **Networking & Homelab Reality:** Support `PUBLIC_URL` subpaths (`/marquee/api/v1/...`), dual `local_url` (Wi-Fi SSID / Tailscale) + `remote_url` failover, optional custom request headers for reverse proxies, and **TOFU SHA-256 certificate pinning** with explicit user fingerprint confirmation (never blanket `danger_accept_invalid_certs`).
2. **Secure Token Storage:** Store `mqd_` / `mqr_` tokens and the RFC 8291 P-256 private key in iOS **App Group Keychain** (shared with Share Extension, WidgetKit, and `UNNotificationServiceExtension`, respecting the ~24 MB extension RAM ceiling) and Android **Keystore-backed EncryptedSharedPreferences / DataStore**.
3. **E2E Push Decryption:** Implement RFC 8291 `aes128gcm` decryption natively via `CryptoKit` (iOS) and `java.security` + `javax.crypto` (Android). Fetch `size=250` posters for rich notifications using the stored `mqd_` Bearer token.
4. **Android Build Flavors:** Publish both Google Play (FCM + UnifiedPush) and a **FOSS / de-Googled APK** (UnifiedPush + `direct_poll`, zero GMS/FCM) on GitHub Releases / Obtainium / F-Droid.
5. **Apple App Store Review Readiness:** Position strictly as a *self-hosted personal media library & household companion*. Ship a bundled **Demo Mode** (static JSON fixtures) so App Review can test every screen without a server, and use neutral copy + public-domain/generic screenshots.
