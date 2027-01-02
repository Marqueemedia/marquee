# Marquee v2.0 — External API Reference & Usage Catalog

> **Purpose:** Single local reference for every external HTTP/RPC API Marquee v2 calls. For each API, this catalog records official documentation links, **Current Usage** (exact endpoints, auth, caching/resilience, and known gaps), **Possible Future Usage**, and **Never Use** (deprecated, retired, unsafe, or invariant-violating endpoints/patterns).
>
> **Last audited:** 2026-12-22 (Import Lists Expansion W5: TMDB lists/charts/company/person/keyword, Plex Watchlist token & RSS, Letterboxd official RSS, Custom JSON & RSS feeds with per-hop SSRF & 4 MiB body caps)

---

## 1. Master API Catalog

| Category | Service | Official Docs / Spec | Primary Code | Resilience / Cache | Priority Fixes |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **Media Server** | Plex (PMS / Plex.tv / Discover) | https://developer.plex.tv/pms/ | `marquee-integrations/src/media_servers/plex/{mod,cloud,watchlist}.rs`, `marquee-core/src/external_auth/plex.rs` | `MediaServerSectionCache` (60s), Watchlist `HttpResilience` | Unified persistent `X-Plex-Client-Identifier`, `Delete` parent-dir refresh, `machineIdentifier`, `includeIPv6=1`, local HTTPS ranking (**done in Step 3**); watchlist >2k truncation guard (**done in Step 2/4**) |
| **Media Server / Auth** | Jellyfin / Emby | https://github.com/jellyfin/jellyfin-sdk-typescript · https://dev.emby.media/reference/rest-api/index.html | `marquee-integrations/src/media_servers/jellyfin.rs`, `marquee-core/src/external_auth/{jellyfin,discovery}.rs` | Outbox retries on refresh; pooled no-redirect client on auth | Migrated to `Authorization: MediaBrowser ...` (Jellyfin 10.11/12+ & Emby) (**done in Step 3**) |
| **Media Server** | Silo Media Server | https://github.com/Silo-Server/silo-server · `{base}/api/v2/docs` · `contracts/api/v2/openapi.json` | `marquee-integrations/src/media_servers/silo.rs`, `marquee-core/src/media_servers.rs` | `MediaServerSectionCache` (60s) + Outbox retries + `Retry-After` | Native `/api/v2/` adapter (`X-API-Key: sa_...`, `/api/v1/health`, `/api/v2/libraries/{capabilities,roots}`, `POST /api/v2/libraries/{id}/refresh-metadata` `mode: "quick"` + `202 Accepted`) (**done in Step 3**) |
| **External Auth** | OpenID Connect (OIDC) | https://openid.net/specs/openid-connect-core-1_0.html · https://openid.net/specs/openid-connect-discovery-1_0.html | `marquee-integrations/src/auth_providers/oidc.rs`, `marquee-core/src/external_auth/oidc.rs` | `discovery_cache` (15m), `jwks_cache` (15m), `oidc_states` (10m) | `client_secret_basic` + `client_secret_post`, discovery TTL cache, safe `id_token` fallback on transient `userinfo` errors (**done in Step 3**) |
| **Metadata** | TMDB v3 / v4 | https://developer.themoviedb.org/docs/getting-started | `marquee-integrations/src/metadata/tmdb/{mod,movies,tv,discover}.rs` | `HttpResilience` (25 RPS), ETag `304` (`http_metadata_cache`), relay mode | Canonical relay URLs + gzip, Discover `page` clamped `1..=100`, ETag `304` revalidation, optional `MARQUEE_METADATA_RELAY_TOKEN` Bearer auth |
| **Metadata** | TheTVDB v4 | https://github.com/thetvdb/v4-api · https://api4.thetvdb.com/v4 | `marquee-integrations/src/metadata/tvdb/{mod,dto,lang}.rs` | `HttpResilience` (15 RPS), 24h JWT session cache, ETag `304` (`http_metadata_cache`), relay mode | Primary TV & Anime provider (`?meta=translations`, `/search`, `/search/remoteid`, `/updates` series+episodes 15m bucketed, ETag `304`, optional `MARQUEE_METADATA_RELAY_TOKEN` Bearer auth) |
| **Metadata** | TVMaze | https://www.tvmaze.com/api | `marquee-integrations/src/metadata/tvmaze.rs` | `HttpResilience` (5 RPS), manual SSRF redirects | Add `?specials=1` if specials needed; parse JSON in `test_connection` |
| **Metadata** | IMDb Non-Commercial Datasets | https://developer.imdb.com/non-commercial-datasets/ | `marquee-integrations/src/metadata/imdb.rs` | Optional `HttpResilience`, ETag `304`, manual SSRF redirects | Pooled `get_or_build_no_redirects` + manual SSRF-safe redirects (**done in Step 4**) |
| **Metadata / Lists** | MDBList | https://mdblist.docs.apiary.io/ | `marquee-integrations/src/metadata/mdblist.rs`, `marquee-integrations/src/lists/{mod,mdblist}.rs` | `HttpResilience` (1 RPS), pooled no-redirect client | Post-filter pagination offset, pluggable `ImportListProvider`, pooled no-redirect client & `unified=1` (**done in Steps 3–4**) |
| **Lists / Watchlist** | Trakt API v2 | https://trakt.docs.apiary.io/ | `marquee-integrations/src/metadata/trakt.rs`, `marquee-integrations/src/lists/trakt.rs`, `marquee-core/src/watchlist/trakt_sync.rs`, `marquee-core/src/import_lists/trakt_oauth.rs` | `HttpResilience` (2 RPS), pooled no-redirect client, `/sync/last_activities` watermark | Device Code OAuth + 24h rotating token refresh, Charts/Custom/User import lists, personal watchlist sync + local/TMDB poster resolution |
| **Import Lists** | TMDB Lists & Charts / Plex Watchlist RSS / Letterboxd RSS / Custom JSON & RSS | https://developer.themoviedb.org/ · https://support.plex.tv/ · https://letterboxd.com/ | `marquee-integrations/src/lists/{http_fetch.rs,rss_parser/{mod,extract}.rs,tmdb.rs,plex.rs,letterboxd.rs,custom_json.rs,custom_rss.rs}`, `marquee-core/src/import_lists/` | `HttpResilience` (2–3 RPS / TMDB 25 RPS), per-hop SSRF + `MetadataSafeDnsResolver`, 4 MiB body cap | Reuses `TmdbClient` (relay-compatible) & `PlexWatchlistClient`; zero HTML scraping; encrypted `rss.plex.tv` URLs & auth headers with monotonic HTTPS/auth latching & origin/header-name anti-exfiltration guards |
| **Metadata (Anime)** | AniList GraphQL | https://anilist.gitbook.io/anilist-apiv2-docs/ | `marquee-integrations/src/metadata/anime/anilist.rs` | `HttpResilience` (3 RPS), 15m Moka TTL cache | Split out of `sources.rs` + instance-owned short-TTL Moka cache (**done in Step 4**) |
| **Metadata (Anime)** | Fribb `anime-lists` | https://github.com/Fribb/anime-lists | `marquee-integrations/src/metadata/anime/fribb.rs` | `HttpResilience` (5 RPS), ETag `304`, in-memory `FribbIndex` | Split out of `sources.rs` + preserved `If-None-Match` across safe redirects (**done in Step 4**) |
| **Metadata (Anime)** | TheXEM | https://thexem.info/home/api | `marquee-integrations/src/metadata/anime/xem.rs` | `HttpResilience` (5 RPS), 15m Moka TTL cache | Split out of `sources.rs` + instance-owned short-TTL Moka cache (**done in Step 4**) |
| **Quality Sync** | SeaDex (`releases.moe`) | https://releases.moe/ | `marquee-integrations/src/quality_sync/seadex.rs` | `HttpResilience`, Moka cache (6h TTL, 2k cap) | Clean; consider RPS gate if batch-querying |
| **Quality Sync** | GitHub REST / TRaSH / Dictionarry | https://docs.github.com/en/rest · https://trash-guides.info/ | `marquee-integrations/src/quality_sync/{bad_groups,sync/fetch,sync/mapper/{mod,trash,profilarr}}.rs` | `HttpResilience`, ETag `304` on sync & bad_groups | Short-circuit GitHub `403`/`429` rate limit, `bad_groups` ETag `304`, split `mapper/{mod,trash,profilarr}.rs` (**done in Step 4**) |
| **Indexers** | Newznab / Torznab / RSS | https://torznab.github.io/spec-v1.3-alpha/ | `marquee-integrations/src/indexers/client/{mod,query,xml}.rs` | Per-indexer RPM gate + `HttpResilience` | Clean |
| **Indexers** | Prowlarr API v1 | https://raw.githubusercontent.com/Prowlarr/Prowlarr/develop/src/Prowlarr.Api.V1/openapi.json | `marquee-integrations/src/indexers/prowlarr/` | `HttpResilience` | Indexers/tags/caps sync only (download-client sync retired — Prowlarr masks client secrets as `"********"`) |
| **Migration** | Sonarr v3/v4 & Radarr v3/v4/v5 API v3 | https://sonarr.tv/docs/api/ · https://radarr.video/docs/api/ | `marquee-integrations/src/arr_import/` | `HttpResilience`, no-redirect, `reject_cloud_metadata_url` | Read-only live migration client (`GET /api/v3/{system/status,rootfolder,tag,qualitydefinition,customformat,qualityprofile,delayprofile,releaseprofile,remotepathmapping,config/*,movie,series,episode,episodefile,collection,exclusions,importlistexclusion,blocklist,downloadclient,indexer,notification,importlist,history}`); blocks redirects, redacts one-shot `X-Api-Key`, detects `********` masked secrets & Prowlarr proxies, bounds responses to 64 MiB bulk / 40 blocklist & history pages, and reuses `quality_sync::convert_arr_cf_specs` |
| **Download Client** | qBittorrent WebUI API v2 | https://github.com/qbittorrent/qBittorrent/wiki/WebUI-API-(qBittorrent-4.1) | `marquee-integrations/src/downloads/qbittorrent.rs` | `SID` cookie cache (20m) + 1× 401/403 retry | Preserves unset share-limit axis + `sort=added_on` on paginated `torrents/info` (**done in Step 4**) |
| **Download Client** | SABnzbd API | https://sabnzbd.org/wiki/advanced/api | `marquee-integrations/src/downloads/sabnzbd.rs` | None | Verifies `nzo_ids` on history delete (**done in Step 4**) |
| **Download Client** | NZBGet JSON-RPC | https://nzbget.com/documentation/api-reference/ | `marquee-integrations/src/downloads/nzbget.rs` | None | Large `history([false])` payload on every poll (no server-side pagination) |
| **Download Client** | Transmission RPC | https://github.com/transmission/transmission/blob/main/docs/rpc-spec.md | `marquee-integrations/src/downloads/transmission.rs` | `X-Transmission-Session-Id` cache (20m) + 1× 409 retry | Detects `X-Transmission-Rpc-Version` header (**done in Step 4**); full JSON-RPC 2.0 mode planned when Transmission 4.1+ drops legacy RPC |
| **Download Client** | Deluge Web JSON-RPC | https://deluge.readthedocs.io/en/latest/reference/webjsonrpc.html | `marquee-integrations/src/downloads/deluge.rs` | `_session_id` cache (20m) + 1× auth/daemon reconnect retry | Auto-reconnects via `web.connected`/`web.connect` on restarted `deluged` (**done in Step 4**) |
| **Download Client** | rTorrent XML-RPC | https://rtorrent-docs.readthedocs.io/en/latest/cmd-ref.html | `marquee-integrations/src/downloads/rtorrent.rs` | None | `d.erase` does not delete local files; relocate/seed-limits unsupported |
| **Notifications** | Discord / Email / Telegram / Pushover / Gotify / ntfy / Webhook / Apprise / Custom Script | See §7 below | `marquee-integrations/src/notifications/{mod,discord,email,ntfy,gotify,pushover,telegram,webhook,apprise,custom_script}.rs` | Outbox retries + `Retry-After` | Split into per-channel files + `NotificationChannelCapabilities` + Telegram `{"ok": false}` check + ntfy Basic Auth + Email channel + Apprise stateless/stateful + hardened Custom Script local hook |
| **Email (SMTP)** | Outbound SMTP (`STARTTLS` / SMTPS / Plaintext) | RFC 5321 · RFC 5322 · https://docs.rs/lettre | `marquee-integrations/src/email/{mod,templates}.rs`, `marquee-core/src/{settings/email,notifications/email_outbox,invites/email}.rs` | Outbox retries (permanent 5xx vs transient 4xx) | 100% `rustls` (`aws-lc-rs`), cloud-metadata hostname + resolved-IP connect anti-SSRF (no DNS-rebinding TOCTOU), CRLF header sanitization, `Zeroize` drop + error redaction |
| **Automation** | Cross-Seed Webhook | https://www.cross-seed.org/docs/reference/api | `marquee-integrations/src/cross_seed.rs`, `marquee-core/src/importer/cross_seed.rs` | Outbox retries + `Retry-After` | Implemented `cross_seed_allow_insecure_tls` with origin/TLS-downgrade secret binding and Cross-Seed v6 mutually exclusive payloads (see §7.3) |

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
  - `crates/marquee-integrations/src/media_servers/plex/mod.rs` (`PlexMediaServerClient`)
  - `crates/marquee-integrations/src/media_servers/plex/cloud.rs` (`PlexTvClient`, `PlexDiscoveryStore`, PIN, resources, users)
  - `crates/marquee-integrations/src/media_servers/plex/watchlist.rs` (`PlexWatchlistClient`)
  - `crates/marquee-core/src/external_auth/plex.rs` (Plex OAuth login & account linking orchestrator)
  - `crates/marquee-core/src/media_servers.rs` & `crates/marquee-core/src/watchlist/plex_sync.rs`

#### Current Usage
- **PMS (`{base_url}`):**
  - `GET /` — Server test (`MediaContainer.friendlyName`, `version`, and `machineIdentifier` persisted to `media_servers.machine_id`); probes unauthenticated `GET /identity` on `401`/`403` for clearer diagnostics.
  - `GET /library/sections` — List sections & `Location[].path` (60s `MediaServerSectionCache`).
  - `GET /library/sections/{id}/refresh?path={scan_dir}` — Targeted partial scan; for `MediaServerEvent::Delete`, steps up to the parent directory (bounded by the matched section root) so Plex detects removed folders.
  - `GET /library/sections/all/refresh` — Full refresh / unmatched fallback (5m cooldown).
- **Plex.tv (`https://plex.tv`):**
  - `POST /api/v2/pins?strong=true` & `GET /api/v2/pins/{pin_id}?code={code}` — Unified strong PIN OAuth inside `PlexTvClient`, sharing the instance's single DB-persisted `auth.plex_client_id` (`ConfigStore::get_or_create_instance_client_id`) and full `X-Plex-*` + `Accept: application/json` headers.
  - `GET /api/v2/resources?includeHttps=1&includeRelay=1&includeIPv6=1` — Server discovery & login access check (ranks local `https://` above local `http://`, then remote non-relay, then relay).
  - `GET /api/v2/user` — Authenticated user profile.
  - `GET /api/users` (XML) & `GET /api/v2/home/users` (JSON) — Shared friends + Plex Home / managed users with surfaced warning logs on non-2xx/parse errors.
- **Plex Discover (`https://discover.provider.plex.tv`) & Watchlist RSS (`https://rss.plex.tv`):**
  - `GET /library/sections/watchlist/all?includeCollections=1&includeExternalMedia=1&X-Plex-Container-Start=...&X-Plex-Container-Size=50` (4 RPS via `HttpResilience`, capped at 40 pages / 2,000 items) — shared by both per-user `watchlist/plex_sync.rs` and system-wide `lists/plex.rs` (`token` mode).
  - `GET /library/metadata/{ratingKey}` — Fallback GUID lookup (up to 100 serial calls per user watchlist; capped at 25 per system import list sync).
  - `GET https://rss.plex.tv/{secret_token}` (`lists/plex.rs` `rss` mode) — Official Plex Watchlist RSS feed parsed via shared `quick-xml` `lists/rss_parser.rs` (2 RPS, strict `https://` + `rss.plex.tv` host allowlist, 4 MiB body cap). Because the URL embeds a secret path token, the full URL is stored **strictly encrypted** in `import_lists.secret_enc` (rejected inside plaintext `config_json`) and path segments on `rss.plex.tv` are scrubbed by `redact_url_secrets`.
- **Remaining Gaps:**
  - Watchlist >2,000 items truncation guard before pruning (**completed** — `PlexWatchlistFetchResult.truncated` skips pruning cleanly in `watchlist/plex_sync.rs`).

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
- **Passing `X-Plex-Token` in query strings or storing `https://rss.plex.tv/<token>` in plaintext `config_json`** — Always send `X-Plex-Token` via HTTP header and store Plex Watchlist RSS URLs strictly in encrypted `secret_enc` (never log unredacted).
- **`metadata.provider.plex.tv`** — Legacy watchlist domain superseded by `discover.provider.plex.tv`.

---

### 3.2 Jellyfin / Emby
- **Official Docs:**
  - Jellyfin OpenAPI / SDK: https://github.com/jellyfin/jellyfin-sdk-typescript (live Swagger UI at `{server}/api-docs/swagger/index.html`)
  - Emby REST API Reference: https://dev.emby.media/reference/rest-api/index.html
- **Code Locations:**
  - `crates/marquee-integrations/src/media_servers/jellyfin.rs` (`JellyfinMediaServerClient`, `JellyfinAuthClient`)
  - `crates/marquee-core/src/external_auth/jellyfin.rs` & `crates/marquee-core/src/external_auth/discovery.rs`

#### Current Usage
- All authenticated requests send the modern Jellyfin 10.11/12+ & Emby header `Authorization: MediaBrowser Client="Marquee", Device="Server", DeviceId="<auth.plex_client_id>", Version="<pkg>", Token="<token>"` (never legacy `X-Emby-Token` / `X-Emby-Authorization` or `?api_key=`).
- `GET /System/Info` — Server name, version, and `Id` (persisted to `media_servers.machine_id`).
- `GET /System/Info/Public` (unauthenticated) — Auth settings connection test.
- `GET /Library/VirtualFolders` — List libraries & locations.
- `POST /Library/Media/Updated` — Targeted path update (`Created`, `Modified`, `Deleted`).
- `POST /Library/Refresh` — Full library refresh fallback.
- `POST /Users/AuthenticateByName` — External auth login (`Username` + `Pw`).
- `GET /Users` — Admin user discovery (`is_administrator`, `is_disabled`).

#### Possible Future Usage
- `GET /Items?Recursive=true&IncludeItemTypes=Movie,Series&Fields=ProviderIds,Path` — Direct Jellyfin/Emby library availability sync.
- `GET /Sessions` — Active playback awareness.
- `GET /ScheduledTasks` — Check if a library scan task is already running.

#### Never Use
- **`?api_key=<token>` query parameter** — Deprecated/removed in modern Jellyfin and leaks API keys in server/proxy logs.
- **`X-Emby-Token` / `X-MediaBrowser-Token` / `X-Emby-Authorization` on Jellyfin 12+** — Migrate to standard `Authorization: MediaBrowser ...` header.
- **`POST /Users/AuthenticateByName` with `Password` (SHA-1/MD5 hash)** — Legacy Emby field; always use `Pw` (plaintext over HTTPS).

---

### 3.3 Silo Media Server
- **Official Docs:**
  - Main Repository: https://github.com/Silo-Server/silo-server (`contracts/api/v2/openapi.json`, `docs/libraries-api.md`, `docs/settings-api.md`)
  - Live Interactive Docs (per instance): `{base_url}/api/v2/docs` (raw OpenAPI schema at `{base_url}/api/v2/openapi.json`)
  - Official Arr Autoscan Plugin: https://github.com/Silo-Server/silo-plugin-autoscan-arr
  - Plugin SDK: https://github.com/Silo-Server/silo-plugin-sdk
- **Code Locations:**
  - `crates/marquee-integrations/src/media_servers/silo.rs` (`SiloMediaServerClient` implementing `MediaServerClient` for `MediaServerType::Silo`)
  - `crates/marquee-core/src/media_servers.rs` & `ui/src/lib/integrationDescriptors.ts`

#### Current Usage (Native `/api/v2/` Adapter)
- **Auth & Port:** Targets Silo's primary web server port (default `:8090`, never the Jellyfin-compat `:8096` port) with an admin API key (`sa_` prefix) sent via `X-API-Key`.
- `GET /api/v1/health` — Lightweight unauthenticated liveness/version/name probe (the only supported `/api/v1/` infrastructure route).
- `GET /api/v2/libraries/capabilities` — Admin auth check & feature detection.
- `GET /api/v2/libraries/roots?limit=200` — Cursor-paginated (`page.next_cursor` / `page.has_more`) library root discovery cached in `MediaServerSectionCache` (60s TTL).
- `POST /api/v2/libraries/{id}/refresh-metadata` with `{"mode": "quick"}` — Targeted library refresh (matching longest root prefix after applying path mappings) and full refresh across all roots; treats `202 Accepted` (logging `Location` / `Retry-After`) as success.

#### Possible Future Usage
- `GET /api/v2/library-jobs/{job_id}` — Async job polling honoring `Retry-After` and `ETag` / `If-None-Match`.
- `GET /api/v2/libraries/realtime-monitoring` (skip redundant refreshes when `inotify` is active), `unmatched-items`, `skipped-roots`, `stale-ids`.
- Native `/api/v2/` user/auth routes (verify exact schema in `contracts/api/v2/openapi.json` before implementing).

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
- **Code Locations:**
  - `crates/marquee-integrations/src/auth_providers/oidc.rs` (`OidcHttpClient`)
  - `crates/marquee-core/src/external_auth/oidc.rs` (PKCE, JWT verification, claim/group-to-role orchestration)

#### Current Usage
- `GET {issuer}/.well-known/openid-configuration` — Cached 15m (`discovery_cache`, invalidated on auth settings update), HTTPS downgrade + SSRF validated.
- `POST {token_endpoint}` — Authorization Code + PKCE (`S256`) exchange supporting both `client_secret_basic` and `client_secret_post` selected from `token_endpoint_auth_methods_supported`.
- `GET {jwks_uri}` — Cached 15m (`jwks_cache`) with 1× refresh on unknown `kid`.
- `GET {userinfo_endpoint}` — `Authorization: Bearer <access_token>`; fails closed on `401`/`403` and `sub` mismatch, while safely falling back to verified `id_token` claims on transient `5xx`/transport failures.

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
- **Code Location:** `crates/marquee-integrations/src/metadata/tmdb/{mod,movies,tv,discover,v4,dto,tests}.rs`

#### Current Usage
- Base URL: `https://api.themoviedb.org/3` (or built-in Marquee Metadata Relay `{relay}/3` / self-hosted mirror); Image CDN: `https://image.tmdb.org/t/p/{w500,w1280,w185}`.
- Auth: Auto-detects v4 Bearer JWT (`Authorization: Bearer`) vs v3 query param (`?api_key=`), or relay mode (`TmdbClient::new_relay`, which refuses `api.themoviedb.org`, sends zero credentials to the public relay, and optionally attaches `Authorization: Bearer` from `MARQUEE_METADATA_RELAY_TOKEN` exclusively for the built-in `MARQUEE_METADATA_RELAY_URL` when running a private self-hosted relay). All requests send `Accept: application/json` and `Accept-Encoding: gzip`, sort query parameters and `append_to_response` tokens alphabetically, normalize BCP-47 `language` / uppercase `region` / lowercased single-space `query`, clamp Discover `page` to `1..=100`, and omit default `page=1` and `include_adult=false` for Cloudflare Tier-0 edge caching.
- Conditional Caching (`ETag` / `304`): `MetadataRefreshJobHandler` persists response `ETag`s per `(tmdb_id, language, region, base_url_hash)` in `http_metadata_cache` (30-day TTL) and sends `If-None-Match` on subsequent scheduled refreshes (`movie_details_conditional`), skipping JSON parsing and DB writes on `304 Not Modified`. Manual refreshes remain unconditional.
- Endpoints: `/configuration` (validated JSON object rejecting `{"success": false}` in `test_connection`), `/find/{external_id}` (supports `imdb_id` and `tvdb_id`), `/search/{movie,tv,multi,person}`, `/movie/{id}` (includes `images` + `include_image_language` for raster PNG clearlogos in direct API-key mode only; relay mode preserves canonical query string), `/tv/{id}` (`episode_run_time` falling back to `last_episode_to_air.runtime` / `next_episode_to_air.runtime`; includes `images` clearlogos in direct mode only), `/tv/{id}/season/{n}`, `/tv/{id}/episode_groups`, `/tv/episode_group/{group_id}`, `/collection/{id}`, `/person/{id}`, `/trending/{all,tv}/week` (`language`, `page` only), `/list/{id}` (paginated public TMDB v3 lists for `tmdb` import lists; omits default `page=1`), `/movie/{popular,upcoming,top_rated,now_playing}` (`language`, `region`, `page>1`), `/tv/{popular,top_rated,on_the_air,airing_today}` (`language`, `page>1` only), `/discover/{movie,tv}` (`with_release_type=2|3` for theaters, `4` digital, `5` physical; `with_companies={id}` & `with_keywords={id}` sorted by `popularity.desc` for `tmdb` import lists), `/{movie,tv}/{id}/recommendations`.
- Resilience: `HttpResilience` at 6 RPS on `tmdb_relay` / 25 RPS direct, 15s timeout, no redirects. Circuit breaker keys include `provider_label:origin` so TMDB `/3` and TVDB `/v4` sharing a relay origin fail independently. Non-2xx responses return `ClassifiedHttpError::from_status_and_headers`; blank search queries short-circuit without network calls; `tv_episode_groups` treats `404` as `None`.
- **Role:** Primary metadata provider for Movies, Discover, Collections, and unified People/Credits (non-fatal TMDB credits/ratings backfill for TVDB-primary TV & Anime).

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
- **Code Location:** `crates/marquee-integrations/src/metadata/tvdb/{mod,series,episodes,search,dto,lang,tests}.rs`

#### Current Usage
- **Role:** First-class primary metadata and episode authority for TV Series & Anime whenever configured via built-in Marquee Metadata Relay (`{relay}/v4`), custom mirror, or personal TVDB v4 API key.
- Auth:
  - Direct mode: `POST /login` (`{ "apikey", "pin"? }`) → 24h `HttpClientFactory::long_session_cache` JWT Bearer token with shared instance-owned `HttpClientFactory::long_session_lock` + compare-and-invalidate 401 refresh.
  - Relay mode (`TvdbClient::new_relay`, refuses normalized `api4.thetvdb.com` host): sends zero credentials to the public relay, optionally attaches `Authorization: Bearer` from `MARQUEE_METADATA_RELAY_TOKEN` exclusively for the built-in `MARQUEE_METADATA_RELAY_URL` on private self-hosted deployments, never calls `POST /login`, and verifies connectivity via `GET /languages` (`mode: "relay"`).
- Conditional Caching (`ETag` / `304`): `MetadataRefreshJobHandler` persists weak/strong `ETag`s per `(tvdb_id, prefs, base_url_hash)` for `/series/{id}/extended?meta=translations` and single-page `/series/{id}/episodes/{season_type}[/{lang}]?page=0` in `http_metadata_cache` (30-day TTL), skipping full TVDB/TMDB/TVMaze/DB sync when both return `304 Not Modified`. Manual refreshes remain unconditional.
- `GET /series/{id}/extended?meta=translations` — Localized series title/overview (`bcp47_to_tvdb_lang`, including TVDB's dedicated `"pt"` for `pt-BR` and `"zhtw"` for Traditional Chinese, respecting `prefer_english_titles`), normalized lowercase status (`continuing`/`ended`/`announced`), artwork selection (poster type `2`, backdrop type `3`, banner type `1`, clearlogo type `23`, season posters type `7` aligned to `defaultSeasonType`), genres, network, runtime, content rating (`iso2_to_tvdb_country`), air schedule, seasons, translation aliases, and cross-provider `remoteIds` (IMDb + slug-tolerant TMDB parsing). All requests send `Accept: application/json`.
- `GET /series/{id}/episodes/{season_type}[/{lang}]?page={0..49}` — Episode listings supporting `"default"` (`tvdb_aired`) and `"absolute"` (`EpisodeOrdering::Absolute`) via `series_episodes_in_language_conditional_with_meta` (returning `TvdbEpisodesFetch { episodes, truncated }`), honoring `prefer_english_titles` on episode routes, falling back to unlocalized `/episodes/{season_type}` on `404`/empty responses, falling back to `season=1` when `absolute` episodes omit `seasonNumber`, and backfilling missing `title`/`overview` fields only for aired episodes so future TBA rows do not disable ETag caching. Truncated fetches clear the cached ETag and disable destructive pruning.
- `GET /search?query=...&type=series` & `GET /search/remoteid/{id}` — Primary TV/Anime search (including alias expansion in scanner scoring) and IMDb/TMDB cross-ID lookup. Because TVDB's `/search/remoteid/{numeric}` matches across multiple numeric providers (TMDB, TVMaze, Zap2it, etc.), `find_all_series_by_remote_id` returns all deduplicated `series` candidates and numeric TMDB cross-lookups verify up to 5 candidates against `series_extended(hit.tvdb_id).tmdb_id == Some(tmdb_id)` before acceptance.
- `GET /updates?page={0..}&since={unix_ts}&type={series|episodes}` — Incremental change detection cursor in `MetadataRefreshJobHandler` (`http_cache` key `tvdb:last_updates_sync_unix`, quantized down to 15-minute UTC boundaries for relay CDN cache sharing), using `updates_by_type_page` / `series_updates_page` / `episode_updates_page` (`record_id: i64`, `truncated: bool`). The cursor advances only when both `series` and `episodes` sweeps succeed uncancelled, untruncated, and with no boosted-item failures. All TVDB requests send `Accept: application/json` + `Accept-Encoding: gzip`, sort query params alphabetically, and lowercase/collapse search queries.
- Resilience: `HttpResilience` at 6 RPS on `tvdb_relay` / 15 RPS direct, 15s timeout, no redirects; circuit breaker isolated by `provider_label:origin` (`tvdb_relay` vs `tmdb_relay`). Relay `test_connection` verifies `status != "failure"`.

#### Possible Future Usage
- `GET /series/{id}/episodes/dvd[/{lang}]` / `official` — Support DVD and Official episode ordering variants when user-configurable TVDB ordering modes expand beyond `tvdb_aired` and `absolute`.
- `GET /series/{id}/artworks` — Dedicated fanart/clearlogo artwork selection for richer UI headers.

#### Never Use
- **TVDB v1 / v2 / v3 endpoints (`api.thetvdb.com/v1..v3`)** — Permanently shut down.
- **Calling `POST /login` per request or holding per-client login locks** — JWTs are valid for ~30 days; always reuse the cached token via `HttpClientFactory::long_session_cache` + `long_session_lock` (or rely on the relay's server-side JWT).
- **Trusting numeric `/search/remoteid/{tmdb_id}` without verifying `remoteIds`** — TVDB searches numeric IDs across unrelated providers; always confirm `series_extended.tmdb_id == Some(tmdb_id)` before binding a TMDB ID.
- **Exposing `POST /v4/login` or forwarding user credentials through a public relay** — Relays authenticate upstream with their own server-side key only.

---

### 4.3 TVMaze
- **Official Docs:** https://www.tvmaze.com/api
- **Code Location:** `crates/marquee-integrations/src/metadata/tvmaze.rs`

#### Current Usage
- `GET /shows/1` (connection test, deserializing `TvMazeShowResponse`), `GET /lookup/shows?imdb=...` / `?thetvdb=...` (manual redirect follow up to 3 hops guarded by `validate_redirect_target`, blocking `https→http` downgrades, embedded credentials, control chars, and private IP pivots), `GET /singlesearch/shows?q=...`, `GET /shows/{id}/episodes`.
- Resilience: `HttpResilience` at 2 RPS, 12s timeout; non-2xx responses return `ClassifiedHttpError`.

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
- `GET https://datasets.imdbws.com/title.ratings.tsv.gz` — ETag `If-None-Match` (`304`), 64 MiB cap, 120s timeout, manual redirects validated by `validate_redirect_target` and `reject_url_credentials`, `.without_url()` fallback error sanitization, `ClassifiedHttpError` on non-2xx, and zero-alloc ASCII fast-path parsing (`parse_ratings_reader`) on `spawn_blocking` with uppercase target ID normalization.

#### Possible Future Usage
- `title.akas.tsv.gz` / `title.basics.tsv.gz` — Offline alternate-title / runtime / year lookups (very large; only if ever needed).

#### Never Use
- **Scraping `imdb.com` HTML pages** — Violates ToS, breaks frequently, and triggers anti-bot blocks. Use the official TSV datasets or TMDB/MDBList.
- **Polling more than once per day** — IMDb refreshes datasets daily; always send `If-None-Match`.

---

### 4.5 MDBList
- **Official Docs:** https://mdblist.docs.apiary.io/
- **Code Locations:** `crates/marquee-integrations/src/metadata/mdblist/{mod,dto,tests}.rs`, `crates/marquee-integrations/src/lists/mod.rs`

#### Current Usage
- Base URL: `https://api.mdblist.com`; auth via `?apikey=<key>` or OAuth Bearer (`strip_bearer_prefix` in `new_oauth_bearer`).
- **Scope:** Strictly used for **import lists and per-user account sync** (`/api/v1/account/mdblist/sync`). Global catalog MDBList ratings (`catalog/mdblist_ratings.rs`, `POST /api/v1/settings/metadata/mdblist-ratings/sync`, `MdbListMediaInfo`, `get_media_info`) have been retired; `MetadataSettings.{mdblist_ratings_sync_enabled, mdblist_ratings_ttl_days}` remain as deprecated no-op serde fields for backup/UI compatibility.
- Endpoints: `GET /user`, `GET /lists/user`, `GET /lists/top`, `GET /lists/{id}/items`, `GET /lists/{username}/{slug}/items` (rejecting `.`, `..`, and control chars in `parse_mdblist_target`), `GET /watchlist/items`. Retains `tvdb_id`-only list items and deserializes null `movies`/`shows` arrays cleanly.
- Resilience: `HttpResilience` at 1 RPS, 20s timeout; transport errors preserve `SsrfBlockedError`/`CircuitBreakerOpenError` chains and call `redact_secrets_in_text`.

#### Possible Future Usage
- `POST /tmdb/{movie|show}` (batch lookup, up to 200 IDs per request) — Drastically reduces daily quota burn for ratings enrichment.
- `GET /lists/search?s=...` — Let users browse/search public MDBList lists directly in the UI.
- `GET /external/lists/user` — Discover user's synced external lists.

#### Never Use
- **Uncached per-item metadata polling** — Free MDBList tiers have strict daily caps (~100–1,000 req/day); always cache responses and prefer batch endpoints.
- **Legacy v1 root query endpoint `GET /?i=tt...` when v2 `/tmdb/...` or batch endpoints exist** — Lower efficiency and tighter rate limits.

---

### 4.6 Trakt API v2
- **Official Docs:** https://trakt.docs.apiary.io/
- **Code Locations:**
  - `crates/marquee-integrations/src/metadata/trakt.rs` (`TraktClient`)
  - `crates/marquee-integrations/src/lists/trakt.rs` (`TraktImportConfig`, `TraktImportListProvider`)
  - `crates/marquee-core/src/import_lists/trakt_oauth.rs` (Import List Device Code OAuth, server-side grant cache, 24h refresh/rotation, list browsing)
  - `crates/marquee-core/src/watchlist/trakt_sync.rs` (Per-user Watchlist Device Code OAuth, `user_watchlist_links`, `/sync/last_activities`, auto-request)

#### Current Usage
- Base URL: `https://api.trakt.tv`; required headers on every call: `trakt-api-version: 2`, `trakt-api-key: <client_id>`, `User-Agent: Marquee/<ver>`, plus `Authorization: Bearer <access_token>` for OAuth endpoints.
- **OAuth Device Code Flow & 24h Refresh:** `POST /oauth/device/code`, `POST /oauth/device/token`, `POST /oauth/token` (`grant_type=refresh_token`, serialized per link/list with single-flight mutexes and persisted via `write_tx_retry` outside HTTP calls), `POST /oauth/revoke` (best-effort on unlink, preferring `refresh_token`).
- **Account & Change Detection:** `GET /users/settings`, `GET /sync/last_activities` (watermark short-circuit before full watchlist pagination), `GET /sync/watchlist` (or `/sync/watchlist/{movies|shows}`).
- **Import Lists & Discovery:** `GET /{movies|shows}/{trending|popular|anticipated|watched|collected|favorited}` (`?extended=full` + optional `genres`, `years`, `ratings`, `languages`, `certifications` filters; pagination uses constant `limit` and honors `X-Pagination-Page-Count`), `GET /movies/boxoffice` (`?extended=full`, unpaginated), `GET /users/{user}/lists/{slug}/items/{type}` (`?extended=full`, paginated), `GET /users/me/lists` & `GET /lists/{trending|popular}`, `GET /{sync|users/{u}}/watchlist/{type}` (`?extended=full`, paginated), `GET /{sync|users/{u}}/watched/{movies|shows}` (`extended=full` for movies, `extended=noseasons` for shows, unpaginated), `GET /{sync|users/{u}}/collection/{type}` (`?extended=full`, unpaginated), `GET /recommendations/{movies|shows}` (`?extended=full&limit=...`).
- **Resilience:** `HttpResilience` at 2 RPS (`poll_device_token` and `revoke_token` intentionally bypass auto-retry so polling `400`/`429` states return immediately), pooled `get_or_build_no_redirects`, 20s timeout, bounded response reads.

#### Possible Future Usage
- `GET /{movies|shows}/{id}/ratings` — Direct Trakt ratings enrichment when MDBList is not configured.
- `POST /sync/watchlist` / `POST /sync/watchlist/remove` — Opt-in two-way watchlist sync (must stay <=1 POST/sec).

#### Never Use
- **Hotlinking Trakt CDN images (`images.poster`)** — Explicitly prohibited by Trakt policy; resolve posters from local catalog DB or TMDB using Trakt's returned `ids.tmdb`.
- **`GET /sync/watchlist/movies,shows`** — Unlike custom list items, Trakt `/sync/watchlist/{type}` does NOT accept comma-separated types; use `GET /sync/watchlist` (skipping `season`/`episode` entries) or separate `/movies` & `/shows` calls.
- **`GET /{sync|users/{u}}/watched/shows?extended=full` without `noseasons`** — Returns full per-episode watch trees that can easily exceed 16 MiB for active users; pass `extended=noseasons`.
- **Shrinking `limit` across paginated Trakt requests** — Trakt offsets by `(page - 1) * limit`; keep `limit` constant across all pages of a pagination loop.
- **Hardcoding 90-day OAuth access token lifetimes or discarding rotated `refresh_token`s** — Since March 2025 Trakt access tokens expire in 24 hours (`expires_in = 86399`) and refresh rotates the refresh token; always serialize concurrent refreshes per link/list.
- **Sending `client_secret`, `device_code`, or OAuth tokens to browsers or in query strings** — Keep OAuth token bundles encrypted at rest in `user_watchlist_links.api_key_enc` / `import_lists.secret_enc`, exchange only opaque server-side `poll_id` / `grant_id` handles in `POST` JSON bodies, and keep `browse_trakt_lists` on `POST` (never `GET`).

---

### 4.7 Anime Sources (AniList GraphQL, Fribb `anime-lists`, TheXEM)
- **Official Docs:**
  - AniList GraphQL: https://anilist.gitbook.io/anilist-apiv2-docs/ (`https://graphql.anilist.co`)
  - Fribb `anime-lists`: https://github.com/Fribb/anime-lists
  - TheXEM: https://thexem.info/home/api (`https://thexem.info`)
- **Code Location:** `crates/marquee-integrations/src/metadata/anime/{mod,anilist,correlate,fribb,xem}.rs`

#### Current Usage
- **AniList:** `POST /` GraphQL `Media(id, type: ANIME)`, batched `Page(page:1, perPage:50) { media(id_in: $ids, type: ANIME) { ... } }` (`fetch_anilist_by_ids`), and `Page { media(search, type: ANIME, sort: POPULARITY_DESC) }` (1 RPS, 12s timeout; rejects embedded URL credentials; `ClassifiedHttpError` on non-2xx).
- **Fribb:** `GET .../anime-list-full.json` with `If-None-Match` ETag, 50 MiB streaming parse using `FribbStreamElem` (`#[serde(untagged)]` + `IgnoredAny` to avoid double `Value` allocation), `FribbTmdbId::as_id(is_movie)`, `validate_redirect_target` manual redirects, `reject_url_credentials`, and in-memory `FribbIndex` (5 RPS, 60s timeout).
- **TheXEM:** `GET /map/all?id={id}&origin={tvdb|anidb}` (5 RPS, 10s timeout; caches empty results only on genuine-miss responses, never transient failures; `ClassifiedHttpError` on non-2xx).
- **Correlation (`correlate.rs`):** Guards `xem_abs`/`xem_by_anidb_only` on `ep.season_number > 0`, prefers `ep.episode_number` under `Absolute` ordering, and tracks `season_offset_unknown` when a prior cour lacks `episode_count`.

#### Possible Future Usage
- **AniList:** Batch `Page { media(id_in: [...]) }` queries; `airingSchedule` for anime release calendar; `relations` for sequel/prequel/OVA linking.
- **TheXEM:** `GET /map/names?origin=tvdb&id={id}` for scene/anime alias matching.

#### Never Use
- **AniList >90 req/min (and watch `X-RateLimit-Remaining` / `Retry-After`)** — AniList temporarily lowers limits during high load (sometimes 30 req/min).
- **Polling Fribb `anime-list-full.json` without ETag / `If-None-Match`** — File is multi-megabyte; always use conditional GET.

---

### 4.8 Letterboxd Official RSS & Custom JSON / RSS Import Lists
- **Official Docs / Specs:**
  - Letterboxd Public RSS Feeds: `https://letterboxd.com/{username}/rss/` (official RSS 2.0 XML with `letterboxd:` & `tmdb:` namespaces)
  - Radarr / Sonarr / StevenLu Custom JSON List Formats & RSS 2.0 / RFC 4287 Atom Syndication
- **Code Locations:**
  - `crates/marquee-integrations/src/lists/http_fetch.rs` (shared bounded SSRF-safe HTTP fetcher, 4 MiB cap, max 3 redirect hops, monotonic HTTPS & cross-origin auth latching, custom header validation)
  - `crates/marquee-integrations/src/lists/rss_parser/{mod,extract}.rs` (shared bounded streaming `quick-xml` RSS 2.0 & Atom parser with linear HTML poster/overview extraction)
  - `crates/marquee-integrations/src/lists/{letterboxd,custom_json,custom_rss}.rs`
  - `crates/marquee-core/src/import_lists/{service,validation,resolve,sync}.rs` (anti-exfiltration credential origin/downgrade/header-name guards, local DB ID/poster cache + bounded `tvdb_id`/`imdb_id` → `tmdb_id` TMDB resolution)

#### Current Usage
- **Letterboxd (`letterboxd.rs`):**
  - `GET https://letterboxd.com/{username}/rss/` — Username strictly validated against `^[a-zA-Z0-9_-]{1,64}$` (or normalized from `https://letterboxd.com/{username}/` or `/rss/`; explicitly rejects `/list/` HTML URLs).
  - Parses `<tmdb:movieId>`, `<tmdb:tvId>`, `<letterboxd:filmTitle>`, `<letterboxd:filmYear>`, `<letterboxd:memberRating>` (`* 20.0` → 0–100 score), `<pubDate>`, and safely extracts strict `https://` `<img src="...">` poster URLs from `<description>` without HTML execution; skips non-film activity/list announcements.
  - Resilience: `HttpResilience` at 2 RPS, 15s timeout, `letterboxd.com` / `www.letterboxd.com` allowlist, 4 MiB max body.
- **Custom JSON (`custom_json.rs`) & Custom RSS / Atom (`custom_rss.rs`):**
  - Accepts user-supplied `http://` or `https://` feed URLs with optional `default_media_type` (`movie` | `series`) and optional custom auth header (`auth_header_name` validated against CRLF & forbidden headers like `Host`/`Cookie`/`Content-Length`, secret value encrypted in `import_lists.secret_enc`).
  - `custom_json` accepts top-level arrays or `{items|results|movies|shows|series|data}` envelopes and flexible Radarr/Sonarr/StevenLu field aliases (`tmdbId`/`tmdb_id`/`id`, `imdbId`/`imdb_id`, `tvdbId`/`tvdb_id`, `title`/`name`, `year`/`release_year`/`release_date`, `mediaType`/`type`, `posterUrl`/`poster_path`, `overview`, `score`/`rating`/`vote_average`).
  - `custom_rss` parses RSS 2.0 (`<item>`) and Atom (`<entry>`) feeds, extracting `<tmdb:movieId>`, `<tmdb:tvId>`, and `imdb://`, `tmdb://`, `tvdb://`, `imdb.com/title/tt...`, `themoviedb.org/(movie|tv)/...`, `thetvdb.com/...` IDs from `<guid>`/`<id>`/`<link>`/`<category>`/`<description>`.
  - Security & Resilience: Pre-flight `reject_cloud_metadata_url` + dial-time `MetadataSafeDnsResolver` on initial URL and **every** redirect hop (max 3 hops, explicit `301`/`302`/`303`/`307`/`308` only), pooled `get_or_build_no_redirects`, monotonic HTTPS & cross-origin auth-header latching (`same_url_origin`, blocking HTTPS→HTTP downgrades and `A → B → A` replay), `HttpResilience` at 3 RPS + `Retry-After` backoff, strict **4 MiB** response body limit (`MAX_IMPORT_LIST_RESPONSE_BYTES`), secret scrubbing on every error path, and Core anti-exfiltration guards blocking saved-secret replay across URL origin changes, `https://` → `http://` downgrades, `auth_header_name` changes, provider switches, or Plex `token` ↔ `rss` mode switches.

#### Never Use
- **Scraping `letterboxd.com/{user}/list/...` or `imdb.com` HTML pages** — Explicitly prohibited (ToS violation, fragile DOM, anti-bot blocks). Use Letterboxd's official `/rss/` feed, IMDb TSV datasets, MDBList, Trakt, or structured JSON/RSS feeds.
- **Automatic redirect following (`HttpClientFactory::build`) or unbounded response reads on user-supplied JSON/RSS URLs** — Always route through `lists/http_fetch.rs` (`get_or_build_no_redirects`, per-hop `reject_cloud_metadata_url` + `MetadataSafeDnsResolver`, 4 MiB ceiling, monotonic HTTPS & cross-origin auth-header latching).
- **Allowing `Host`, `Cookie`, `Content-Length`, `Transfer-Encoding`, or `X-Forwarded-*` as custom auth headers, or storing feed secrets in plaintext `config_json`.**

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
- **Code Location:** `crates/marquee-integrations/src/indexers/prowlarr/{mod,types,mapping,tests}.rs`

#### Current Usage
- Auth: `X-Api-Key: <api_key>` header.
- Endpoints: `GET /api/v1/system/status`, `GET /api/v1/tag`, `GET /api/v1/indexer` (`HttpResilience`, 15s request / 30s snapshot deadline).

#### Possible Future Usage
- `GET /api/v1/indexerstats` — Surface indexer health/failure/response-time telemetry in Marquee.
- `POST /api/v1/indexer/test` — Trigger upstream indexer health checks.
- `GET /api/v1/applications` — Detect whether Marquee is already registered as an Arr app in Prowlarr.

#### Never Use
- **`?apikey=` query param** — Always use the `X-Api-Key` header.
- **Pulling `GET /api/v1/downloadclient` for download-client sync** — Prowlarr always masks `PrivacyLevel.Password` and `PrivacyLevel.ApiKey` fields as `"********"` and does not proxy download clients (configure download clients directly in Marquee, matching Sonarr/Radarr).
- **Mutating Prowlarr's `/api/v1/indexer/{id}` or `/api/v1/downloadclient/{id}`** — Marquee should treat Prowlarr as a read-only indexer source of truth.

---

### 5.3 SeaDex (`releases.moe`) & Quality Sync (GitHub / TRaSH / Dictionarry)
- **Official Docs:**
  - SeaDex: https://releases.moe/ (PocketBase REST API)
  - GitHub REST API: https://docs.github.com/en/rest
  - TRaSH Guides: https://trash-guides.info/
- **Code Locations:** `crates/marquee-integrations/src/quality_sync/{seadex,bad_groups,sync/fetch}.rs`, `crates/marquee-integrations/src/update_check.rs`

#### Current Usage
- **SeaDex:** `GET https://releases.moe/api/collections/entries/records?filter=(alID={anilist_id})&expand=trs` (Moka 6h cache, 6s timeout, `HttpResilience`).
- **GitHub / Quality Sync:** `GET https://api.github.com/repos/{owner}/{repo}/commits/{branch}` (ETag), `GET .../contents/{dir}?ref={branch}`, raw file downloads (concurrency 8), or custom `{base}/manifest.json`. Optional `Authorization: Bearer <github_token>` restricted to GitHub HTTPS hosts.
- **GitHub / Branch Update Checker (`update_check.rs`):** `GET https://api.github.com/repos/Marqueemedia/marquee/commits/{branch}` with `If-None-Match` ETag revalidation (`304 Not Modified` reuses cached `UpdateCheckView` without burning quota), plus best-effort concurrent `GET https://raw.githubusercontent.com/Marqueemedia/marquee/{branch}/{Cargo.toml,changelog.json}` (10s timeout, bounded reads, `https`/`http` scheme check on `html_url`, 5m per-branch instance cache capped at 16 entries).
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

> **Resilience & Security:** Read-only RPCs across all 6 HTTP download client adapters run through an instance-owned `HttpResilience` (bounded 1-retry backoff + circuit breaker `5 / 30s`), single-flight `HttpClientFactory::session_lock` cookie/session negotiation, `redact_secrets_in_text` error scrubbing, and strict `validate_torrent_hash` / `nzo_id` / `NZBID` checks. Mutations (`add`, `remove`, `relocate`, `set_category`, `set_seed_limits`) are never retried automatically.

### 6.1 qBittorrent WebUI API v2
- **Official Docs:** https://github.com/qbittorrent/qBittorrent/wiki/WebUI-API-(qBittorrent-4.1)
- **Code Location:** `crates/marquee-integrations/src/downloads/qbittorrent/{mod,auth,queue,tests}.rs`

#### Current Usage
- Auth: `POST /api/v2/auth/login` → `SID` cookie cached 20m under single-flight `session_lock` (rejects empty `SID=`) + 1× 401/403 re-login (also supports unauthenticated or proxy `Authorization: Bearer`). `setLocation` uses `send_authed_preserve_business_403` so permission 403s do not evict a valid SID.
- Endpoints: `GET /api/v2/app/version`, `POST /api/v2/torrents/add` (zero-copy `Bytes` upload, explicit `paused` + `stopped`, strict `Ok.`/empty check rejecting HTTP 200 HTML login pages), `GET /api/v2/torrents/info?sort=added_on&limit=500&offset=...`, `POST /api/v2/torrents/delete`, `GET /api/v2/torrents/files`, `GET /api/v2/torrents/trackers` (ignores errors while any real tracker is status `1|2|3`; requires `status == 4`), `POST /api/v2/torrents/setAutoManagement`, `POST /api/v2/torrents/setLocation`, `POST /api/v2/torrents/setShareLimits` (fetches existing limits first and aborts on failure so unset axes are never clobbered with `-2`).

#### Possible Future Usage
- `GET /api/v2/sync/maindata?rid={rid}` — Incremental delta sync instead of full `torrents/info` polling on huge (10k+) torrent libraries.
- `GET /api/v2/app/webapiVersion` — Detect v2.11+ (qBit 5.0+) cleanly for `stop`/`start` vs `pause`/`resume`.
- `GET /api/v2/torrents/categories` & `POST /api/v2/torrents/createCategory` — Auto-validate/create categories on setup.
- `POST /api/v2/torrents/addTags` / `removeTags` — Tag-based import/seed-relocation tracking.

#### Never Use
- **v1 API paths (`/query/*`, `/command/*`, `/login`)** — Removed in qBittorrent 4.1+.
- **`hashes=all` on `POST /api/v2/torrents/delete`** — Explicitly blocked by `validate_qbit_hash`.
- **`POST /api/v2/torrents/pause` or `/resume` exclusively** — Removed/renamed to `/stop` and `/start` in qBittorrent 5.0 (WebUI API v2.11+).
- **Full 64-char BitTorrent v2 infohash in `hashes=`** — qBittorrent expects 40-char truncated hex hash (already handled).

---

### 6.2 SABnzbd API
- **Official Docs:** https://sabnzbd.org/wiki/advanced/api
- **Code Location:** `crates/marquee-integrations/src/downloads/sabnzbd/{mod,tests}.rs`

#### Current Usage
- `GET /api?output=json&apikey=...&mode={version|queue|history}` (history supports `limit=150` and `nzo_ids=...` in chunks of 50). Requires `queue.slots` / `history.slots` arrays to exist so malformed/auth-error JSON never looks like an empty queue.
- `POST /api` — `mode=addfile` sends `mode`, `output`, `apikey`, `cat`, `nzbname`, `priority` as multipart `.text(...)` fields (not query string); `mode=addurl`, `mode=queue&name=delete`, `mode=history&name=delete`. Requires `status == true` on add and confirms `nzo_id` in `nzo_ids` when present on deletes.
- **Known Note:** `apikey` is required in query string on GETs by SABnzbd; keep strict `redact_secrets_in_text` / `redact_url_secrets` scrubbing.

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
- **Code Location:** `crates/marquee-integrations/src/downloads/nzbget/{mod,tests}.rs`

#### Current Usage
- `POST /jsonrpc` (JSON-RPC 1.1, optional HTTP Basic Auth): `version` (requires non-empty string), `append` (10-arg v16+ signature; maps `UsenetPriority::Paused` to `AddPaused=true` with priority `0`), concurrent `status` + `listgroups` + `history([false])` deserialized into typed structs, `editqueue` (3-arg v18+ signature: `GroupFinalDelete`/`GroupDelete`, `HistoryFinalDelete`/`HistoryDelete`; requires `i32 > 0`).
- **Known Quirks:** `listgroups` and `history` must return JSON arrays (else bail). `DELETED/FETCH` and `DELETED/DUPE` map to `"failed"`; `DELETED/MANUAL` stays omitted.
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
- `POST /transmission/rpc` (optional Basic Auth + `X-Transmission-Session-Id` negotiated on `409` under `session_lock`, cached 20m): `session-get`, `torrent-add`, `torrent-set` (with `<3.0` fallback without `labels`, skips label overwrite on `torrent-duplicate`), `torrent-get`, `torrent-remove`, `torrent-set-location`. Parses semver `X-Transmission-Rpc-Version` `(major, minor)`.
- **Known Gaps:**
  - Uses legacy RPC envelope (`kebab-case` / `camelCase`). **Transmission 4.1+** introduces JSON-RPC 2.0 (`"jsonrpc": "2.0"`, `snake_case` keys/methods, `X-Transmission-Rpc-Version` header on `409`).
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
- **Code Location:** `crates/marquee-integrations/src/downloads/deluge/{mod,rpc,tests}.rs`

#### Current Usage
- `POST /json`: `auth.login` → `_session_id` cookie cached 20m under `session_lock` (rejects empty `_session_id=`) + 1× auth-expired retry; `web.connected`, `web.get_hosts` (verifies `Online`/`Connected` host status), `web.connect`; `daemon.get_version` (fallback `daemon.info`); `core.add_torrent_{file,magnet,url}` (passes `stop_at_ratio`/`stop_ratio` inline; fails on `add_torrent_url` returning `null`; verifies local infohash via `core.get_torrent_status` on file/magnet duplicate `null`); `label.{add,set_torrent}` (skips `set_torrent` when `label.add` returns `UnknownMethod`); `core.set_torrent_options`; `core.get_torrents_status` (includes `total_remaining`); `core.get_torrent_status`; `core.remove_torrent`; `core.move_storage`.
- **Known Gaps:** `set_seed_limits` ignores time limit; `add.tags` ignored (Label plugin is single-label).

#### Possible Future Usage
- `core.get_config_value(["download_location"])` — Path mapping hints.
- `core.get_enabled_plugins` — Check if `Label` plugin is enabled before calling `label.*` methods.

#### Never Use
- **`web.update_ui` for simple queue polling** — Heavy UI-oriented payload; stick to `core.get_torrents_status` with explicit field list.
- **Assuming `label.*` RPCs are always available** — Always keep best-effort error handling (Label is an optional plugin).

---

### 6.6 rTorrent XML-RPC
- **Official Docs:** https://rtorrent-docs.readthedocs.io/en/latest/cmd-ref.html
- **Code Location:** `crates/marquee-integrations/src/downloads/rtorrent/{mod,xmlrpc,tests}.rs`

#### Current Usage
- `POST {base_url}` (`Content-Type: text/xml`, optional Basic Auth): `system.client_version`, `load.raw` / `load.raw_start`, `load.normal` / `load.start`, `d.multicall2` (includes `d.is_multi_file=` so stopped multi-file torrents resolve `d.directory` safely instead of duplicating `d.name`), `d.erase`, `f.multicall`. `xmlrpc.rs` handles `<ex:nil/>`, `<base64/>`, `<struct/>`, preserves `faultCode`, and redacts fault text.
- **Known Gaps:** `d.erase` removes the torrent from rTorrent but does **not** delete local files even when `delete_files=true` (`supports_delete_files = false`); `relocate_download` and `set_seed_limits` unsupported.

#### Possible Future Usage
- `d.directory.set` + `d.close` / `d.start` (paired with filesystem move) if rTorrent relocation is ever needed.
- `d.custom.set` for richer metadata tags without colliding with `d.custom1` (category/label).

#### Never Use
- **Deprecated `d.multicall` / `load_raw_start` (rTorrent <0.9.4 underscore syntax)** — Removed in newer rTorrent builds; keep dot-notation (`d.multicall2`, `load.raw_start`).
- **`execute2` / `execute.throw` over XML-RPC** — Arbitrary shell execution surface; never invoke OS commands via rTorrent XML-RPC.

---

## 7. Notifications & Webhooks

### 7.1 Notification Channels (`crates/marquee-integrations/src/notifications/{mod,discord,email,ntfy,gotify,pushover,telegram,webhook,apprise,custom_script}.rs`)
All channels run through `OutboxDispatcher` with `ClassifiedHttpError` + `Retry-After` handling, SSRF checks, `get_or_build_no_redirects`, declarative `NotificationChannelCapabilities`, and `build_notification_channel_with_data_dir(...)`.

| Channel | Official Docs | Current Usage | Possible Future Usage | Never Use |
| :--- | :--- | :--- | :--- | :--- |
| **Discord** | https://discord.com/developers/docs/resources/webhook | `POST <webhook_url>` with `embeds[]` (enforcing Discord char limits) & optional `username` | `thread_id` query param for forum/thread channels; `avatar_url` | Posting >10 embeds or >6,000 total embed chars; ignoring `X-RateLimit-Reset-After` / `Retry-After` |
| **Email** | See §7.2 (shared SMTP transport) | Dispatches responsive HTML + plain-text alert emails to up to 20 configured recipients via shared `SmtpClient` | Per-channel custom subject prefix | Storing separate SMTP credentials per channel instead of shared `settings.email`; sending unescaped HTML or raw CR/LF headers |
| **Telegram** | https://core.telegram.org/bots/api | `POST {base}/bot{token}/sendMessage` (`parse_mode: "HTML"`, <=4096 chars); inspects `{"ok": false}` on HTTP 2xx | `message_thread_id` (Topics); `disable_notification` for quiet events | `parse_mode: "Markdown"` (legacy v1 breaks easily on underscores); logging full `/bot<token>/` URL |
| **Pushover** | https://pushover.net/api | `POST https://api.pushover.net/1/messages.json` (`priority: -2..=1`) | `url` + `url_title` deep-link back to Marquee; `sound`; `device` targeting | `priority: 2` (emergency) without explicit `retry` (>=30s) and `expire` (<=10800s) — Pushover rejects it with `400` |
| **Gotify** | https://gotify.net/docs/apidocs | `POST {url}/message` (`X-Gotify-Key` header, `priority: 0..=10`) | `extras.client::display.contentType: "text/markdown"` and `client::notification.click.url` | Passing `?token=` in query string instead of `X-Gotify-Key` header |
| **ntfy** | https://docs.ntfy.sh/ | `POST {root_url}` JSON (`topic`, `title`, `message`, `tags`, `priority: 1..=5`, optional `Bearer` token or HTTP `Basic` auth when both `username` & `token` are set) | `click` URL, `actions` buttons | Sending non-ASCII raw headers (JSON body avoids this — keep JSON publishing) |
| **Apprise** | https://github.com/caronc/apprise-api | Stateless `POST {base}/notify` (`urls`, `title`, `body`, `type`, `format`) and stateful `POST {base}/notify/{key}` (optional `tag`); optional HTTP `Basic` or `Bearer` auth; 15s timeout, no redirects | File attachments (`attach`) if ever needed | Storing `apprise_urls` or `config_key` in plaintext `config_json`; logging raw Apprise service URLs (e.g. `slack://`, `mailto://`) in errors; following redirects |
| **Generic Webhook** | Internal contract | `POST {url}` JSON `NotificationPayload`, `X-Marquee-Event`, optional `X-Marquee-Signature-256` HMAC-SHA256 | Configurable custom headers (redacted) | Unsigned webhooks on untrusted networks; following redirects on webhook delivery |
| **Custom Script** | Local executable contract | Direct `tokio::process::Command::new` with `env_clear()`, structured `MARQUEE_*` env vars, JSON payload on `stdin`, 1–120s timeout (`kill_on_drop`), 64 KiB output capture cap; interactive Admin session only | Optional working directory outside `data_dir` | Invoking via `sh -c`/`bash -c`/`cmd /C`; inheriting host env secrets (`MARQUEE_SECRET_KEY`, `DATABASE_URL`); executing symlinks or scripts inside `data_dir`; allowing API keys or non-Admin roles to create/edit/test scripts |

### 7.2 Outbound Email / SMTP Transport (`crates/marquee-integrations/src/email/{mod,templates}.rs`)
- **Official Docs:** RFC 5321 (SMTP), RFC 5322 (Internet Message Format), https://docs.rs/lettre
- **Code Locations:** `crates/marquee-integrations/src/email/{mod,templates}.rs`, `crates/marquee-core/src/settings/email.rs`, `crates/marquee-core/src/notifications/email_outbox.rs`, `crates/marquee-core/src/invites/email.rs`
- **Current Usage:** Stateless `SmtpClient` built per delivery using `lettre` with `tokio1-rustls` + `aws-lc-rs` (**zero** OpenSSL / `native-tls`). Supports `StartTls` (587), `ImplicitTls` (465), and `None` (plaintext LAN relays, e.g. Mailpit), 15s timeout, multipart HTML + plain-text templates (`render_invite_email`, `render_notification_email`, `render_test_email`), and typed `SmtpError::{Permanent, Transient}` classification for outbox retries.
- **Security Invariants:**
  - `validate_smtp_host` and `resolve_and_check_ssrf` block cloud-metadata hostnames (`metadata.google.internal`, `instance-data`, etc.) and every resolved metadata/link-local IP, connecting directly to the validated `IpAddr` while keeping the configured hostname for TLS SNI and certificate validation (eliminating DNS-rebinding TOCTOU).
  - `SmtpSecrets` derives `Zeroize` + `#[zeroize(drop)]`, redacts username/password from `Debug` and SMTP error text, and refuses silent credential reuse across host/port changes or TLS downgrades.
  - All email headers strip CR/LF (`sanitize_header_value`), HTML interpolations escape `&<>"'`, and invite emails decrypt `code_enc` only at outbox dispatch time (zero plaintext invite codes in `outbox_events`).
- **Never Use:**
  - `lettre` `native-tls` or `openssl` features (violates 100% `rustls` invariant).
  - Re-resolving hostnames inside `AsyncSmtpTransport::builder_dangerous(host)` after a separate SSRF check (DNS-rebinding TOCTOU).
  - Storing plaintext invite codes or raw SMTP passwords in `outbox_events` payloads or `settings` JSON.

### 7.3 Cross-Seed Webhook
- **Official Docs:** https://www.cross-seed.org/docs/reference/api
- **Code Locations:** `crates/marquee-integrations/src/cross_seed.rs`, `crates/marquee-core/src/importer/cross_seed.rs`
- **Current Usage:** `POST <cross_seed_webhook_url>` (10s timeout, optional `X-Api-Key` header, configurable `cross_seed_allow_insecure_tls` with origin/TLS-downgrade secret binding). Emits Cross-Seed v6 mutually exclusive JSON: `{"infoHash": "..."}` when a valid v1/v2 infoHash is available, otherwise `{"path": "..."}`.
- **Possible Future Usage:** `POST /api/announce` or `POST /api/webhook` with `includeSingleEpisodes` / `includeNonVideos` options if needed.
- **Never Use:** Sending both `infoHash` and `path` in the same Cross-Seed v6 webhook payload (returns HTTP `400`); passing `apikey` in query string when `X-Api-Key` header is supported (Cross-Seed v6+); calling synchronously inside the import DB transaction.

### 7.4 Unified Metadata Relay OAuth Broker & Import List OAuth Providers
- **Code Locations:**
  - `crates/marquee-integrations/src/lists/relay_oauth/{mod,types}.rs` (`RelayOAuthClient`)
  - `crates/marquee-integrations/src/metadata/tmdb/v4.rs` (`TmdbV4UserClient`)
  - `crates/marquee-integrations/src/lists/{simkl,anilist,myanimelist,tmdb}.rs`
  - `crates/marquee-core/src/import_lists/oauth/{mod,grants}.rs` (unified session-only OAuth start/poll, actor-bound `oauth_grant_id`, single-flight refresh, 5m relay capability cache)
  - `crates/marquee-core/src/import_lists/provider_factory.rs` (provider builder, Simkl `client_id` extraction, `POST /import-lists/providers/mdblist/browse` with OAuth/BYO secret resolution & 401 refresh retry)
- **Current Usage:**
  - **Relay Broker (`https://metadata.getmarquee.org/oauth/*`):** `GET /oauth/providers` (live capability discovery), stateless Device/PIN/request_token flows (`/oauth/trakt/*`, `/oauth/tmdb/{start,poll}`, `/oauth/simkl/pin/{start,poll}`, `/oauth/mdblist/*`), and short-TTL Callback + atomic one-time Poll flows (`/oauth/{anilist,mal}/{start,poll}`, `/oauth/mal/refresh`). All `POST` calls send `Content-Type: application/json`, wrap tokens in `SecretString`, and never auto-retry rotating refresh tokens.
  - **TMDB v4 User Lists (`https://api.themoviedb.org/4`):** `GET /account/{account_id}/{movie,tv}/{watchlist,favorites,rated}` and `GET /list/{list_id}` authenticated directly with the user's encrypted v4 Bearer token.
  - **Simkl (`https://api.simkl.com/sync/all-items/{type}/{status}`):** Authenticated with user's encrypted Bearer token + `simkl-api-key` header when `client_id` is supplied by the relay poll response; returns TMDB/IMDb/TVDB/AniList/MAL IDs.
  - **AniList (`https://graphql.anilist.co`):** `Viewer` + `MediaListCollection` GraphQL queries authenticated with user's encrypted Bearer token; resolved locally via `anime_id_mappings`.
  - **MyAnimeList (`https://api.myanimelist.net/v2/users/@me/animelist`):** Authenticated with user's encrypted Bearer token + automatic refresh via `/oauth/mal/refresh`; resolved locally via `anime_id_mappings`.
- **Never Use:**
  - Returning plaintext OAuth access/refresh tokens to browsers (always keep server-side behind actor-bound `oauth_grant_id` or encrypt directly into `import_lists.secret_enc`).
  - Auto-retrying rotating refresh endpoints (`trakt_refresh`, `mal_refresh`, `mdblist_refresh`) or sending OAuth traffic through unauthenticated API-key routes.

---

## 8. Prioritized Remediation Backlog (Summary)

1. **Completed in Step 3:**
   - **Jellyfin 10.11/12+:** Migrated `X-Emby-Token` & `X-Emby-Authorization` → `Authorization: MediaBrowser ...` (`media_servers/jellyfin.rs`).
   - **Silo Media Server:** Native `/api/v2/` adapter (`media_servers/silo.rs`) + `MediaServerType::Silo` + `m0020` migration + descriptor-driven UI.
   - **Plex:** Single persisted `auth.plex_client_id` shared across PMS & external auth, unified `PlexTvClient`, `MediaServerEvent::Delete` parent-dir refresh, `machineIdentifier` persistence, `/identity` 401/403 probe, `includeIPv6=1`, local HTTPS ranking, surfaced `/api/users` & `/api/v2/home/users` logs.
   - **OIDC (`auth_providers/oidc.rs`):** 15m discovery TTL cache, `client_secret_basic` + `client_secret_post`, safe `id_token` fallback on transient `userinfo` errors.
   - **Notifications & Import Lists:** Per-target modular frameworks (`notifications/{discord,ntfy,gotify,pushover,telegram,webhook}.rs`, `lists/mdblist.rs`), ntfy Basic Auth, Telegram `{"ok": false}` inspection, MDBList post-filter pagination offset fix, and zero `reqwest` dependency in `marquee-core`.
2. **Completed in Step 4:**
   - **MDBList (`metadata/mdblist.rs`):** Switched `self.http.build()` → `get_or_build_no_redirects()`, unified `unified=1`.
   - **IMDb (`metadata/imdb.rs`):** Replaced `factory.build()` auto-redirects with manual SSRF-safe redirects.
   - **Plex Watchlist (`plex/watchlist.rs` & `plex_sync.rs`):** Detects truncation (>2,000 items) and skips pruning when truncated.
   - **Deluge / qBittorrent / Prowlarr / GitHub Quality Sync / Anime:** `deluge` reconnect on restarted daemon, `qbittorrent` share-limit axis preservation + `sort=added_on`, `prowlarr` decoupled `/downloadclient` errors, GitHub `403`/`429` rate-limit short-circuit + `bad_groups` ETag `304`, AniList/TheXEM split + 15m TTL caches, and `Transmission` `X-Transmission-Rpc-Version` detection.
3. **Remaining P2 — Performance & Forward Compatibility:**
   - **Transmission 4.1+:** Add full JSON-RPC 2.0 (`snake_case`) request/response mode when Transmission drops legacy RPC.
   - **Plex:** Coalesce bursty partial scans; test `includeGuids=1` / batched `/library/metadata/{k1},{k2}` on Discover.
   - **MDBList / GitHub:** Adopt MDBList batch `/tmdb/...` lookup and GitHub `/git/trees?recursive=1` for faster syncs.

---

## 9. Community Subtitle Providers (`v3.0-M4`)

All 6 adapters live in `crates/marquee-integrations/src/subtitles/` behind `SubtitleProvider` + `SubtitleProviderCapabilities`, using strict `get_or_build_public_only_no_redirects`, manual SSRF-checked redirects (stripping auth headers on cross-origin hops), bounded `10 MiB` downloads, pure-Rust `.zip`/`.xz` extraction (`zip`, `lzma-rust2`), and URL/header secret redaction (`api-key`, `x-api-key`, `authorization`).

| Provider | Base URL & Auth | Key Endpoints & Quirks | Never Use |
| :--- | :--- | :--- | :--- |
| **OpenSubtitles.com REST v1** | `https://api.opensubtitles.com/api/v1` · `Api-Key` + `POST /login` JWT | Episodes MUST pass `parent_imdb_id` / `parent_tmdb_id`; VIP `base_url` bare host validated against `*.opensubtitles.com`; HTTP `406` / `429` mapped to `QuotaExhausted` | Retired XML-RPC `api.opensubtitles.org`; unauthenticated downloads expecting full quota |
| **SubDL REST v1** | `https://api.subdl.com/api/v1` + `https://dl.subdl.com` · `api_key` / `x-api-key` | Search sends `unpack=1`, `hi=1\|0`; downloads send `x-api-key` header | Anonymous `dl.subdl.com` downloads without credentials |
| **SubSource REST v1** | `https://api.subsource.net/api/v1` · `X-API-Key` | `GET /movies/search` (prefers `searchType=imdb`), `GET /subtitles?movieId=`, `GET /subtitles/{id}/download` (`60 RPM`) | Flaky legacy XML Podnapisi scraping |
| **Subvault (ex-Gestdown)** | `https://api.subvault.tv` · Zero-key | `GET /shows/external/tvdb/{tvdb_id}` (7d cache), `GET /subtitles/get/{id}/{s}/{e}/{iso2b}`; HTTP `423` -> transient `RateLimited(15s)` | Deprecated `api.gestdown.info` default |
| **AnimeTosho** | `https://feed.animetosho.org/json` · Zero-key | `GET ?aid={anidb_id}`, filters `attachments[]` (`type == "subtitle"`) by episode & language, pure-Rust `.xz` via `lzma-rust2` | `.7z` / `liblzma` C FFI extraction |
| **Jimaku.cc (`ja`-only)** | `https://jimaku.cc/api` · `Authorization: <key>` | Strictly restricted to `languages: ["ja"]` (zero HTTP calls for non-`ja` queries); `GET /entries/search?anilist_id=`, skips `.rar`/`.7z` | Calling Jimaku for English/European subtitle searches (`25 RPM` waste) |

---

## 10. Streaming Activity Monitors (`Tracearr` & `Tautulli`)

Pluggable activity monitor adapters live in `crates/marquee-integrations/src/activity_monitors/` behind `ActivityMonitorClient` + `ActivityMonitorCapabilities`, using `get_or_build_no_redirects`, `reject_cloud_metadata_url`, bounded JSON (`8 MiB`) and raster artwork (`5 MiB`, rejecting SVG), token-redacted errors, and zero auto-retries on non-idempotent stream termination.

| Provider | Base URL & Auth | Current Usage | Possible Future Usage | Never Use |
| :--- | :--- | :--- | :--- | :--- |
| **Tracearr** (v3.5+) | `http(s)://<host>:3000` · `Authorization: Bearer <token>` | `GET /api/v1/public/{health,streams,history,stats,stats/today,activity,users,violations}` (omitting `summary=true` on `/streams` so `data` is returned; parsing `totalBitrate` string like `"45.2 Mbps"` and nullable `isTranscode`/`severity`; using `period=week\|month\|year` on `/activity`), `POST /api/v1/public/streams/{id}/terminate`, best-effort `GET /api/v2/public/top-media`, same-origin subpath-pinned raster artwork proxy | Live SSE relay from `GET /api/v2/public/events`; violation acknowledgment actions | Passing `summary=true` on `/streams` (omits `data`); sending `7d`/`30d`/`90d`/`1y` to `/activity` (returns `400`); auto-retrying `terminate` on `5xx`; interpolating unvalidated `stream_id`; proxying cross-origin or subpath-escaping artwork URLs |
| **Tautulli** (v2.x–2.18+) | `http(s)://<host>:8181` · `POST /api/v2` form `apikey` + `X-Api-Key` header | `get_tautulli_info`, `get_server_friendly_name`, `get_activity`, `terminate_session`, `get_history`, `get_home_stats`, `get_plays_by_date`, `get_plays_by_stream_type`, `get_users_table`, `pms_image_proxy` | Library-scoped statistics (`get_libraries_table`) | Putting `apikey` in URL query strings (leaks into proxy/access logs); auto-retrying `terminate_session`; assuming numeric fields are never JSON strings |
