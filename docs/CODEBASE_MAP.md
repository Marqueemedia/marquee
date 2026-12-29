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
| **`marquee-domain`** | `crates/marquee-domain/src/` | Typed IDs (`ids.rs`), string enums (`enums.rs`), permissions (`permissions.rs`), artwork contracts (`artwork.rs`), release `parser/` (`metadata/{mod,tech,language,edition}`, `episodes/{mod,standard,anime}`, `release_group`, `target_match`, `title`, `types`), `quality/` scorer (`scorer/{mod,tests}`, `simple/{mod,catalog,rules/{mod,video_audio,language_groups,anime}}`, `compiled`, `conditions`, `upgrade`, `simulator/{mod,samples,journey}`, `summary`, `categories`, `types`, `resolution`, `release_profiles`), `naming/` templates, `hygiene.rs`, `routing/` (`{mod,evaluate,collision,tests}`), `download_state.rs`, `download_options.rs`, `requests.rs` | `sqlx`/`sea-orm`, `tokio`, `axum`, HTTP clients |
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
- **Libraries, Catalog & Quality:** `libraries/` (`{mod,crud,root_folders,validation,virtual_libraries}`), `artwork/` (`mod`, `proxy`, `revisions`, `slots`, `sidecar/{mod,writer}` [Kodi/Jellyfin/Emby media-folder sidecar export], `storage`, `sync`, `jobs`, `tests`), `catalog/` (`anime_mappings`, `collections/{mod,queries,sync,tests}`, `episodes/{mod,sync,anime_correlation,file_links,queries,tests}`, `jobs/{mod,metadata_refresh,collection_sync}`, `media_items/{mod,upsert,mutations,tests}`, `media_queries` [read-only], `merge/{mod,tests}`, `refresh/{mod,shared,conditional,enrich,movie,rematch,tests,series/{mod,persist,tmdb,tvdb}}`, `sync_jobs`, `types`, `unmatched`, `validation`; global `mdblist_ratings.rs` retired), `targets/` (`batch_read`, `bulk`, `crud/{mod,update,routing_eval,tests}`, `delete`, `exclusions`, `files`, `monitoring`, `quick_add`, `relocation/{mod,preflight,commit,disk,rollback,cleanup}`, `types`, `validation`), `quality/` (`profiles`, `simple_clone`, `custom_formats`, `definitions`, `delay_profiles`, `release_profiles`, `scoring`, `validation/{mod,profiles,rules,tests}`, `sync/{mod,sources,bad_groups,catalog,job,prefilter,apply}`), `tags.rs`, `routing/` (`{mod,rules,validation,evaluate,jobs}`).
- **Files, Acquisition & Jobs:** `media_fs/` (`paths/{mod,validation,disjoint,filters}`, `os_primitives`, `permissions`, `transfer/{mod,copy_and_fallback}`, `recycle_bin`, `metadata`), `scanner/` (`library_scan`, `target_scan`, `target_scan_commit`, `discovery/{mod,walk,grouping,episode_match,tests}`, `scan_indexing`, `label_picker`, `metadata_upsert/{mod,movie,series,rematch}`, `fs_guard`, `persistence`, `tmdb_match/{mod,normalize,scoring,search,tests}`, `jobs`, `types`), `importer/` (`import_flow/{mod,validation,commit}`, `organize/{mod,preview,bulk,fs_ops}`, `relocation`, `scan`, `transfer/{mod,sidecars,rollback_and_retire}`, `naming`, `nfo`, `jobs`, `cross_seed`), `acquisition/` (`indexers/{mod,crypto,probe,health}.rs` w/ single-flight `<caps>` cache, `validation/{mod,urls,paths,views}.rs`, `prowlarr.rs`, `history/{mod,blocklist,episodes}.rs`, download clients `clients/{mod,mappings}.rs`, search/grab, shared `search/evaluate.rs` target-release evaluator, split `search/matching/{mod,upgrade/{mod,tests},catalog_index}.rs`, `search/target_search/{mod,context,execute}.rs`, real-time release push `search/push/{mod,scope,target_eval}.rs`, cross-feed ranked `search/rss_sync/{mod,state,candidates}.rs`, split `search/auto_sweep/{mod,pre_air,sweep}.rs`, split `grab/{mod,submit,finalize,types,validation,delayed/{mod,execute}}.rs`, CDH `{mod,tests,manual_import/{mod,tests},path_scan/{mod,tracked,untracked},queue/{mod,recovery},finalize}`, blocklist, delayed grabs), `jobs/` (`mod`, `spec` [`ALL_JOB_SPECS` + dedup-key builders], `types` [`JobContext`, `redact_json_value`, `redact_job_error`], `worker` [attempt-scoped cancel, panic/shutdown safe], `scheduler` [decoupled health loop], `housekeeping` [ReadDb-selected 500-row batches], `tests`), `outbox/` (`mod`, `types`, `enqueue` [SHA-256 >255B dedup key, PG tx advisory lock, `attempts = 0` debounce, `enqueue_retry_in_tx`], `dead_letter` [PII masking, `system.users` topic gating, PG `FOR UPDATE`], `dispatcher` [ordered `(next_attempt_at, id)`, `CancelOnDrop` lease renewal, batched 2-UPDATE recovery & shutdown release], `tests`), `media_servers/` (`mod`, `service`, `testing`, `types`, `refresh`), `notifications/` (`mod`, `service`, `crypto`, `testing`, `dispatch`, `outbox`, `email_outbox`, `validation`, `types`), `settings/` (`mod`, `general`, `auth`, `auth_reconcile`, `automation`, `email`, `metadata/{mod,clients,connection_tests}`, `types/{mod,general,auth,automation,metadata,email}`), `system/` (`mod`, `health`, `topology`, `updates`, `fs_browse`, `changelog`, `logs`, `backups/{mod,archive,config_restore,secret_binding,settings_registry,validation/{mod,domains},key_rotation,db_restore/{mod,validate,swap}}`), `read_models/` (strictly `ReadDb`-only query projections: `browse/{mod,filters,text_match,facets}`, `calendar.rs`, `dashboard.rs`, `discover.rs`, `lookup/{mod,movies,series,enrichment,tests}`, `people/{mod,search,detail,tests}`, `wanted.rs`).

### Strictly 1-Way Sidecars (Never touch Core IAM/Auth/Settings tables directly)
- `requests/` — User media requests, quotas, auto-approval, fulfillment orchestration: `policy/{mod,evaluation,privilege_guard,role_policies,user_policies}.rs` (quota bounds, live-DB profile/quota anti-escalation, advisory locks, atomic prefs), `service/{mod,create,moderation,queries}.rs` (pre-TMDB checks, normalized `series`/`anime` TV scope, live-principal tx verification, SQL `GROUP BY` summaries), `options.rs`, `fulfill.rs`, `fulfill_catalog.rs`, `reconcile.rs`.
- `invites/` — Encrypted invite codes, role/quota grants, redemption via Core IAM contracts: `service.rs` (canonical lock order, fail-closed policy anti-escalation), `preview.rs` (privacy-safe unauthenticated previews), `redeem.rs`, `email.rs` (`InviteEmailOutboxHandler`), `types.rs`.
- `watchlist/` — User watchlists, Plex Discover / MDBList / Trakt sync (`plex_sync.rs`, `mdblist_sync.rs`, `trakt/{mod,link,sync}.rs`), `settings.rs`, `auto_request.rs`, `service.rs`, `jobs.rs`.
- `import_lists/` — MDBList, Trakt, TMDB, Plex, Letterboxd, Simkl, AniList, MyAnimeList, Custom JSON & RSS list sync jobs (`sync/{mod,library_add,request_dispatch}.rs`, `reconcile.rs` fail-closed provenance, `ImportListTargetLifecycleHook`, & `sync_level` cleanup, `resolve.rs` local DB ID/poster cache + `unresolved_count` tracking), anti-exfiltration credential & live-RBAC guards (`validation.rs`), `oauth/{mod,discovery,start,poll,grants}.rs`, `trakt_oauth.rs` (CAS token rotation & browse), `personal/{mod,legacy_migration}.rs` (personal user lists, advisory-locked 15-list cap, per-user shared-list visibility, legacy watchlist migration), and `settings.rs` (advisory-locked multi-user sharing banner & defaults).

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
| **Frontend Primitives** | `ui/src/{lib,composables,components}/` | `lib/api.ts` (`errorMessage`), `lib/importListProviders.ts`, `api/accountLists.ts`, `composables/{useSettingsTab,useUsersAccessSettings,useApiKeysTab,useAuditLogTab,useImportListOAuth,useAccountLists,useReleaseAlerts,useCalendarState}.ts`, `lib/metadataOptions.ts`, `components/primitives/ArchitecturalModal.vue`, `components/common/{ConfirmModal,WhatsNewModal,DataAttributionsCard}.vue`, `components/account/MyListsSection.vue`, `components/library/MassEditBulkActions.vue`, `components/library/views/LibrarySecondaryFilters.vue`, `components/calendar/{CalendarEventRow,CalendarEventChip}.vue`, `components/quality/{SavedProfilesTab,CustomFormatsTab,ReleaseAndDelayTab}.vue`, `components/quality/editor/{SimpleModeEditor,SimpleStrategyAndTimelineStep,SimplePlaybackAndLanguageStep,SimpleGroupsAndExtrasStep,AdvancedQualitiesStep,AdvancedFormatsStep,LiveReleaseSimulator}.vue`, `components/quality/sync/ScopedCommunityImportModal.vue`, `components/settings/{ChannelSecretField,SmtpSettingsCard,NotificationChannelModal}.vue`, `components/settings/downloads/{DownloadHandlingTab,CrossSeedCard,FileHygieneTab}.vue`, `components/settings/iam/{permissions,IamUsersTab,IamRolesTab,IamUserModal,IamRoleModal}.vue`, `components/settings/metadata/{MetadataProvidersCard,MetadataPreferencesCard,ArtworkCacheCard}.vue`, `components/settings/security/{ApiKeyEditModal,SecurityApiKeysTab,SecurityAuditLogTab}.vue`, `components/settings/import-lists/*`, `components/settings/system/*` |

---

## 6. Architectural Guard Tests (Run These When Touching Sensitive Seams)

| Invariant Guarded | Test Location |
| :--- | :--- |
| Core-vs-Sidecar 1-way boundaries, single advisory-lock call per `write_tx`, blocking `std::fs`/`std::thread::sleep` in `async fn`, locked `write_tx_retry` ratchet, 100% `scripts/audit-slices.tsv` coverage & Rust `//!` module headers | `crates/marquee-core/tests/sidecar_boundaries.rs` |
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
- **Review/Audit Tooling (`scripts/`):** `scripts/ci-check.sh` · `scripts/audit-slices.tsv` (19-slice 100%-coverage manifest) · `scripts/audit-risk-tier.sh` (`--status`, `--verify-manifest`, `--wave-brief`, `--slice-brief <id>`, `--feature-brief <base> [--spec <doc>]`)

---

## 8. Vertical Work & Steady-State Delta Audit Slices (Audit System v2)

All 12 initial full-repo cold sweeps (`rc.13`–`rc.30+`, Slices `1`–`12B`) are complete. **Hard-Stop Rule on Cold Sweeps:** Never run proactive cold directory sweeps on untouched slices. Instead, [`scripts/audit-slices.tsv`](../scripts/audit-slices.tsv) partitions 100% of non-generated source and `crates/*/data/*` files across **19 canonical slices** (enforced by `sidecar_boundaries.rs`), and [`scripts/audit-risk-tier.sh`](../scripts/audit-risk-tier.sh) tracks **per-slice dirty deltas** via `Audit-Slices:` commit trailers while packing zero-token briefs so subagents finish in **2–4 turns**.

### Quota-Disciplined Model Routing (`NEVER` Pass `Model: "inherit"` to `research` Subagents)

| Activity | Human Top-Level Session | `research` Subagent `Model` & Fan-Out Cap |
| :--- | :--- | :--- |
| **Daily Wave Coding, UI & Tests** | `Orchestrator (Neon)` *(Med/High planner + Helium/Hydrogen executor)* or `Gemini Neon (Med/High)` | Intermediate feature waves (`1..N-1`): `0` `"pro"` subagents (local CI/nextest + optional `"flash"` on migrations/FS). Standalone 1-commit waves (`--wave-brief`): `0` (`<200L` T2 / `<500L` T3), `1 × "flash_lite"` (`>=500L` T3), `1 × "flash"` (T2 or `<80L` T1), `1 × "pro"` (`>=80L` standalone T1) |
| **Post-Feature / Tripped-Slice Delta Audit** | `Gemini Neon (High)` | `--feature-brief` / `--slice-brief`: `1 × "flash"` (T2 delta), `1 × "pro"` (`<400L` T1 delta), **max `2 × "pro"`** (`>=400L` T1, Hub+Spoke feature, or `REWRITE`) |
| **Cold Architecture Spec / Elusive Deadlock** | `Gemini Neon (Extra)` or `Gemini Carbon (High)` *(single pass only; never leave pinned for routine coding)* | Explicit `"pro"` only when delegating (**never** `"inherit"`, preventing nested `Orchestrator`/`XHigh` loops) |

### Canonical 19-Slice Manifest Summary (Live Baselines via `./scripts/audit-risk-tier.sh --status`)

| # | Slice ID | Tier | Gate Trigger | Core Flow & Critical Seams |
| :--- | :--- | :--- | :--- | :--- |
| 1 | `acquisition:cdh-import` | Tier 1 | `+400L` / `10f` | `acquisition/{cdh,clients}`, `importer/{import_flow,transfer}`, Move/Copy/Hardlink rollback, download-root confinement |
| 2 | `acquisition:grab-and-delay` | Tier 1 | `+400L` / `10f` | `acquisition/grab/*`, `download_{options,state}`, Submitting CAS, `pending_delayed_grabs` PG lock order, `daily_fast_bypass` |
| 3 | `acquisition:history-and-blocklist` | Tier 1 | `+400L` / `10f` | `acquisition/history/*`, episode join tables, infohash/protocol blocklist parity, 4-case bulk ID arrays |
| 4 | `acquisition:search-and-indexers` | Tier 1 | `+400L` / `10f` | `acquisition/{search,indexers,prowlarr}`, `integrations/indexers/*`, rollup===search scoring parity, GUID/URL redaction |
| 5 | `arr-v3:compatibility-bridge` | Tier 1 | `+400L` / `10f` | `marquee-arr-v3/src/*`, zero direct SeaORM, RBAC >= `/api/v1/*`, Recyclarr/Profilarr/nzb360/Overseerr parity |
| 6 | `iam:users-roles-and-hooks` | Tier 1 | `+400L` / `10f` | `iam/*` (excl. `sessions_audit`), `hooks.rs`, `permissions.rs`, canonical PG IAM lock order, `UserPrivilegeGuard`, last-Admin lockout |
| 7 | `auth:sessions-providers-and-edge` | Tier 1 | `+400L` / `10f` | `auth/*`, `iam/sessions_audit`, `external_auth/*`, `settings/{auth,general}`, `server/{middleware,proxy}`, `SessionUser` control plane, CSRF, SSE |
| 8 | `system:backups-and-crypto` | Tier 1 | **`1L` (critical)** | `system/backups/*`, `crypto.rs`, `config_store.rs`, ChaCha20-Poly1305 AAD/key rotation, signed snapshots, `settings_registry` round-trip |
| 9 | `db:migrations-pools-and-rollups` | Tier 1 | **`1L` (`migration/*`)** | `marquee-db/{migration,pools,rollups,pagination}`, `sqlite_rebuild.rs` index/FK parity, populated-FK `down()`, offline rollups |
| 10 | `media:scanner-organize-and-fs` | Tier 1 | `+400L` / `10f` | `scanner/*`, `importer/organize/*`, `media_fs/*`, `system/fs_browse.rs`, `mediainfo/*`, nofollow/cap_std confinement,NAS unmount guard |
| 11 | `targets:relocation-and-delete` | Tier 1 | `+400L` / `10f` | `targets/{relocation/*,delete.rs,files.rs}`, `routing/jobs.rs`, `routes/.../{relocation,files,reconcile}`, destructive moves/deletes, `TargetLifecycleHook` |
| 12 | `catalog:merge-and-rematch` | Tier 1 | `+400L` / `10f` | `catalog/merge/*`, `catalog/refresh/{rematch,shared}.rs`, `unmatched.rs`, `catalog:media` lock order, full FK/sidecar remapping |
| 13 | `integrations:http-ssrf-and-artwork` | Tier 1 | `+400L` / `10f` | `integrations/{http,resilience,artwork}`, `core/{artwork,http_cache}`, `router/mediacover.rs`, SSRF IP pinning, bounded decode, redaction, PG slot locks |
| 14 | `quality-and-routing:rules-and-sync` | Tier 2 | `+1,200L` | `domain/{data/*,quality,parser,naming,routing}`, `core/{quality,routing,libraries,tags,bootstrap}`, `integrations/quality_sync`, 6-pipeline & RC serde/boot-repair parity |
| 15 | `catalog-and-targets:metadata-and-crud` | Tier 2 | `+1,200L` | Non-merge `catalog/*`, non-destructive `targets/*`, `integrations/metadata/*`, `ConditionalFetch`, stub→hydrated profile promotion |
| 16 | `core:jobs-outbox-and-integrations` | Tier 2 | `+1,200L` | `core/{jobs,outbox,notifications,media_servers,settings,runtime}`, `integrations/{downloads,notifications,media_servers,email}`, `ALL_JOB_SPECS` |
| 17 | `sidecars:requests-invites-and-lists` | Tier 2 | `+1,200L` | `core/{requests,invites,watchlist,import_lists}`, `integrations/lists/*`, 1-way Core contracts, live `!user.disabled` & anti-escalation |
| 18 | `ui:stateful-and-settings` | Tier 2 | `+1,200L` | `ui/src/{views/{settings,auth,activity},components/{quality,settings},stores,composables,api,lib/{api,http}.ts}`, deep-links & `'any'` visibility |
| 19 | `read-models-and-ui:display-and-shell` | Tier 3 | *Exempt* | `core/read_models/*`, diagnostic `system/*`, display routes/components/locales (`ReadDb`-only `GET`, 390px/768px responsive, CI + Vitest) |
