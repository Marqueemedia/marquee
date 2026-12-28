# Marquee v2.0 — Codebase Map & Ownership Guide

> **Purpose:** Fast, evergreen starting map for agents and contributors. Read [`AGENTS.md`](../AGENTS.md) for invariants, then use this map to jump directly to the owning crate, module, architectural guard test, and fastest verification command.

---

## 1. Crate Dependency Graph & Responsibilities

```text
marquee-domain ──▶ marquee-db ──────────────┐
       │                                    ▼
       └──────────▶ marquee-integrations ──▶ marquee-core ──▶ marquee-arr-v3
                                                  │                │
                                                  └────────────────┴──▶ marquee-server
```

| Crate | Path | Owns | Must NOT Own |
| :--- | :--- | :--- | :--- |
| **`marquee-domain`** | `crates/marquee-domain/src/` | Typed IDs (`ids.rs`), string enums (`enums.rs`), permissions (`permissions.rs`), artwork contracts (`artwork.rs`), release `parser/` (`metadata/{mod,tech,language,edition}`, `episodes/{mod,standard,anime}`, `release_group`, `target_match`, `title`, `types`), `quality/` scorer (`scorer/{mod,tests}`, `simple/{mod,catalog,rules}`, `compiled`, `conditions`, `upgrade`, `simulator`, `summary`, `categories`, `types`, `resolution`, `release_profiles`), `naming/` templates, `hygiene.rs`, `routing/` (`{mod,evaluate,collision,tests}`), `download_state.rs`, `download_options.rs`, `requests.rs` | `sqlx`/`sea-orm`, `tokio`, `axum`, HTTP clients |
| **`marquee-db`** | `crates/marquee-db/src/` | Dual SQLite/PostgreSQL `DbPools` (`pools/{mod,tx,sqlite_fs,tests}.rs`), `PgLockExt` + `acquire_tx_advisory_lock_key`, SeaORM `entities/`, squashed/incremental `migration/` + `sqlite_rebuild.rs`, atomic `rollups/{mod,profile_loader,scoring,tests}.rs`, `pagination.rs` | Application policy, JSON `settings` parsing, domain heuristics |
| **`marquee-integrations`** | `crates/marquee-integrations/src/` | Pooled SSRF-safe `http/{mod,body,client,ssrf,ssrf_tests,redact/{mod,url,text,tests}}.rs`, `artwork/{mod,tests}.rs` (pure-Rust SSRF/redirect/pixel-bounded JPEG/PNG artwork downloader/resizer), `resilience.rs` + `resilience_tests.rs` (RPS/circuit breaker/ETag), `email/{mod,templates}.rs` (rustls SMTP client & templates), `mediainfo/{mod,prober,parser,tests}.rs` (`ffprobe`), `cross_seed.rs`, `update_check.rs`, pluggable target frameworks (`downloads/`, `media_servers/`, `notifications/`, `lists/`, `auth_providers/`), `indexers/`, `metadata/`, `quality_sync/` | Direct DB ownership of core domain entities; `openssl-sys`/`native-tls` |
| **`marquee-core`** | `crates/marquee-core/src/` | Single source of truth for business rules, write transactions, `AppRuntime` (`runtime.rs`), `bootstrap/`, `ConfigStore`, `JobEngine` (`jobs/`), `OutboxDispatcher` (`outbox/`), Core Kernel services & 1-way Sidecars | Direct `reqwest` calls; SQL dialect `if/else` outside `marquee-db`; sidecar imports inside Core Kernel |
| **`marquee-arr-v3`** | `crates/marquee-arr-v3/src/` | Radarr/Sonarr v3 compatibility DTO bridge (`lib`, `auth`, `extractors`, `router`, `activity/` incl. `commands/{mod,search,library,downloaded_scan}`, `history/{mod,mapping}`, and `queue/{mod,delayed,mapping}`, `integrations/{mod,indexers,download_clients,notifications,collections}`, `media/{mod,formatting,mappers,scope_queries,episodes,files,lookup,credits,mediacover,movies,series/{mod,crud,add,editor}}`, `quality/{mod,profiles,definitions,delay_release,custom_formats/{mod,mapping}}`, `system/{mod,config,exclusions,ops,tags_roots}`) | Direct SeaORM queries; weaker RBAC than `/api/v1/*` |
| **`marquee-server`** | `crates/marquee-server/src/` | Axum binary (`main.rs`, `cli.rs`), `router/{mod,layers,mediacover}.rs` (incl. `/MediaCover/*` & `/MediaCoverProxy/*`), security/CSRF/audit/extractor `middleware/{mod,rate_limit,csrf,headers_audit,extractors}.rs`, `proxy/{mod,validation,context,tests}.rs`, `/api/v1/*` `routes/` (incl. `routes/acquisition/{mod,clients,history,prowlarr,indexers/{mod,crud,search},queue/{mod,live,grabs}}.rs`, `routes/account_lists.rs`, `routes/import_lists/{mod,dto,oauth}.rs`, `routes/integrations/{mod,media_servers,notifications}.rs`, `routes/media/{artwork,collections,lookup,people,unmatched}.rs`, `routes/media/catalog/{mod,dto,handlers,request_media}.rs`, `routes/media/targets/{mod,dto,handlers,relocation,files}.rs`, `routes/media_management/{mod,import_exclusions,organize}.rs`, `routes/quality/{mod,profiles,custom_formats,definitions,delay_profiles,release_profiles,evaluation,sync/{mod,sources,catalog,bad_groups}}.rs`, `routes/routing/{mod,rules,reconcile}.rs`, `routes/dashboard/{mod,browse,calendar_wanted,discover,virtual_libraries}.rs`, `routes/requests/{mod,handlers,policies,invites,watchlist,account_links,dto/{mod,requests,policies,invites,watchlist,account_links}}.rs`, `routes/settings/*`, `routes/system/*` incl. `routes/system/artwork.rs`), `utoipa` OpenAPI + `openapi_public.rs` + `docs_ui.rs`, embedded `spa.rs` | Business rules; DB writes in `GET` handlers |

---

## 2. `marquee-core` — Core Kernel vs. Strictly 1-Way Sidecars

Enforced by [`crates/marquee-core/tests/sidecar_boundaries.rs`](../crates/marquee-core/tests/sidecar_boundaries.rs).

### Core Kernel (Never imports Sidecars)
- **Runtime & Boot:** `runtime.rs` (`AppRuntime`, service wiring, zero `OnceLock` globals), `bootstrap/` (`mod`, `quality`, `backfills`, `tests`: default roles, quality profiles, `ALL_JOB_SPECS` schedules, idempotent repairs), `config_store.rs` (typed settings + ChaCha20-Poly1305 AAD), `crypto.rs`, `http_cache.rs` (persistent ETag cache), `events.rs` (`DomainEvent`, 2048-slot broadcast bus), `hooks.rs` (`RoleDeleteGuard`, `UserPrivilegeGuard`, `IamLifecycleHook`, `IdentityLifecycleHook`, `TargetLifecycleHook`), `error.rs`.
- **Auth & Wholly-Owned IAM:** `auth/` (`mod`, `principal`, `session_store` [eviction-before-epoch-bump & `get_with_epoch`], `validation`, `lockout`, `local_login`, `passwords`, `sessions`, `api_keys`, `calendar_tokens`, `audit`), `iam/` (`mod`, `anti_escalation` [canonical PG lock helpers & `actor_is_scoped_key`], `user_views`, `user_overrides`, `users`, `roles`, `roles_auth_refs`, `sessions_audit`, `audit_jobs`, `contracts` incl. `resolve_live_principal_tx`, `lock_role_row_tx`, `lock_users_sorted_tx`, `get_user_email_notification_target`, and `active_user_counts_conn`), `external_auth/` (`mod`, `contracts` incl. `mark_token_stale_if_unchanged` and `has_active_provider_token_tx`, `discovery`, `forward_auth`, `grants`, `jellyfin`, `plex`, `identity/{mod,role_sync}`, `oidc/{mod,jwt}`).
- **Libraries, Catalog & Quality:** `libraries/` (`{mod,crud,root_folders,validation,virtual_libraries}`), `artwork/` (`mod`, `proxy`, `revisions`, `slots`, `sidecar/{mod,writer}` [Kodi/Jellyfin/Emby media-folder sidecar export], `storage`, `sync`, `jobs`, `tests`), `catalog/` (`anime_mappings`, `collections/{mod,queries,sync,tests}`, `episodes/{mod,sync,anime_correlation,file_links,queries,tests}`, `jobs/{mod,metadata_refresh,collection_sync}`, `media_items/{mod,upsert,mutations,tests}`, `media_queries` [read-only], `merge`, `refresh/{mod,shared,conditional,enrich,movie,rematch,tests,series/{mod,persist,tmdb,tvdb}}`, `sync_jobs`, `types`, `unmatched`, `validation`; global `mdblist_ratings.rs` retired), `targets/` (`batch_read`, `bulk`, `crud/{mod,update,routing_eval,tests}`, `delete`, `exclusions`, `files`, `monitoring`, `quick_add`, `relocation/{mod,preflight,commit,disk,cleanup}`, `types`, `validation`), `quality/` (`profiles`, `simple_clone`, `custom_formats`, `definitions`, `delay_profiles`, `release_profiles`, `scoring`, `validation/{mod,profiles,rules,tests}`, `sync/{mod,sources,bad_groups,catalog,job,prefilter,apply}`), `tags.rs`, `routing/` (`{mod,rules,validation,evaluate,jobs}`).
- **Files, Acquisition & Jobs:** `media_fs/` (`paths/{mod,validation,disjoint,filters}`, `os_primitives`, `permissions`, `transfer/{mod,copy_and_fallback}`, `recycle_bin`, `metadata`), `scanner/` (`library_scan`, `target_scan`, `target_scan_commit`, `discovery/{mod,walk,grouping,episode_match,tests}`, `scan_indexing`, `label_picker`, `metadata_upsert/{mod,movie,series,rematch}`, `fs_guard`, `persistence`, `tmdb_match/{mod,normalize,scoring,search,tests}`, `jobs`, `types`), `importer/` (`import_flow/{mod,validation,commit}`, `organize/{mod,preview,bulk,fs_ops}`, `relocation`, `scan`, `transfer/{mod,sidecars,rollback_and_retire}`, `naming`, `nfo`, `jobs`, `cross_seed`), `acquisition/` (`indexers/{mod,crypto,probe,health}.rs` w/ single-flight `<caps>` cache, `validation/{mod,urls,paths,views}.rs`, `prowlarr.rs`, `history/{mod,blocklist,episodes}.rs`, download clients `clients/{mod,mappings}.rs`, search/grab, shared `search/evaluate.rs` target-release evaluator, split `search/matching/{mod,upgrade/{mod,tests},catalog_index}.rs`, `search/target_search/{mod,context,execute}.rs`, real-time release push `search/push/{mod,scope,target_eval}.rs`, cross-feed ranked `search/rss_sync/{mod,state,candidates}.rs`, split `search/auto_sweep/{mod,pre_air,sweep}.rs`, split `grab/{mod,submit,finalize,types,validation,delayed/{mod,execute}}.rs`, CDH `{mod,tests,manual_import/{mod,tests},path_scan/{mod,tracked,untracked},queue/{mod,recovery},finalize}`, blocklist, delayed grabs), `jobs/` (`mod`, `spec` [`ALL_JOB_SPECS` + dedup-key builders], `types` [`JobContext`, `redact_json_value`, `redact_job_error`], `worker` [attempt-scoped cancel, panic/shutdown safe], `scheduler` [decoupled health loop], `housekeeping` [ReadDb-selected 500-row batches], `tests`), `outbox/` (`mod`, `types`, `enqueue` [SHA-256 >255B dedup key, PG tx advisory lock, `attempts = 0` debounce, `enqueue_retry_in_tx`], `dead_letter` [PII masking, `system.users` topic gating, PG `FOR UPDATE`], `dispatcher` [ordered `(next_attempt_at, id)`, `CancelOnDrop` lease renewal, batched 2-UPDATE recovery & shutdown release], `tests`), `media_servers/` (`mod`, `service`, `testing`, `types`, `refresh`), `notifications/` (`mod`, `service`, `crypto`, `testing`, `dispatch`, `outbox`, `email_outbox`, `validation`, `types`), `settings/` (`mod`, `general`, `auth`, `auth_reconcile`, `automation`, `email`, `metadata/{mod,clients,connection_tests}`, `types/{mod,general,auth,automation,metadata,email}`), `system/` (`mod`, `health`, `topology`, `updates`, `fs_browse`, `changelog`, `logs`, `backups/{mod,archive,config_restore,secret_binding,settings_registry,validation/{mod,domains},key_rotation,db_restore/{mod,validate,swap}}`), `read_models/` (strictly `ReadDb`-only query projections: `browse/{mod,filters,text_match,facets}`, `calendar.rs`, `dashboard.rs`, `discover.rs`, `lookup/{mod,movies,series,enrichment,tests}`, `people/{mod,search,detail,tests}`, `wanted.rs`).

### Strictly 1-Way Sidecars (Never touch Core IAM/Auth/Settings tables directly)
- `requests/` — User media requests, quotas, auto-approval, fulfillment orchestration: `policy/{mod,evaluation,privilege_guard,role_policies,user_policies}.rs` (quota bounds, live-DB profile/quota anti-escalation, advisory locks, atomic prefs), `service/{mod,create,moderation,queries}.rs` (pre-TMDB checks, normalized `series`/`anime` TV scope, live-principal tx verification, SQL `GROUP BY` summaries), `options.rs`, `fulfill.rs`, `fulfill_catalog.rs`, `reconcile.rs`.
- `invites/` — Encrypted invite codes, role/quota grants, redemption via Core IAM contracts: `service.rs` (canonical lock order, fail-closed policy anti-escalation), `preview.rs` (privacy-safe unauthenticated previews), `redeem.rs`, `email.rs` (`InviteEmailOutboxHandler`), `types.rs`.
- `watchlist/` — User watchlists, Plex Discover / MDBList / Trakt sync (`plex_sync.rs`, `mdblist_sync.rs`, `trakt/{mod,link,sync}.rs`), `settings.rs`, `auto_request.rs`, `service.rs`, `jobs.rs`.
- `import_lists/` — MDBList, Trakt, TMDB, Plex, Letterboxd, Simkl, AniList, MyAnimeList, Custom JSON & RSS list sync jobs (`sync/{mod,library_add,request_dispatch}.rs`, `reconcile.rs` fail-closed provenance & `sync_level` cleanup, `resolve.rs` local DB ID/poster cache + `unresolved_count` tracking), anti-exfiltration credential & live-RBAC guards (`validation.rs`), `oauth/{mod,discovery,start,poll,grants}.rs`, `trakt_oauth.rs` (CAS token rotation & browse), `personal/{mod,legacy_migration}.rs` (personal user lists, advisory-locked 15-list cap, per-user shared-list visibility, legacy watchlist migration), and `settings.rs` (advisory-locked multi-user sharing banner & defaults).

---

## 3. Pluggable Target Frameworks (`marquee-integrations`)

Each multi-provider directory keeps its trait, declarative `*Capabilities`, shared helpers, and factory in `mod.rs`, with **one file/module per concrete target**:

| Domain | Directory | Concrete Targets |
| :--- | :--- | :--- |
| Download Clients | `downloads/` | `mod.rs`, `types.rs`, `infohash.rs`, `path_mapping.rs`, `payload.rs`, `qbittorrent/{mod,auth,queue,tests}.rs`, `sabnzbd/{mod,tests}.rs`, `nzbget/{mod,tests}.rs`, `transmission.rs`, `deluge/{mod,rpc,tests}.rs`, `rtorrent/{mod,xmlrpc,tests}.rs`, `blackhole/{mod,scan,tests}.rs` |
| Media Servers | `media_servers/` | `plex/{mod,headers,watchlist}.rs`, `plex/cloud/{mod,types,client,discovery,users,tests}.rs`, `jellyfin.rs`, `silo.rs` |
| Notifications | `notifications/` | `mod.rs`, `capabilities.rs`, `types.rs`, `formatting.rs`, `discord.rs`, `ntfy.rs`, `gotify.rs`, `pushover.rs`, `telegram.rs`, `webhook.rs`, `apprise.rs`, `custom_script.rs`, `email.rs` |
| Import Lists | `lists/` | `http_fetch/{mod,tests}.rs`, `relay_oauth/{mod,types,tests}.rs`, `rss_parser/{mod,extract}.rs`, `mdblist.rs`, `trakt.rs`, `tmdb/{mod,config,tests}.rs`, `plex.rs`, `simkl.rs`, `anilist.rs`, `myanimelist.rs`, `letterboxd.rs`, `custom_json.rs`, `custom_rss.rs` |
| Auth Providers | `auth_providers/` | `oidc.rs` (plus Plex/Jellyfin/Silo helpers in `media_servers/`) |
| Metadata & Indexers | `metadata/`, `indexers/`, `quality_sync/` | `tmdb/{mod,movies,tv,discover,v4,dto/{mod,raw_media,raw_people_discover},tests}.rs`, `tvdb/{mod,series,episodes,search,dto,lang,tests}.rs`, `trakt/{mod,oauth,feeds,dto}.rs`, `tvmaze.rs`, `imdb.rs`, `mdblist/{mod,dto,tests}.rs` (list/account only; global ratings retired), `anime/{mod,anilist,correlate,fribb,xem}.rs`, `indexers/{client/{mod,transport,query,xml,tests},prowlarr/{mod,types,mapping,tests}}.rs`, `quality_sync/{seadex,bad_groups,sync/{mod,bundle,dto,fetch,mapper,raw_payload,tests}}` |

Before calling or modifying any external API, check [`docs/EXTERNAL_API_REFERENCE.md`](./EXTERNAL_API_REFERENCE.md) for official docs and **Never Use** rules.

---

## 4. Frontend Layout (`ui/src/`)

- `ui/src/api/` — Typed endpoint modules + generated `schema.d.ts` (synced from `ui/openapi.json` via `npm run api:gen`).
- `ui/src/lib/` — Shared transport (`api.ts`, `http.ts`), local artwork URL helpers (`artwork.ts`), provider/target descriptors (`integrationDescriptors.ts`, `importListProviders.ts`, `targetPresentation.ts`), formatting, themes, navigation.
- `ui/src/stores/` — Pinia stores (`auth`, `appearance`, `dashboard`, `jobs`, `preferences`, `shell`, `toasts`).
- `ui/src/composables/` — Reactive feature state, SSE subscriptions (`useSseEvent.ts`), filtering, selection, detail/action logic.
- `ui/src/views/` — Route-level page layouts (`account`, `activity`, `auth`, `calendar`, `collections`, `dashboard`, `discover`, `library`, `media`, `people`, `search`, `settings`).
- `ui/src/components/` — Reusable UI primitives, modals, and feature cards.
- `ui/src/__tests__/` — 33 Vitest specs (`vmThreads` pool) including `DomainEvent` parity, responsive/a11y guards, and `frontend-audit-hardening.spec.ts`.

---

## 5. Canonical Shared Helpers (Reuse First — Never Rebuild)

| Layer | Location | Reusable Helpers |
| :--- | :--- | :--- |
| **HTTP / SSRF / Redaction** | `marquee-integrations/src/http/{mod,body,client,ssrf,redact/{mod,url,text}}.rs` | `HttpClientFactory::{get_or_build_no_redirects,get_or_build_public_only_no_redirects,build_public_only_no_redirects}`, `read_limited_{bytes,text,json}`, `deserialize_null_default`, `validate_base_url`, `validate_redirect_target`, `reject_url_credentials`, `is_non_public_ip`, `is_public_origin_url`, `same_url_origin`, `reject_cloud_metadata_url`, `resolve_and_check_ssrf`, `PublicOnlyDnsResolver`, `redact_secrets_in_text`, `redact_url_secrets`, `redact_http_path_secrets`, `cached_long_session_*`, `lists/{http_fetch/{mod,tests}.rs,rss_parser/{mod,extract}.rs}` |
| **Resilience & Rate Limits** | `marquee-integrations/src/resilience.rs` | `HttpResilience::{send_with_retry, send_with_retry_gated, send_with_retry_gated_idempotent, acquire_rate_limit, check_rate_limit, parse_retry_after}` |
| **Metadata Protocol** | `marquee-integrations/src/metadata/mod.rs` | `ConditionalFetch<T>`, `send_with_resilience`, `send_idempotent_post_with_resilience`, `strip_bearer_prefix`, `extract_etag_header`, `validate_relay_base_url`, `normalize_search_query` |
| **Core Catalog, FS & Cache** | `marquee-core/src/{catalog,acquisition,media_fs,http_cache,crypto,settings,system}.rs` | `marquee_domain::quality::merge_probed_audio_languages`, `catalog::load_known_catalog_posters`, `catalog::refresh::series::persist::persist_refreshed_series`, `acquisition::search::evaluate::evaluate_release_for_target`, `acquisition::search::matching::{CatalogMatchIndex, BlocklistLookup}`, `acquisition::cdh::{build_cross_seed_outbox_event, finalize::finalize_imported_tracked_download, discovery::match_bare_episode_in_folder}`, `media_fs::paths::{is_probable_sample_filename, is_ignored_video_extra_filename, is_ignored_system_dir_name}`, `media_fs::os_primitives::{rename_noreplace, open_regular_file_nofollow, sync_parent_dir}`, `media_fs::permissions::resolve_chown_group`, `media_fs::transfer::{atomic_move_noreplace_with_group_fallback, is_case_only_same_file}`, `media_fs::metadata::extract_file_metadata_with_context`, `http_cache::{load_cached_etag, store_cached_etag, prune_expired}`, `SecretKey::{encrypt_with_aad, decrypt_with_aad}`, `settings::{parse_public_url_strict, parse_trusted_proxies_strict, validate_frame_ancestors, canonicalize_ip_net}`, `system::changelog::SemVer`, `SystemService::inspect_fs_type`, `AppRuntime::ensure_path_within_configured_roots_for_library`, `marquee-arr-v3::{parse_strict_positive_i64_array, ArrQuery::get_strict_positive_i64_vec}` |
| **Frontend Primitives** | `ui/src/{lib,composables,components}/` | `lib/api.ts` (`errorMessage`), `lib/importListProviders.ts`, `api/accountLists.ts`, `composables/{useSettingsTab,useUsersAccessSettings,useApiKeysTab,useAuditLogTab,useImportListOAuth,useAccountLists,useReleaseAlerts,useCalendarState}.ts`, `lib/metadataOptions.ts`, `components/primitives/ArchitecturalModal.vue`, `components/common/{ConfirmModal,WhatsNewModal,DataAttributionsCard}.vue`, `components/account/MyListsSection.vue`, `components/library/MassEditBulkActions.vue`, `components/library/views/LibrarySecondaryFilters.vue`, `components/calendar/{CalendarEventRow,CalendarEventChip}.vue`, `components/quality/{SavedProfilesTab,CustomFormatsTab,ReleaseAndDelayTab}.vue`, `components/quality/editor/{AdvancedQualitiesStep,AdvancedFormatsStep}.vue`, `components/settings/{ChannelSecretField,SmtpSettingsCard,NotificationChannelModal}.vue`, `components/settings/downloads/{DownloadHandlingTab,CrossSeedCard,FileHygieneTab}.vue`, `components/settings/iam/{permissions,IamUsersTab,IamRolesTab,IamUserModal,IamRoleModal}.vue`, `components/settings/metadata/{MetadataProvidersCard,MetadataPreferencesCard,ArtworkCacheCard}.vue`, `components/settings/security/{ApiKeyEditModal,SecurityApiKeysTab,SecurityAuditLogTab}.vue`, `components/settings/import-lists/*`, `components/settings/system/*` |

---

## 6. Architectural Guard Tests (Run These When Touching Sensitive Seams)

| Invariant Guarded | Test Location |
| :--- | :--- |
| Core-vs-Sidecar 1-way boundaries, single advisory-lock call per `write_tx`, blocking `std::fs`/`std::thread::sleep` in `async fn`, locked `write_tx_retry` ratchet & Rust `//!` module headers | `crates/marquee-core/tests/sidecar_boundaries.rs` |
| Dual SQLite ↔ PostgreSQL 89-table schema, populated-FK `down()` preservation, PG `VARCHAR(N)` column-length ratchet & rollup parity (incl. `m0029` / `media_artwork`, `m0030` / `indexers.base_url` TEXT, `m0031` / `media_artwork.state` `'evicted'`, `m0032` / `activity_history_episodes`, `download_blocklist_episodes`, `pending_delayed_grabs.download_client_id`, metadata parity columns) | `crates/marquee-db/tests/schema_and_pools/{common,migrations,parity,rollups}.rs` |
| PostgreSQL concurrent `write_tx` lock-ordering & HTTP/Arr-v3/scanner parity (`pg_concurrent_*`, `postgres_parity`, run by `scripts/ci-check.sh` and `.github/workflows/ci-docker.yml`) | `crates/marquee-core/tests/integration/` (`pg_concurrent_*`, `postgres_parity`), `crates/marquee-server/tests/integration/postgres_parity.rs` |
| Zero-Escape RBAC route matrix (`/api/v1/*` + session-only control plane) | `crates/marquee-server/tests/integration/rbac_zero_escape_matrix.rs` |
| Arr v3 compatibility & RBAC parity (`/api/v3/*`) | `crates/marquee-server/tests/integration/arr_v3_ecosystem/` (incl. `slice4_hardening.rs`, `slice4_media_hardening.rs`, `slice4_collections_quality.rs`) |
| OpenAPI 3.1 contract & `ui/openapi.json` / `schema.d.ts` parity | `crates/marquee-server/tests/integration/api_v1_and_openapi.rs` + `api_parity.rs` |
| Proxy trust, Forward-Auth, CSRF, session revocation | `crates/marquee-server/tests/integration/{auth_and_session_security,proxy_and_forward_auth,audit_logging}.rs` |
| Scale import, multi-library routing & >1k SQL batch-chunking invariants | `crates/marquee-core/tests/integration/scale_import_and_routing/` |
| Property-based fuzzing for release/RSS/Torznab/naming parsers | `crates/{marquee-domain,marquee-integrations}/tests/proptest_parsers.rs` |

---

## 7. Living Reference Docs & Skills

- **Living Docs (`docs/`):** [`AGENTS.md`](../AGENTS.md) · [`V2_DESIGN.md`](./V2_DESIGN.md) · [`CODEBASE_MAP.md`](./CODEBASE_MAP.md) · [`EXTERNAL_API_REFERENCE.md`](./EXTERNAL_API_REFERENCE.md) · [`API_INTEGRATIONS.md`](./API_INTEGRATIONS.md)
- **Workspace Skills (`.agents/skills/`):** `marquee-rbac-guard` · `marquee-pluggable-target` · `marquee-migration-and-parity` · `marquee-wave-review` · `marquee-code-audit`
- **Review/Audit Tooling (`scripts/`):** `scripts/ci-check.sh` · `scripts/audit-risk-tier.sh` (deterministic Tier 1/2/3 path classifier for model-depth routing)

---

## 8. Vertical Work & Audit Slices (`<= 2,500` Non-Test Lines Each)

Keep work, pre-commit reviews (`marquee-wave-review`), and incremental audits scoped to **one vertical end-to-end flow plus its direct seams** (`<= 2,500` non-test lines) instead of wide subsystem sweeps:

| Slice ID | Risk Tier | Size Target | Last Audited | Scope (1 Flow + Direct Seams) |
| :--- | :--- | :--- | :--- | :--- |
| `acquisition:cdh-import` | Tier 1 | <= 2,500 | `rc.30` (Slice 1) | `cdh/import_exec`, `cdh/manual_import`, `importer/` (`Move`/`Copy`/`Hardlink` + rollback), `ManualImportModal.vue` |
| `acquisition:grab-and-delay` | Tier 1 | <= 2,500 | `rc.30` (Slice 2) | `grab/submit`, `grab/delayed`, `pending_delayed_grabs` lock order, retries & client pinning |
| `acquisition:history-and-blocklist` | Tier 1 | <= 2,500 | `rc.30` (Slice 3) | `acquisition/history/`, blocklist, episode join tables, `marquee-arr-v3` history/blocklist, ID-array validation |
| `arr-v3:compatibility-bridge` | Tier 1 | <= 2,500 | `rc.30` (Slice 4) | `marquee-arr-v3/{activity,integrations,media,quality,system}`, command/calendar/filesystem/collection/Recyclarr RBAC & parity |
| `acquisition:search-and-indexers` | Tier 1 | <= 2,500 | `rc.30` (Slice 5) | `acquisition/search/`, `integrations/indexers/client`, `InteractiveReleasePickerModal.vue` |
| `iam:users-roles-and-policy-seams` | Tier 1 | <= 2,500 | `rc.30` (Slice 6) | `iam/{users,roles,roles_auth_refs,user_overrides}`, `hooks.rs` (`UserPrivilegeGuard`, `RoleDeleteGuard`, `IamLifecycleHook`), sidecar policy/invite/delegation callers |
| `iam:sessions-keys-and-lockout` | Tier 1 | <= 2,500 | `rc.30` (Slice 7) | `iam/sessions_audit`, `auth/{sessions,api_keys,lockout}`, `external_auth/grants`, `settings/{auth,general}`, `routes/security.rs`, `middleware/extractors.rs` |
| `db:migrations-and-pg-locks` | Tier 1 | <= 2,500 | `rc.30` (Slice 8) | Latest migration `up()`/`down()` with populated FK children, `sqlite_rebuild.rs`, Postgres lock-order & `pg_concurrent_*` tests |
| `media:scanner-and-importer` | Tier 1 | <= 2,500 | `rc.30` (Slice 9) | `scanner/`, `importer/organize/`, `media_fs/`, destructive/alternate file-ops & error-injection tests |
| `targets:relocation` *(Slice 10A)* | Tier 1 | ~2,035 lines | *pending* | `targets/relocation/{mod,preflight,commit,disk,cleanup}.rs`, `routes/media/targets/relocation.rs` (destructive disk moves, collision/rollback recovery, PG lock order) |
| `routing:rules-and-reconcile` *(Slice 10B)* | Tier 1/2 | ~3,200 non-test *(split eval vs reconcile if >2.5k)* | *pending* | `routing/{rules,validation,evaluate,jobs}.rs`, `marquee-domain/src/routing/*`, `routes/routing/{rules,reconcile}.rs` (rule evaluation, collision resolution, reconcile moves) |
| `catalog:merge` *(Slice 11)* | Tier 1 | ~1,090 lines + seams | *pending* | `catalog/merge.rs` (also split `< 800` lines) + FK/sidecar seams (`episodes`, `targets`, `requests`, `watchlist`, `activity_history`, `artwork`) |
| `integrations:http-ssrf` *(Slice 12A)* | Tier 1 | ~2,600 non-test | `rc.25` *(delta)* | `marquee-integrations/src/http/{client,body,ssrf,redact/*}.rs`, `resilience.rs` (delta pass on DNS/IP pinning, redirects, decompression, redaction, circuit breakers) |
| `artwork:storage-sidecar-proxy` *(Slice 12B)* | Tier 1 | ~5,300 non-test *(split storage/sidecar vs proxy)* | `rc.25` *(delta)* | `marquee-integrations/src/artwork/*`, `marquee-core/src/artwork/{storage,proxy,slots,sidecar/*}.rs`, `router/mediacover.rs`, `routes/{media,system}/artwork.rs` (delta pass on path safety, atomic sidecars, HMAC proxy cache, PG slot locks) |

> **Hard-Stop Rule:** Once the remaining Tier 1 slices (`10A`–`12B`) are stamped done, stop proactive cold backend sweeps and shift to live browser E2E smoke tests + staging/Docker soak testing. Thereafter, `marquee-code-audit` fires only when new feature diffs cross the Code Audit Gate thresholds in `AGENTS.md` §5.
