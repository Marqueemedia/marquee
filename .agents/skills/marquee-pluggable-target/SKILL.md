---
name: marquee-pluggable-target
description: >-
  Runbook for designing, refactoring, or adding pluggable integration targets in
  Marquee v2 (Media Servers such as Plex/Jellyfin/Silo, Download Clients,
  Notification Channels, Import List Providers, Metadata/Auth Providers).
  Activate whenever adding a new external service target or splitting an
  integration adapter in marquee-integrations, marquee-core, or ui/.
---

# Marquee v2 — Pluggable Target Integration Runbook

Every multi-provider integration in Marquee v2 follows the **"Framework at the Top, One Target per File"** pattern proven in `crates/marquee-integrations/src/downloads/`.

## Canonical References
- Live Codebase Map: [docs/CODEBASE_MAP.md](../../../docs/CODEBASE_MAP.md)
- External API Reference (Current / Future / **Never Use**): [docs/EXTERNAL_API_REFERENCE.md](../../../docs/EXTERNAL_API_REFERENCE.md)
- Gold-Standard Reference Adapter: [crates/marquee-integrations/src/downloads/mod.rs](../../../crates/marquee-integrations/src/downloads/mod.rs)

## Architecture Rules

1. **Framework at the Top (`mod.rs`), Concrete Targets in Dedicated Files/Submodules:**
   - `mod.rs` defines the trait, a pure declarative `*Capabilities` struct + `capabilities(kind)` lookup function, shared DTOs/helpers, and a single `build_*` factory.
   - Each target lives in its **own file/folder** (e.g., `media_servers/{plex/, jellyfin.rs, silo.rs}`, `notifications/{discord,ntfy,gotify,pushover,telegram,webhook}.rs`, `lists/{mdblist,trakt}.rs`).
   - **Scope-Driven Provider Layout (Mirror `tmdb/` / `tvdb/` / `trakt/`):** Multi-capability providers with distinct endpoint domains MUST start as a submodule directory by responsibility rather than one giant file:
     - `mod.rs` — Client struct, auth/session lifecycle, HTTP transport, `test_connection`, re-exports.
     - `dto.rs` — Public DTOs, error enums, zeroizing secret wrappers, and wire `Raw*` deserializers.
     - `<domain>.rs` — Cohesive endpoint groups (e.g. `movies.rs`, `tv.rs`, `series.rs`, `episodes.rs`, `search.rs`, `oauth.rs`, `feeds.rs`).
   - **Rule of Two (No Duplicated Parallel Paths):** Whenever adding a **2nd** provider/path that writes to the same core tables (e.g., TVDB alongside TMDB in `catalog/refresh/series.rs`) or uses the same protocol pattern (metadata relay, ETag 304, OAuth Device Flow), **extract the shared persistence/transport/UI helper FIRST**, then wire both callers through it. Never copy-paste the first provider's `write_tx` or polling loop.
   - `marquee-core` orchestrators branch on **capabilities**, never on concrete provider/client variants, and **never** perform raw `reqwest` HTTP calls.

2. **Canonical Shared Helpers (Reuse — Never Rebuild):**
   - **HTTP, SSRF & Redaction (`crates/marquee-integrations/src/http/`):**
     - `ssrf.rs`: `validate_base_url`, `same_url_origin`, `reject_cloud_metadata_url`, `reject_cloud_metadata_proxy_url`, `is_blocked_metadata_ip`, `is_ssrf_blocked_error`.
     - `redact.rs`: `redact_secrets_in_text`, `redact_url_secrets`, `redact_urls_in_text`, `redact_additional_params`.
     - `mod.rs`: `HttpClientFactory::get_or_build_no_redirects`, `read_limited_bytes` / `read_limited_text` / `read_limited_json`, `cache_secret_digest`, `cached_long_session_*` + `long_session_lock`.
   - **Resilience (`crates/marquee-integrations/src/resilience.rs`):** `HttpResilience::{send_with_retry, send_with_retry_gated, acquire_rate_limit, check_rate_limit, parse_retry_after}`. *(Note: never wrap non-idempotent rotating OAuth token refreshes in auto-retry — use `acquire_rate_limit` only.)*
   - **Metadata Client Helpers (`crates/marquee-integrations/src/metadata/mod.rs`):** `ConditionalFetch<T>`, `send_with_resilience`, `strip_bearer_prefix`, `extract_etag_header`, `validate_relay_base_url`, `normalize_search_query`, `deserialize_null_default`.
   - **Core Catalog & Cache Helpers (`crates/marquee-core/src/`):**
     - `catalog::load_known_catalog_posters` — chunked read-only local catalog poster lookup by TMDB IDs (used by watchlist & import list syncs).
     - `catalog::refresh::series::persist_refreshed_series` + `is_anime_like_series` — unified atomic `write_tx` series persistence for TMDB & TVDB.
     - `http_cache::{load_cached_etag, store_cached_etag}` — persistent ETag cache.
     - `crypto::SecretKey::{encrypt_with_aad, decrypt_with_aad}` — ChaCha20-Poly1305 per-row AAD encryption.
   - **Frontend Helpers (`ui/src/`):**
     - `lib/api.ts` / `lib/http.ts` — `ApiClientError`, `errorMessage`, subpath-safe transport.
     - `composables/useTraktDeviceAuth.ts` — shared OAuth Device Code polling/deadline/clipboard/unmount state machine.
     - `lib/metadataOptions.ts` — canonical `METADATA_LANGUAGE_OPTIONS` & `METADATA_REGION_OPTIONS`.
     - `components/primitives/ArchitecturalModal.vue` & `components/common/ConfirmModal.vue` — accessible modals (never hand-roll `<div role="dialog">`).

3. **Strict External HTTP & Security Hygiene (`marquee-integrations`):**
   - Check [docs/EXTERNAL_API_REFERENCE.md](../../../docs/EXTERNAL_API_REFERENCE.md) **before** calling any external endpoint to verify official docs and **Never Use** rules (e.g., Jellyfin `Authorization: MediaBrowser ...` instead of `X-Emby-Token`; Silo native `/api/v2/` instead of deprecated `/api/v1/*` or Jellyfin compat port; Plex persistent `X-Plex-Client-Identifier` and never `force=1` on routine imports).
   - Always use `HttpClientFactory::get_or_build_no_redirects(...)` (never unpooled `build(...)` with automatic redirects) + `reject_cloud_metadata_url(...)` pre-flight.
   - Wrap outbound calls in `HttpResilience` (rate limiting, `Retry-After`, circuit breaker) and cap response bodies with `read_limited_json` / `read_limited_text`.
   - Redact URLs/tokens in every error path (`e.without_url()`, `redact_url_secrets`, `redact_secrets_in_text`) and wrap secrets in `SecretString` with per-row ChaCha20-Poly1305 AAD in `marquee-core`.
   - Zero `openssl-sys`, zero `native-tls`, zero process-global `OnceLock` mutable caches.

4. **Adding a New Target (End-to-End Checklist):**
   1. **Domain:** Add enum variant in `crates/marquee-domain/src/enums.rs` (`define_str_enum!`).
   2. **Database:** Add a dual SQLite + PostgreSQL migration widening the table's `CHECK` constraint (activate `marquee-migration-and-parity` skill for `sqlite_rebuild.rs` index preservation).
   3. **Integrations:** Add `<target>.rs` with `//!` module header + `///` quirk docs, register capabilities + factory entry in `mod.rs`, and add `wiremock` unit tests covering auth, happy path, rate limits (`429`/`Retry-After`), error classification, and secret redaction.
   4. **Core & Server:** Ensure `marquee-core` handles the target generically via capabilities; update `utoipa` schemas if any DTO changes; regenerate `ui/openapi.json` & `ui/src/api/schema.d.ts`.
   5. **Frontend:** Add the target to the provider descriptor map (label, default port/placeholder, fields, capabilities) and i18n (`ui/src/i18n/locales/en.json`), preserving mobile-first invariants (`390px`/`768px`, `text-base sm:text-sm`).
   6. **Catalog:** Update [docs/EXTERNAL_API_REFERENCE.md](../../../docs/EXTERNAL_API_REFERENCE.md) with the new target's Current Usage, Possible Future Usage, and Never Use entries.

## Verification Checklist
```bash
cargo nextest run -P fast -p marquee-domain -p marquee-integrations -p marquee-core
cargo clippy --workspace --all-targets -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
cargo deny check
cd ui && npm run typecheck && npm test
```
