# Marquee v2.0 — External API Reference & Usage Catalog

> **Purpose:** Single local reference for every external HTTP/RPC API Marquee v2 calls. For each API, this catalog records official documentation links, **Current Usage** (exact endpoints, auth, caching/resilience, and known gaps), **Possible Future Usage**, and **Never Use** (deprecated, retired, unsafe, or invariant-violating endpoints/patterns).
>
> **Last audited:** 2026-12-20

---

## 1. Master API Catalog

| Category | Service | Official Docs / Spec | Primary Code | Resilience / Cache | Priority Fixes |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **Media Server** | Plex (PMS / Plex.tv / Discover) | https://developer.plex.tv/pms/ | `marquee-integrations/src/media_servers/{client,plex_discovery,plex_watchlist}.rs`, `marquee-core/src/external_auth/plex.rs` | Partial (`PlexSectionCache`, Watchlist `HttpResilience`) | Unify `X-Plex-Client-Identifier`, handle `Delete`, guard `/api/users` & >2k watchlist pruning |
| **Media Server / Auth** | Jellyfin / Emby | https://github.com/jellyfin/jellyfin-sdk-typescript · https://dev.emby.media/reference/rest-api/index.html | `marquee-integrations/src/media_servers/client.rs`, `marquee-core/src/external_auth/{jellyfin,discovery}.rs` | Outbox retries on refresh; none on auth | Migrate `X-Emby-Token` / `X-Emby-Authorization` → `Authorization: MediaBrowser ...` (Jellyfin 10.11/12+) |
| **Media Server (Planned)** | Silo Media Server | https://github.com/Silo-Server/silo-server · `{base}/api/v2/docs` · `contracts/api/v2/openapi.json` | *Not yet implemented* (inbound `silo-plugin-autoscan-arr` works via `marquee-arr-v3`) | Planned (`HttpResilience` + outbox) | Build native `/api/v2/` adapter with `sa_` API key (`X-API-Key` / `Bearer`) instead of relying on Jellyfin compat port |
| **External Auth** | OpenID Connect (OIDC) | https://openid.net/specs/openid-connect-core-1_0.html · https://openid.net/specs/openid-connect-discovery-1_0.html | `marquee-core/src/external_auth/oidc.rs` | `jwks_cache` (15m), `oidc_states` (10m); no `HttpResilience` | Support `client_secret_basic`, cache discovery doc, fallback to `id_token` if userinfo fails |
| **Metadata** | TMDB v3 / v4 | https://developer.themoviedb.org/docs/getting-started | `marquee-integrations/src/metadata/tmdb/{mod,movies,tv,discover}.rs` | `HttpResilience` (25 RPS) | Validate JSON body in `test_connection` |
| **Metadata** | TheTVDB v4 | https://github.com/thetvdb/v4-api · https://api4.thetvdb.com/v4 | `marquee-integrations/src/metadata/tvdb.rs` | `HttpResilience` (15 RPS), JWT session cache | Optionally pass `?meta=translations` on `/extended` |
| **Metadata** | TVMaze | https://www.tvmaze.com/api | `marquee-integrations/src/metadata/tvmaze.rs` | `HttpResilience` (5 RPS), manual SSRF redirects | Add `?specials=1` if specials needed; parse JSON in `test_connection` |
| **Metadata** | IMDb Non-Commercial Datasets | https://developer.imdb.com/non-commercial-datasets/ | `marquee-integrations/src/metadata/imdb.rs` | Optional `HttpResilience`, ETag `304` | Switch from `factory.build` (auto-redirects) to manual SSRF-safe redirects |
| **Metadata / Lists** | MDBList | https://mdblist.docs.apiary.io/ | `marquee-integrations/src/metadata/mdblist.rs`, `marquee-integrations/src/lists/mod.rs` | `HttpResilience` (1 RPS) | Reuse pooled client (`get_or_build_no_redirects`), fix post-filter pagination offset bug, unify `unified=1` |
| **Metadata (Anime)** | AniList GraphQL | https://anilist.gitbook.io/anilist-apiv2-docs/ | `marquee-integrations/src/metadata/anime/sources.rs` | `HttpResilience` (3 RPS) | Add short-TTL cache for repeated ID/title lookups |
| **Metadata (Anime)** | Fribb `anime-lists` | https://github.com/Fribb/anime-lists | `marquee-integrations/src/metadata/anime/sources.rs` | `HttpResilience` (5 RPS), ETag `304`, in-memory `FribbIndex` | Preserve `If-None-Match` across safe redirects |
| **Metadata (Anime)** | TheXEM | https://thexem.info/home/api | `marquee-integrations/src/metadata/anime/sources.rs` | `HttpResilience` (5 RPS) | Add TTL cache for `/map/all` responses |
| **Quality Sync** | SeaDex (`releases.moe`) | https://releases.moe/ | `marquee-integrations/src/quality_sync/seadex.rs` | `HttpResilience`, Moka cache (6h TTL, 2k cap) | Clean; consider RPS gate if batch-querying |
| **Quality Sync** | GitHub REST / TRaSH / Dictionarry | https://docs.github.com/en/rest · https://trash-guides.info/ | `marquee-integrations/src/quality_sync/{bad_groups,sync/fetch}.rs` | `HttpResilience`, ETag `304` on sync | Short-circuit on GitHub `403` rate limit in `check_or_fetch_github_head_etag`; add ETag to `bad_groups` |
| **Indexers** | Newznab / Torznab / RSS | https://torznab.github.io/spec-v1.3-alpha/ | `marquee-integrations/src/indexers/client/{mod,query,xml}.rs` | Per-indexer RPM gate + `HttpResilience` | Clean |
| **Indexers** | Prowlarr API v1 | https://raw.githubusercontent.com/Prowlarr/Prowlarr/develop/src/Prowlarr.Api.V1/openapi.json | `marquee-integrations/src/indexers/prowlarr.rs` | `HttpResilience` | Decouple `/api/v1/downloadclient` error from failing entire `fetch_snapshot` |
| **Download Client** | qBittorrent WebUI API v2 | https://github.com/qbittorrent/qBittorrent/wiki/WebUI-API-(qBittorrent-4.1) | `marquee-integrations/src/downloads/qbittorrent.rs` | `SID` cookie cache (20m) + 1× 401/403 retry | Avoid clobbering unset share-limit axis with `-2`; pass `sort` on paginated `torrents/info` |
| **Download Client** | SABnzbd API | https://sabnzbd.org/wiki/advanced/api | `marquee-integrations/src/downloads/sabnzbd.rs` | None | Verify `nzo_ids` on history delete (not just `status == true`) |
| **Download Client** | NZBGet JSON-RPC | https://nzbget.com/documentation/api-reference/ | `marquee-integrations/src/downloads/nzbget.rs` | None | Large `history([false])` payload on every poll (no server-side pagination) |
| **Download Client** | Transmission RPC | https://github.com/transmission/transmission/blob/main/docs/rpc-spec.md | `marquee-integrations/src/downloads/transmission.rs` | `X-Transmission-Session-Id` cache (20m) + 1× 409 retry | Plan JSON-RPC 2.0 (`snake_case` + `X-Transmission-Rpc-Version`) for Transmission 4.1+ |
| **Download Client** | Deluge Web JSON-RPC | https://deluge.readthedocs.io/en/latest/reference/webjsonrpc.html | `marquee-integrations/src/downloads/deluge.rs` | `_session_id` cache (20m) + 1× auth retry | Re-run `web.connected`/`web.connect` if `deluged` restarts while cookie is cached |
| **Download Client** | rTorrent XML-RPC | https://rtorrent-docs.readthedocs.io/en/latest/cmd-ref.html | `marquee-integrations/src/downloads/rtorrent.rs` | None | `d.erase` does not delete local files; relocate/seed-limits unsupported |
| **Notifications** | Discord / Telegram / Pushover / Gotify / ntfy / Webhook | See §6 below | `marquee-integrations/src/notifications/client.rs` | Outbox retries + `Retry-After` | Inspect Telegram `{"ok": false}` body; optional ntfy Basic Auth |
| **Automation** | Cross-Seed Webhook | https://www.cross-seed.org/docs/reference/api | `marquee-core/src/settings/mod.rs` | Outbox retries + `Retry-After` | Allow configuring `allow_insecure_tls` or custom CA note |

---

## 2. Shared HTTP Baseline & Universal "Never Use" Rules

All outbound HTTP in Marquee v2 builds on `crates/marquee-integrations/src/http.rs` and `resilience.rs`:
- **Transport:** `rustls` only (**zero** OpenSSL / `native-tls`).
- **Timeouts:** 20s total, 10s connect by default (`http.rs:1003-1004`).
- **SSRF Protection:** `reject_cloud_metadata_url` pre-flight + `MetadataSafeDnsResolver` + `Policy::none()` redirects (`get_or_build_no_redirects`).
- **Response Size Caps:** `SMALL_MAX_RESPONSE_BYTES` (2 MiB) / `DEFAULT_MAX_RESPONSE_BYTES` (16 MiB) via `read_limited_json` / `read_limited_text`.
- **Secret Hygiene:** `e.without_url()`, `redact_url_secrets`, `redact_urls_in_text`, `redact_secrets_in_text`.

### Universal "Never Use" Rules (All Integrations)
- **Never** use `HttpClientFactory::build(...)` (which creates an unpooled client with automatic redirects) for user-configurable URLs — always use `get_or_build_no_redirects(...)` and perform manual SSRF-checked redirects only when required (e.g., TVMaze `/lookup`, Fribb).
- **Never** hold a SQLite/Postgres write transaction open across any external HTTP call.
- **Never** log raw URLs, query strings (`apikey=`, `X-Plex-Token=`), or `Authorization` headers.
- **Never** store process-global mutable HTTP/session caches (`OnceLock`) — all caches belong on `HttpClientFactory` or instance-owned service structs.

---

## 3. Media Servers & External Auth

### 3.1 Plex (PMS OpenAPI, Plex.tv Cloud API, Plex Discover Watchlist)
- **Official Docs:**
  - Plex Media Server OpenAPI: https://developer.plex.tv/pms/
  - Plex.tv OAuth / Account APIs (covered in Plex Developer Portal & community OpenAPI specs such as `plex-api-spec`)
- **Code Locations:**
  - `crates/marquee-integrations/src/media_servers/client.rs` (PMS)
  - `crates/marquee-integrations/src/media_servers/plex_discovery.rs` (Plex.tv PIN, resources, users)
  - `crates/marquee-integrations/src/media_servers/plex_watchlist.rs` (Plex Discover Watchlist)
  - `crates/marquee-core/src/external_auth/plex.rs` (Plex OAuth login & account linking)
  - `crates/marquee-core/src/media_servers.rs` & `crates/marquee-core/src/watchlist/plex_sync.rs`

#### Current Usage
- **PMS (`{base_url}`):**
  - `GET /` — Server test (`MediaContainer.friendlyName`, `version`).
  - `GET /library/sections` — List sections & `Location[].path` (60s `PlexSectionCache`).
  - `GET /library/sections/{id}/refresh?path={scan_dir}` — Targeted partial scan.
  - `GET /library/sections/all/refresh` — Full refresh / unmatched fallback (5m cooldown).
- **Plex.tv (`https://plex.tv`):**
  - `POST /api/v2/pins?strong=true` & `GET /api/v2/pins/{pin_id}?code={code}` — Strong PIN OAuth (duplicated in `plex_discovery.rs` and `external_auth/plex.rs`).
  - `GET /api/v2/resources?includeHttps=1&includeRelay=1` — Server discovery & login access check.
  - `GET /api/v2/user` — Authenticated user profile.
  - `GET /api/users` (XML) — Shared friends + `<Server machineIdentifier>`.
  - `GET /api/v2/home/users` (JSON) — Plex Home / managed users.
- **Plex Discover (`https://discover.provider.plex.tv`):**
  - `GET /library/sections/watchlist/all?includeCollections=1&includeExternalMedia=1&X-Plex-Container-Start=...&X-Plex-Container-Size=50` (4 RPS via `HttpResilience`, capped at 40 pages / 2,000 items).
  - `GET /library/metadata/{ratingKey}` — Fallback GUID lookup (up to 100 serial calls per user).
- **Known Gaps / Fixes Needed:**
  - Four inconsistent `X-Plex-Client-Identifier` values (including ephemeral UUID on restart in `media_servers.rs:167` that registers a new Plex device every restart).
  - Missing `X-Plex-Product` / `X-Plex-Version` on several `plex_discovery.rs` calls; missing `Accept: application/json` on PMS refresh calls; missing `X-Plex-Platform` / `X-Plex-Device`.
  - `refresh_plex` ignores `MediaServerEvent::Delete` (scanning a deleted folder path can miss removals).
  - `test_plex` discards `machineIdentifier` from `GET /`.
  - `plex_discovery.rs` ranks local `http://` above local `https://` (`*.plex.direct`), breaking servers with *"Secure connections: Required"*; also omits `includeIPv6=1`.
  - Watchlist >2,000 items is silently truncated and pruned on sync; `/api/v2/home/users` swallows errors silently.

#### Possible Future Usage
- `GET /identity` — Unauthenticated reachability + `machineIdentifier` check for better `401` vs offline diagnostics.
- `GET /activities` — Check active PMS scans before queueing redundant refreshes or show scan progress.
- `GET /library/sections/{sectionId}/all?includeGuids=1` — Direct PMS library availability sync.
- `PUT /library/sections/{sectionId}/emptyTrash` — **Opt-in** post-delete trash cleanup.
- `GET /status/sessions` — Active stream awareness.
- `includeGuids=1` on Discover watchlist / batched `/library/metadata/{k1},{k2},...` to eliminate serial GUID lookups.

#### Never Use
- **`GET /api/v2/friends`** — Permanently retired by Plex (`410 Gone`).
- **Legacy `plex.tv/users/sign_in.json` (username/password auth)** — Deprecated and insecure; always use PIN OAuth (`/api/v2/pins?strong=true`).
- **`force=1` on routine import scans** — Forces full metadata re-download for every item in the target scope; omit `force` (or use `0`) for normal library scans.
- **Unconditional `PUT /library/sections/{id}/emptyTrash`** — If a NAS mount temporarily drops offline, automatic trash emptying will wipe the user's Plex library metadata/watch history. Must always be opt-in.
- **Passing `X-Plex-Token` in query strings** — Always send via `X-Plex-Token` HTTP header to avoid proxy/access-log leakage.
- **`metadata.provider.plex.tv`** — Legacy watchlist domain superseded by `discover.provider.plex.tv`.

---

### 3.2 Jellyfin / Emby
- **Official Docs:**
  - Jellyfin OpenAPI / SDK: https://github.com/jellyfin/jellyfin-sdk-typescript (live Swagger UI at `{server}/api-docs/swagger/index.html`)
  - Emby REST API Reference: https://dev.emby.media/reference/rest-api/index.html
- **Code Locations:**
  - `crates/marquee-integrations/src/media_servers/client.rs:493-664`
  - `crates/marquee-core/src/external_auth/jellyfin.rs`
  - `crates/marquee-core/src/external_auth/discovery.rs:575-664`

#### Current Usage
- `GET /System/Info` (`X-Emby-Token`) — Server name & version.
- `GET /System/Info/Public` (unauthenticated) — Auth settings connection test.
- `GET /Library/VirtualFolders` (`X-Emby-Token`) — List libraries & locations.
- `POST /Library/Media/Updated` (`X-Emby-Token`) — Targeted path update (`Created`, `Modified`, `Deleted`).
- `POST /Library/Refresh` (`X-Emby-Token`) — Full library refresh fallback.
- `POST /Users/AuthenticateByName` (`X-Emby-Authorization: MediaBrowser ...`) — External auth login.
- `GET /Users` (`X-Emby-Token`) — Admin user discovery.
- **Known Gaps / Fixes Needed:**
  - Uses legacy `X-Emby-Token` and `X-Emby-Authorization` headers. Jellyfin 10.11+ deprecates these behind `EnableLegacyAuthorization` and **Jellyfin 12.0+ removes them** in favor of `Authorization: MediaBrowser Token="...", Client="Marquee", Device="Server", DeviceId="...", Version="..."`. (Emby still supports `X-Emby-Token` and `Authorization: MediaBrowser ...`.)
  - External auth calls in `jellyfin.rs` / `discovery.rs` have no `HttpResilience` or explicit per-request timeout.

#### Possible Future Usage
- `GET /Items?Recursive=true&IncludeItemTypes=Movie,Series&Fields=ProviderIds,Path` — Direct Jellyfin/Emby library availability sync.
- `GET /Sessions` — Active playback awareness.
- `GET /ScheduledTasks` — Check if a library scan task is already running.

#### Never Use
- **`?api_key=<token>` query parameter** — Deprecated/removed in modern Jellyfin and leaks API keys in server/proxy logs.
- **`X-Emby-Token` / `X-MediaBrowser-Token` / `X-Emby-Authorization` on Jellyfin 12+** — Migrate to standard `Authorization: MediaBrowser ...` header.
- **`POST /Users/AuthenticateByName` with `Password` (SHA-1/MD5 hash)** — Legacy Emby field; always use `Pw` (plaintext over HTTPS).

---

### 3.3 Silo Media Server (Planned Integration)
- **Official Docs:**
  - Main Repository: https://github.com/Silo-Server/silo-server (`contracts/api/v2/openapi.json`, `docs/libraries-api.md`, `docs/settings-api.md`)
  - Live Interactive Docs (per instance): `{base_url}/api/v2/docs` (raw OpenAPI schema at `{base_url}/api/v2/openapi.json`)
  - Official Arr Autoscan Plugin: https://github.com/Silo-Server/silo-plugin-autoscan-arr
  - Plugin SDK: https://github.com/Silo-Server/silo-plugin-sdk
- **Code Location:** *Not yet implemented in Marquee v2* (would live in `crates/marquee-integrations/src/media_servers/` as `MediaServerType::Silo`).

#### Current Usage
- **None natively.**
- **Indirect / Interim Interop:**
  - Silo's `silo-plugin-autoscan-arr` plugin can poll Marquee's `marquee-arr-v3` bridge (`/api/v3/history`) to trigger targeted Silo rescans on import/rename.
  - Silo also exposes a Jellyfin-compatibility port (commonly `:8096`), though with notable auth and admin feature limitations (see *Never Use*).

#### Possible Future Usage (Native `/api/v2/` Adapter)
- **Auth & Port:** Target Silo's primary web server port (e.g., `:8090`, **not** the Jellyfin-compat port). Authenticate using an admin API key (`sa_` prefix) via `X-API-Key: sa_...` or `Authorization: Bearer <token>` (plus optional `X-Profile-Id` for profile-scoped endpoints).
- **Connectivity & Capabilities:**
  - `GET /api/v1/health` & `GET /api/v1/ready` — Lightweight unauthenticated liveness/readiness probes.
  - `GET /api/v2/libraries/capabilities` — Admin auth check & feature detection (`realtime_monitoring`, `trickplay`, `ignore_unmatched`).
- **Library Discovery:**
  - `GET /api/v2/libraries/roots` — Paginated (`{items, page, total}`, `limit <= 200`, `page.next_cursor`, `q`, `library_id`, `state`) admin list of library root paths and sample file paths (maps cleanly to `RemoteLibraryInfo`).
  - `GET /api/v2/user/libraries` — Viewer-scoped enabled libraries (excludes admin paths/metadata).
- **Library Refresh & Async Job Tracking:**
  - `POST /api/v2/libraries/{id}/refresh-metadata` with `{"mode": "quick"}` — Returns `202 Accepted`, `Retry-After: 5`, and `Location: /api/v2/library-jobs/{job_id}` (Silo enforces a per-library PostgreSQL advisory lock to prevent overlapping refreshes).
  - `GET /api/v2/library-jobs/{job_id}` — Poll async job status (supports ETag / `If-None-Match` and `Retry-After`).
- **Diagnostics:**
  - `GET /api/v2/libraries/realtime-monitoring` (check if `inotify` watcher is already active), `GET /api/v2/libraries/unmatched-items`, `GET /api/v2/libraries/skipped-roots`, `GET /api/v2/libraries/stale-ids`.
- **External Auth / Users:** Native `/api/v2/` user/auth routes (verify exact schema in `contracts/api/v2/openapi.json` before implementing).

#### Never Use
- **Legacy `/api/v1/*` functional endpoints** — Frozen/deprecated and many return `410 Gone`; only `/api/v1/health` and `/api/v1/ready` remain supported for infrastructure probes.
- **Silo's Jellyfin-compatibility port (`:8096`) for native Silo admin or auth integration** — Misses Silo OIDC/Tailscale auth, household profile PINs, native playback plans, and `/api/v2/` async job/library contracts.
- **`mode: "full"` on routine import refreshes** — Re-scans and refreshes metadata for every matched item in the library; use `mode: "quick"` (default) for routine updates.
- **Polling `/api/v2/library-jobs/{job_id}` in a tight loop** — Always honor `Retry-After` and `ETag`/`If-None-Match`.

---

### 3.4 OpenID Connect (OIDC)
- **Official Docs:**
  - OpenID Connect Core 1.0: https://openid.net/specs/openid-connect-core-1_0.html
  - OpenID Connect Discovery 1.0: https://openid.net/specs/openid-connect-discovery-1_0.html
- **Code Location:** `crates/marquee-core/src/external_auth/oidc.rs`

#### Current Usage
- `GET {issuer}/.well-known/openid-configuration` — Discovery document (HTTPS downgrade + SSRF validated).
- `POST {token_endpoint}` — Authorization Code + PKCE (`S256`) exchange via `client_secret_post`.
- `GET {jwks_uri}` — Cached 15m (`jwks_cache`) with 1× refresh on unknown `kid`.
- `GET {userinfo_endpoint}` — `Authorization: Bearer <access_token>`.
- **Known Gaps / Fixes Needed:**
  - Only supports `client_secret_post`; some IdPs default to `client_secret_basic` (check `token_endpoint_auth_methods_supported`).
  - Discovery doc is fetched on every `oidc_start` (should cache with TTL).
  - Non-2xx from `userinfo_endpoint` fails login hard instead of optionally falling back to verified `id_token` claims.
  - No `HttpResilience` / explicit per-request timeout.

#### Possible Future Usage
- `end_session_endpoint` (RP-Initiated Logout) when logging out of Marquee.
- Back-channel / refresh token group/role re-sync.

#### Never Use
- **Implicit Flow (`response_type=id_token` / `token`)** — Deprecated by OAuth 2.1 / OIDC security BCP; always use Authorization Code + PKCE (`S256`).
- **Unsigned `alg: "none"` JWTs or skipping `iss`/`aud`/`nonce`/`exp` verification.**
- **HTTP downgrade from an HTTPS issuer** — Already blocked in `oidc.rs:125-129`; keep enforced.

---

## 4. Metadata & Import List Providers

### 4.1 TMDB (The Movie Database) API v3 / v4
- **Official Docs:** https://developer.themoviedb.org/docs/getting-started
- **Code Location:** `crates/marquee-integrations/src/metadata/tmdb/{mod,movies,tv,discover}.rs`

#### Current Usage
- Base URL: `https://api.themoviedb.org/3`; Image CDN: `https://image.tmdb.org/t/p/{w500,w1280,w185}`.
- Auth: Auto-detects v4 Bearer JWT (`Authorization: Bearer`) vs v3 query param (`?api_key=`).
- Endpoints: `/configuration`, `/find/{external_id}`, `/search/{movie,tv,multi,person}`, `/movie/{id}`, `/tv/{id}`, `/tv/{id}/season/{n}`, `/tv/{id}/episode_groups`, `/tv/episode_group/{group_id}`, `/collection/{id}`, `/person/{id}`, `/trending/{all,tv}/week`, `/discover/movie`, `/movie/upcoming`, `/{movie,tv}/{id}/recommendations`.
- Resilience: `HttpResilience` at 25 RPS, 15s timeout, no redirects.
- **Known Gaps:** `test_connection` (`/configuration`) doesn't validate the JSON body; `/trending/*/week` receives unused `region`/`include_adult` params.

#### Possible Future Usage
- `GET /discover/tv` — Richer TV discovery shelves (by network, genre, status, air dates).
- `GET /{movie,tv}/{id}/watch/providers` — Streaming availability badges in Discover.
- `GET /{movie,tv}/{id}/videos` — Official trailers in detail/request views.
- `GET /movie/changes` & `GET /tv/changes` — Incremental metadata refresh instead of polling unchanged titles.

#### Never Use
- **Passing a v3 API key in `Authorization: Bearer`** — Always returns `401 Unauthorized`; only v4 Read Access Tokens (JWTs) work as Bearer tokens.
- **TMDB v4 endpoints for catalog metadata** — v4 is strictly for user lists/account auth; v3 remains the canonical metadata API.
- **Hardcoding `/original` images in grid views** — Wastes bandwidth; keep sized CDN prefixes (`w185`, `w500`, `w1280`).

---

### 4.2 TheTVDB API v4
- **Official Docs:** https://github.com/thetvdb/v4-api · https://api4.thetvdb.com/v4
- **Code Location:** `crates/marquee-integrations/src/metadata/tvdb.rs`

#### Current Usage
- `POST /login` (`{ "apikey", "pin"? }`) → cached JWT Bearer token with single-flight `login_lock` + 1× 401 refresh.
- `GET /series/{id}/extended` — Series metadata.
- `GET /series/{id}/episodes/{season_type}[/{lang}]?page={0..49}` — Episode listings (falls back to non-lang path on 404).
- Resilience: `HttpResilience` at 15 RPS, 15s timeout, no redirects.
- **Known Gaps:** `/extended` omits `?meta=translations`, returning default-language title/overview only.

#### Possible Future Usage
- `GET /search?query=...&type=series` & `GET /search/remoteid/{imdb_id}` — Direct TVDB fallback search when TMDB lacks a TVDB mapping.
- `GET /updates?since={unix_ts}` — Incremental series/episode change detection.
- `GET /series/{id}/extended?meta=translations&short=true` — Localized metadata with smaller payloads.

#### Never Use
- **TVDB v1 / v2 / v3 endpoints (`api.thetvdb.com/v1..v3`)** — Permanently shut down.
- **Calling `POST /login` per request** — JWTs are valid for ~30 days; always reuse the cached token.

---

### 4.3 TVMaze
- **Official Docs:** https://www.tvmaze.com/api
- **Code Location:** `crates/marquee-integrations/src/metadata/tvmaze.rs`

#### Current Usage
- `GET /shows/1` (connection test), `GET /lookup/shows?imdb=...` / `?thetvdb=...` (manual SSRF-safe redirect follow up to 3 hops), `GET /singlesearch/shows?q=...`, `GET /shows/{id}/episodes`.
- Resilience: `HttpResilience` at 5 RPS, 12s timeout.
- **Known Gaps:** `/shows/{id}/episodes` omits `?specials=1`; `test_connection` doesn't parse JSON.

#### Possible Future Usage
- `GET /shows/{id}/episodes?specials=1` — Include special episodes.
- `GET /updates/shows?since=day` — Lightweight change tracking.
- `GET /schedule/web` / `GET /schedule` — Upcoming broadcast calendar enrichment.

#### Never Use
- **Sustained >20 requests per 10 seconds** — TVMaze's documented rate limit triggers `429` (our 5 RPS gate stays safely below bursts when combined with backoff, though 2 RPS is even safer for sustained bulk syncs).
- **Automatic redirect following on `/lookup/shows`** — Keep manual SSRF-checked redirect handling.

---

### 4.4 IMDb Non-Commercial Datasets
- **Official Docs:** https://developer.imdb.com/non-commercial-datasets/
- **Code Location:** `crates/marquee-integrations/src/metadata/imdb.rs`

#### Current Usage
- `GET https://datasets.imdbws.com/title.ratings.tsv.gz` — ETag `If-None-Match` (`304`), 64 MiB cap, 120s timeout, parsed on `spawn_blocking`.
- **Known Gaps:** Uses `factory.build(false, None)` (follows redirects automatically without per-hop SSRF checks).

#### Possible Future Usage
- `title.akas.tsv.gz` / `title.basics.tsv.gz` — Offline alternate-title / runtime / year lookups (very large; only if ever needed).

#### Never Use
- **Scraping `imdb.com` HTML pages** — Violates ToS, breaks frequently, and triggers anti-bot blocks. Use the official TSV datasets or TMDB/MDBList.
- **Polling more than once per day** — IMDb refreshes datasets daily; always send `If-None-Match`.

---

### 4.5 MDBList
- **Official Docs:** https://mdblist.docs.apiary.io/
- **Code Locations:** `crates/marquee-integrations/src/metadata/mdblist.rs`, `crates/marquee-integrations/src/lists/mod.rs`

#### Current Usage
- Base URL: `https://api.mdblist.com`; auth via `?apikey=<key>`.
- Endpoints: `GET /user`, `GET /lists/user`, `GET /lists/top`, `GET /lists/{id}/items`, `GET /lists/{username}/{slug}/items`, `GET /watchlist/items`, `GET /tmdb/{movie|show}/{tmdb_id}`.
- Resilience: `HttpResilience` at 1 RPS, 20s timeout.
- **Known Gaps / Bugs:**
  - `mdblist.rs:366` calls `self.http.build(false, None)` per request (defeats connection pooling + allows unguarded redirects).
  - `lists/mod.rs:142-145` advances pagination `offset` by the *post-filter* item count instead of the raw API page size, which can terminate pagination early or shift offsets.
  - Inconsistent `unified=true` vs `unified=1`.

#### Possible Future Usage
- `POST /tmdb/{movie|show}` (batch lookup, up to 200 IDs per request) — Drastically reduces daily quota burn for ratings enrichment.
- `GET /lists/search?s=...` — Let users browse/search public MDBList lists directly in the UI.
- `GET /external/lists/user` — Discover user's synced external lists.

#### Never Use
- **Uncached per-item metadata polling** — Free MDBList tiers have strict daily caps (~100–1,000 req/day); always cache responses and prefer batch endpoints.
- **Legacy v1 root query endpoint `GET /?i=tt...` when v2 `/tmdb/...` or batch endpoints exist** — Lower efficiency and tighter rate limits.

---

### 4.6 Anime Sources (AniList GraphQL, Fribb `anime-lists`, TheXEM)
- **Official Docs:**
  - AniList GraphQL: https://anilist.gitbook.io/anilist-apiv2-docs/ (`https://graphql.anilist.co`)
  - Fribb `anime-lists`: https://github.com/Fribb/anime-lists
  - TheXEM: https://thexem.info/home/api (`https://thexem.info`)
- **Code Location:** `crates/marquee-integrations/src/metadata/anime/{mod,sources,correlate,dto}.rs`

#### Current Usage
- **AniList:** `POST /` GraphQL `Media(id, type: ANIME)` and `Page { media(search, type: ANIME, sort: POPULARITY_DESC) }` (3 RPS, 12s timeout).
- **Fribb:** `GET .../anime-list-full.json` with `If-None-Match` ETag, 50 MiB streaming parse, SSRF-safe manual redirects, in-memory `FribbIndex` (5 RPS, 60s timeout).
- **TheXEM:** `GET /map/all?id={id}&origin={tvdb|anidb}` (5 RPS, 10s timeout).
- **Known Gaps:** Fribb drops `If-None-Match` on redirect hops (`sources.rs:647`); AniList and TheXEM have no TTL cache.

#### Possible Future Usage
- **AniList:** Batch `Page { media(id_in: [...]) }` queries; `airingSchedule` for anime release calendar; `relations` for sequel/prequel/OVA linking.
- **TheXEM:** `GET /map/names?origin=tvdb&id={id}` for scene/anime alias matching.

#### Never Use
- **AniList >90 req/min (and watch `X-RateLimit-Remaining` / `Retry-After`)** — AniList temporarily lowers limits during high load (sometimes 30 req/min).
- **Polling Fribb `anime-list-full.json` without ETag / `If-None-Match`** — File is multi-megabyte; always use conditional GET.

---

## 5. Indexers & Quality Sync

### 5.1 Newznab / Torznab / Torrent RSS
- **Official Docs:** https://torznab.github.io/spec-v1.3-alpha/
- **Code Location:** `crates/marquee-integrations/src/indexers/client/{mod,query,xml}.rs`

#### Current Usage
- `GET {endpoint}?t=caps[&apikey=...]` — Capabilities discovery.
- `GET {endpoint}?t={movie|tvsearch|search}[&apikey=...][&q=...][&imdbid|tmdbid|tvdbid=...][&season=...&ep=...][&cat=...][&limit=1..=500]` — 3-stage search (ID → title → generic), 15s per-request / 20s overall timeout, per-indexer RPM gate + `HttpResilience`.
- `GET {feed_url}` — Plain Torrent RSS feeds.

#### Possible Future Usage
- `t=tvsearch` / `t=movie` with `offset=` pagination for deep interactive searches.
- `t=search` with `genre=` / `year=` where advertised in `<caps>`.
- Caching `<caps>` responses per indexer (e.g., 24h TTL) to avoid re-probing.

#### Never Use
- **Sending `tt` prefix in `imdbid=`** — Newznab/Torznab spec requires numeric digits only (already stripped in `query.rs:246-248`).
- **Ignoring `<caps>` supported params** — Indexers reject or return garbage for unsupported ID params; keep checking caps before Stage 1.
- **Sending `apikey` on unauthenticated RSS feeds or logging full search URLs.**

---

### 5.2 Prowlarr API v1
- **Official Docs:** https://raw.githubusercontent.com/Prowlarr/Prowlarr/develop/src/Prowlarr.Api.V1/openapi.json
- **Code Location:** `crates/marquee-integrations/src/indexers/prowlarr.rs`

#### Current Usage
- Auth: `X-Api-Key: <api_key>` header.
- Endpoints: `GET /api/v1/system/status`, `GET /api/v1/tag`, `GET /api/v1/indexer`, `GET /api/v1/downloadclient` (`HttpResilience`, 15s timeout).
- **Known Gaps:** `fetch_snapshot` uses `try_join!` across `tag`, `indexer`, and `downloadclient` so a `/downloadclient` failure aborts the entire indexer sync.

#### Possible Future Usage
- `GET /api/v1/indexerstats` — Surface indexer health/failure/response-time telemetry in Marquee.
- `POST /api/v1/indexer/test` — Trigger upstream indexer health checks.
- `GET /api/v1/applications` — Detect whether Marquee is already registered as an Arr app in Prowlarr.

#### Never Use
- **`?apikey=` query param** — Always use the `X-Api-Key` header.
- **Mutating Prowlarr's `/api/v1/indexer/{id}` or `/api/v1/downloadclient/{id}`** — Marquee should treat Prowlarr as a read-only indexer source of truth.

---

### 5.3 SeaDex (`releases.moe`) & Quality Sync (GitHub / TRaSH / Dictionarry)
- **Official Docs:**
  - SeaDex: https://releases.moe/ (PocketBase REST API)
  - GitHub REST API: https://docs.github.com/en/rest
  - TRaSH Guides: https://trash-guides.info/
- **Code Locations:** `crates/marquee-integrations/src/quality_sync/{seadex,bad_groups,sync/fetch}.rs`

#### Current Usage
- **SeaDex:** `GET https://releases.moe/api/collections/entries/records?filter=(alID={anilist_id})&expand=trs` (Moka 6h cache, 6s timeout, `HttpResilience`).
- **GitHub / Quality Sync:** `GET https://api.github.com/repos/{owner}/{repo}/commits/{branch}` (ETag), `GET .../contents/{dir}?ref={branch}`, raw file downloads (concurrency 8), or custom `{base}/manifest.json`. Optional `Authorization: Bearer <github_token>` restricted to GitHub HTTPS hosts.
- **Bad Groups:** Direct `GET` to TRaSH JSON + Dictionarry YAML + optional custom URL.
- **Known Gaps:** `check_or_fetch_github_head_etag` swallows non-2xx/304 (e.g., `403` rate limit) instead of short-circuiting; `bad_groups.rs` has no ETag caching.

#### Possible Future Usage
- **GitHub:** `GET /repos/{owner}/{repo}/git/trees/{sha}?recursive=1` — Single API call to list all files in a repo instead of N `/contents/{dir}` calls (huge rate-limit win for unauthenticated 60 req/hr GitHub users).
- **SeaDex:** Batch filter `filter=(alID=1||alID=2||...)` when scoring multiple anime candidates.

#### Never Use
- **Sending `github_token` to non-GitHub hosts** — Keep strict host allowlist (`github.com`, `api.github.com`, `raw.githubusercontent.com`).
- **Unauthenticated GitHub polling without `If-None-Match`** — Unauthenticated limit is only 60 req/hr (`304 Not Modified` does not count against quota!).

---

## 6. Download Clients

> **Cross-cutting gap:** None of the 6 download client adapters currently wrap calls in `HttpResilience` (retries/circuit-breaker/rate-limiter). Transient network blips fail immediately until the next poll cycle.

### 6.1 qBittorrent WebUI API v2
- **Official Docs:** https://github.com/qbittorrent/qBittorrent/wiki/WebUI-API-(qBittorrent-4.1)
- **Code Location:** `crates/marquee-integrations/src/downloads/qbittorrent.rs`

#### Current Usage
- Auth: `POST /api/v2/auth/login` → `SID` cookie cached 20m + 1× 401/403 re-login (also supports unauthenticated or proxy `Authorization: Bearer`).
- Endpoints: `GET /api/v2/app/version`, `POST /api/v2/torrents/add` (sends both `paused` and `stopped` for v4/v5 compat), `GET /api/v2/torrents/info?limit=500&offset=...`, `POST /api/v2/torrents/delete`, `GET /api/v2/torrents/files`, `GET /api/v2/torrents/trackers`, `POST /api/v2/torrents/setAutoManagement`, `POST /api/v2/torrents/setLocation`, `POST /api/v2/torrents/setShareLimits`.
- **Known Gaps:**
  - `setShareLimits` sends `-2` ("use global") for any unset axis (`ratioLimit`, `seedingTimeLimit`, `inactiveSeedingTimeLimit`), clobbering existing per-torrent limits on the other axis.
  - `torrents/info` pagination omits `sort=added_on` (or `hash`), so concurrent adds/deletes can skip items across page boundaries.

#### Possible Future Usage
- `GET /api/v2/sync/maindata?rid={rid}` — Incremental delta sync instead of full `torrents/info` polling on huge (10k+) torrent libraries.
- `GET /api/v2/app/webapiVersion` — Detect v2.11+ (qBit 5.0+) cleanly for `stop`/`start` vs `pause`/`resume`.
- `GET /api/v2/torrents/categories` & `POST /api/v2/torrents/createCategory` — Auto-validate/create categories on setup.
- `POST /api/v2/torrents/addTags` / `removeTags` — Tag-based import/seed-relocation tracking.

#### Never Use
- **v1 API paths (`/query/*`, `/command/*`, `/login`)** — Removed in qBittorrent 4.1+.
- **`hashes=all` on `POST /api/v2/torrents/delete`** — Already explicitly blocked (`qbittorrent.rs:482-498`); keep enforced.
- **`POST /api/v2/torrents/pause` or `/resume` exclusively** — Removed/renamed to `/stop` and `/start` in qBittorrent 5.0 (WebUI API v2.11+).
- **Full 64-char BitTorrent v2 infohash in `hashes=`** — qBittorrent expects 40-char truncated hex hash (already handled).

---

### 6.2 SABnzbd API
- **Official Docs:** https://sabnzbd.org/wiki/advanced/api
- **Code Location:** `crates/marquee-integrations/src/downloads/sabnzbd.rs`

#### Current Usage
- `GET /api?output=json&apikey=...&mode={version|queue|history}` (history supports `limit=150` and `nzo_ids=...` in chunks of 50).
- `POST /api` — `mode=addfile` (multipart `name`), `mode=addurl`, `mode=queue&name=delete`, `mode=history&name=delete`.
- **Known Gaps:** History delete only checks `status == true` (doesn't confirm `nzo_id` was in `nzo_ids`); `apikey` is in query string on GETs (required by SABnzbd — keep strict URL redaction).

#### Possible Future Usage
- `mode=get_cats` — Validate configured category exists in SABnzbd.
- `mode=get_config&section=categories` — Auto-discover category completion directories for path mapping hints.
- `mode=queue&name=pause` / `resume` — Queue control from Marquee UI.

#### Never Use
- **`output=xml`** — Legacy; always use `output=json`.
- **`mode=history&name=delete&value=all`** — Destructive bulk history wipe.
- **`mode=fullstatus` on every poll** — Heavy diagnostic payload; stick to `mode=queue` + `mode=history`.

---

### 6.3 NZBGet JSON-RPC
- **Official Docs:** https://nzbget.com/documentation/api-reference/
- **Code Location:** `crates/marquee-integrations/src/downloads/nzbget.rs`

#### Current Usage
- `POST /jsonrpc` (JSON-RPC 1.1, optional HTTP Basic Auth): `version`, `append` (10-arg v16+ signature), `status`, `listgroups`, `history([false])`, `editqueue` (3-arg v18+ signature: `GroupFinalDelete`/`GroupDelete`, `HistoryFinalDelete`/`HistoryDelete`).
- **Known Gaps:** `history([false])` pulls the entire history list on every poll (no server-side pagination, only 16 MiB cap).

#### Possible Future Usage
- `config` — Read `DestDir` / `Category*.DestDir` to assist with remote path mapping setup.
- `pausedownload` / `resumedownload` — Queue pause/resume.

#### Never Use
- **4-argument `editqueue` signature** — Removed in NZBGet v18+.
- **`history([true])` (include hidden history)** — Pulls thousands of old hidden records unnecessarily.
- **Credentials in URL (`http://user:pass@host/jsonrpc`)** — Always use HTTP Basic Auth header.

---

### 6.4 Transmission RPC
- **Official Docs:** https://github.com/transmission/transmission/blob/main/docs/rpc-spec.md
- **Code Location:** `crates/marquee-integrations/src/downloads/transmission.rs`

#### Current Usage
- `POST /transmission/rpc` (optional Basic Auth + `X-Transmission-Session-Id` negotiated on `409`, cached 20m): `session-get`, `torrent-add`, `torrent-set` (with `<3.0` fallback without `labels`), `torrent-get`, `torrent-remove`, `torrent-set-location`.
- **Known Gaps:**
  - Uses legacy RPC envelope (`kebab-case` / `camelCase`). **Transmission 4.1+** introduces JSON-RPC 2.0 (`"jsonrpc": "2.0"`, `snake_case` keys/methods, `X-Transmission-Rpc-Version` header on `409`). Legacy mode still works for now, but future versions will require JSON-RPC 2.0 support.
  - `set_seed_limits` ignores seeding time (`seedIdleLimit`/`seedIdleMode` or time-based limits).

#### Possible Future Usage
- Detect `X-Transmission-Rpc-Version` on `409` to support Transmission 4.1+ JSON-RPC 2.0 natively.
- `torrent-get` with `ids: "recently-active"` — Incremental polling for large queues.
- `free-space` — Check destination disk space before adding/relocating.

#### Never Use
- **`torrent-remove` with empty/missing `ids`** — Can target all torrents depending on version; always pass explicit single hash.
- **Boolean `tag`/`id` in RPC envelope** — Strictly rejected in Transmission 4.1+ JSON-RPC 2.0.

---

### 6.5 Deluge Web JSON-RPC
- **Official Docs:** https://deluge.readthedocs.io/en/latest/reference/webjsonrpc.html
- **Code Location:** `crates/marquee-integrations/src/downloads/deluge.rs`

#### Current Usage
- `POST /json`: `auth.login` → `_session_id` cookie cached 20m + 1× auth-expired retry; `web.connected`, `web.get_hosts`, `web.connect`; `daemon.get_version` (fallback `daemon.info`); `core.add_torrent_{file,magnet,url}`; `label.{add,set_torrent}`; `core.set_torrent_options`; `core.get_torrents_status`; `core.get_torrent_status`; `core.remove_torrent`; `core.move_storage`.
- **Known Gaps:** If `deluged` restarts while `_session_id` is still cached in Moka, `web.connected`/`web.connect` is not re-run and `core.*` calls fail until cookie expiry. `set_seed_limits` ignores time limit; `add.tags` ignored (Label plugin is single-label).

#### Possible Future Usage
- `core.get_config_value(["download_location"])` — Path mapping hints.
- `core.get_enabled_plugins` — Check if `Label` plugin is enabled before calling `label.*` methods.

#### Never Use
- **`web.update_ui` for simple queue polling** — Heavy UI-oriented payload; stick to `core.get_torrents_status` with explicit field list.
- **Assuming `label.*` RPCs are always available** — Always keep best-effort error handling (Label is an optional plugin).

---

### 6.6 rTorrent XML-RPC
- **Official Docs:** https://rtorrent-docs.readthedocs.io/en/latest/cmd-ref.html
- **Code Location:** `crates/marquee-integrations/src/downloads/rtorrent.rs`

#### Current Usage
- `POST {base_url}` (`Content-Type: text/xml`, optional Basic Auth): `system.client_version`, `load.raw` / `load.raw_start`, `load.normal` / `load.start`, `d.multicall2`, `d.erase`, `f.multicall`.
- **Known Gaps:** `d.erase` removes the torrent from rTorrent but does **not** delete local files even when `delete_files=true`; `relocate_download` and `set_seed_limits` unsupported.

#### Possible Future Usage
- `d.directory.set` + `d.close` / `d.start` (paired with filesystem move) if rTorrent relocation is ever needed.
- `d.custom.set` for richer metadata tags without colliding with `d.custom1` (category/label).

#### Never Use
- **Deprecated `d.multicall` / `load_raw_start` (rTorrent <0.9.4 underscore syntax)** — Removed in newer rTorrent builds; keep dot-notation (`d.multicall2`, `load.raw_start`).
- **`execute2` / `execute.throw` over XML-RPC** — Arbitrary shell execution surface; never invoke OS commands via rTorrent XML-RPC.

---

## 7. Notifications & Webhooks

### 7.1 Notification Channels (`crates/marquee-integrations/src/notifications/client.rs`)
All channels run through `OutboxDispatcher` with `ClassifiedHttpError` + `Retry-After` handling, SSRF checks, and `get_or_build_no_redirects`.

| Channel | Official Docs | Current Usage | Possible Future Usage | Never Use |
| :--- | :--- | :--- | :--- | :--- |
| **Discord** | https://discord.com/developers/docs/resources/webhook | `POST <webhook_url>` with `embeds[]` (enforcing Discord char limits) & optional `username` | `thread_id` query param for forum/thread channels; `avatar_url` | Posting >10 embeds or >6,000 total embed chars; ignoring `X-RateLimit-Reset-After` / `Retry-After` |
| **Telegram** | https://core.telegram.org/bots/api | `POST {base}/bot{token}/sendMessage` (`parse_mode: "HTML"`, <=4096 chars) | `message_thread_id` (Topics); `disable_notification` for quiet events; inspect `{"ok": false}` in 2xx responses | `parse_mode: "Markdown"` (legacy v1 breaks easily on underscores); logging full `/bot<token>/` URL |
| **Pushover** | https://pushover.net/api | `POST https://api.pushover.net/1/messages.json` (`priority: -2..=1`) | `url` + `url_title` deep-link back to Marquee; `sound`; `device` targeting | `priority: 2` (emergency) without explicit `retry` (>=30s) and `expire` (<=10800s) — Pushover rejects it with `400` |
| **Gotify** | https://gotify.net/docs/apidocs | `POST {url}/message` (`X-Gotify-Key` header, `priority: 0..=10`) | `extras.client::display.contentType: "text/markdown"` and `client::notification.click.url` | Passing `?token=` in query string instead of `X-Gotify-Key` header |
| **ntfy** | https://docs.ntfy.sh/ | `POST {root_url}` JSON (`topic`, `title`, `message`, `tags`, `priority: 1..=5`, optional `Bearer` token) | `click` URL, `actions` buttons, optional HTTP Basic Auth for self-hosted ntfy | Sending non-ASCII raw headers (JSON body avoids this — keep JSON publishing) |
| **Generic Webhook** | Internal contract | `POST {url}` JSON `NotificationPayload`, `X-Marquee-Event`, optional `X-Marquee-Signature-256` HMAC-SHA256 | Configurable custom headers (redacted) | Unsigned webhooks on untrusted networks; following redirects on webhook delivery |

### 7.2 Cross-Seed Webhook
- **Official Docs:** https://www.cross-seed.org/docs/reference/api
- **Code Location:** `crates/marquee-core/src/settings/mod.rs:881-998`
- **Current Usage:** `POST <cross_seed_webhook_url>` (10s timeout, optional `X-Api-Key` header), JSON `{"path": "...", "infoHash"?: "..."}` via `CrossSeedOutboxHandler`.
- **Known Gaps:** Hardcodes `allow_insecure_tls = false`.
- **Possible Future Usage:** `POST /api/announce` or `POST /api/webhook` with `includeSingleEpisodes` / `includeNonVideos` options if needed; configurable `allow_insecure_tls`.
- **Never Use:** Passing `apikey` in query string when `X-Api-Key` header is supported (Cross-Seed v6+); calling synchronously inside the import DB transaction.

---

## 8. Prioritized Remediation Backlog (Summary)

1. **P0 — Breaking / Security / Data-Safety:**
   - **Jellyfin 10.11/12+:** Migrate `X-Emby-Token` & `X-Emby-Authorization` → `Authorization: MediaBrowser ...`.
   - **MDBList (`mdblist.rs` & `lists/mod.rs`):** Switch `self.http.build()` → `get_or_build_no_redirects()`, and fix post-filter pagination `offset` bug.
   - **IMDb (`imdb.rs`):** Replace `factory.build()` auto-redirects with manual SSRF-safe redirects.
   - **Plex Watchlist (`plex_watchlist.rs` & `plex_sync.rs`):** Detect truncation (>2,000 items) and skip pruning when truncated.
2. **P1 — Spec Compliance & Reliability:**
   - **Plex:** Single persisted `X-Plex-Client-Identifier`, unified `PlexTvClient` in `marquee-integrations` with `HttpResilience`, handle `MediaServerEvent::Delete`, capture `machineIdentifier`, add `includeIPv6=1`, surface `/api/users` & `/api/v2/home/users` errors.
   - **OIDC (`oidc.rs`):** Support `client_secret_basic`, cache discovery doc, and allow `id_token`-only fallback when `userinfo_endpoint` fails.
   - **Deluge (`deluge.rs`):** Re-check `web.connected` / `web.connect` when a cached session hits a restarted daemon.
   - **qBittorrent (`qbittorrent.rs`):** Don't overwrite unset share-limit axis with `-2`; pass `sort` on paginated `torrents/info`.
   - **Prowlarr (`prowlarr.rs`):** Don't fail full indexer sync if `/api/v1/downloadclient` errors.
   - **GitHub Quality Sync (`fetch.rs`):** Short-circuit on `403` rate limit in `check_or_fetch_github_head_etag`.
3. **P2 — Performance & Forward Compatibility:**
   - **Transmission 4.1+:** Add `X-Transmission-Rpc-Version` detection and JSON-RPC 2.0 (`snake_case`) support.
   - **Plex:** Coalesce bursty partial scans; test `includeGuids=1` / batched `/library/metadata/{k1},{k2}` on Discover.
   - **MDBList / GitHub / Anime:** Adopt MDBList batch `/tmdb/...` lookup, GitHub `/git/trees?recursive=1`, and TTL caches for AniList/TheXEM.
   - **Telegram:** Check `{"ok": false}` in 2xx responses.
