# Multi-User Import Lists & Visibility — Developer Technical Specification

> **Status:** Approved Design (Decisions Locked In — Ready for Implementation)  
> **Plain-language overview:** See [USER_LISTS_OVERVIEW.md](./USER_LISTS_OVERVIEW.md).  
> **Architectural baseline:** Grounded in [AGENTS.md](../AGENTS.md) and [CODEBASE_MAP.md](./CODEBASE_MAP.md).

---

## 1. Goals & Non-Goals

### Goals
1. **Zero-friction single-user default:** On a 1-user (admin-only) instance, global Import Lists continue to work identically to today with no extra setup.
2. **Unified provider engine for all users:** Every `ImportListProviderType` (`mdblist`, `trakt`, `tmdb`, `plex`, `letterboxd`, `custom_json`, `custom_rss`, `simkl`, `anilist`, `myanimelist`) and OAuth flow (`oauth.rs` / `trakt_oauth.rs` via Marquee Relay OAuth) becomes usable by individual users on their own User Settings page.
3. **Safe 1-user → multi-user transition:** Detecting `active_user_count > 1` with existing global Import Lists triggers a one-time admin sharing banner (`share_all`, `admin_only`, or `per_list`) with a privacy-safe default until resolved.
4. **Show / Hide per user:**
   - List owners (admin or user) can toggle `show_on_discover` (background-only vs. visible shelf).
   - Any user can hide/unhide a shared global Admin list from their own Discover view without mutating the list for other users.
5. **Strict RBAC & sidecar isolation:** Preserve Marquee v2's Zero-Escape RBAC, Interactive Session Control Plane, dual SQLite + PostgreSQL parity, `ReadDb`/`WriteDb` separation, and Core-vs-Sidecar boundaries.

### Non-Goals (Phase 1)
- User-to-user list sharing (only Admin global lists can be shared with all users; personal lists are strictly private to `owner_user_id`).
- Removing Admin global Import Lists on multi-user servers (admins still need server-wide `add_to_library` automation and optional shared shelves).

---

## 2. Current State in Codebase

| Component | Current Implementation | Gap for Multi-User Lists |
| :--- | :--- | :--- |
| **Schema (`import_lists`)** | `crates/marquee-db/src/entities/import_lists.rs` already has `show_on_discover`, `discover_sort_order`, `action` (`browse_only`, `add_to_library`, `create_request`), `secret_enc`, `request_user_id`. | No `owner_user_id` (all lists are implicitly global/admin), no `shared_with_users` flag, no per-user hide table. |
| **Discover Shelves** | `ReadModelService::list_discover_shelves_catalog()` (`crates/marquee-core/src/read_models/discover.rs`) returns all enabled `import_lists` with `show_on_discover = true`. | Not scoped by `ActorContext` / `UserId`; exposes all global lists to every user unconditionally. |
| **OAuth Broker** | `crates/marquee-core/src/import_lists/{oauth.rs, trakt_oauth.rs}` supports Marquee Relay PKCE OAuth for Trakt, Plex, TMDB, Simkl, AniList, MyAnimeList. | Routes under `/api/v1/import-lists/providers/*` are currently gated by `Permission::SystemSettings` (admin-only). |
| **Watchlist Sidecar** | `crates/marquee-core/src/watchlist/` supports per-user Plex (PIN), MDBList (BYO API key), Trakt (legacy BYO Device Code only). | Trakt watchlist still expects removed global Metadata BYO keys instead of Relay OAuth; limited to 3 providers & watchlists only. |
| **Permissions** | `crates/marquee-domain/src/permissions.rs` defines 13 canonical `Permission` variants. | No dedicated permission to toggle personal import lists per role (or can gate on a new `lists.personal` or `requests.create` — see §5). |

---

## 3. Data Model & Dual-DB Schema Migration (SQLite + PostgreSQL)

All schema changes live in a single new SeaORM migration in `crates/marquee-db/src/migration/` that passes CI on both **SQLite** and **PostgreSQL** (using `sqlite_rebuild.rs` if any SQLite table rebuild is required, though additive columns + new table work cleanly via `ALTER TABLE ADD COLUMN` + `CREATE TABLE` on both engines).

### 3.1 Extend `import_lists`

| Column | Type (SQLite / PG) | Default | Meaning |
| :--- | :--- | :--- | :--- |
| `owner_user_id` | `TEXT NULL` / `TEXT NULL` (FK → `users.id` `ON DELETE CASCADE`) | `NULL` | `NULL` = **Global Admin List** (managed in Settings → Import Lists). `Some(user_id)` = **Personal User List** (managed in User Settings → My Lists). |
| `shared_with_users` | `BOOLEAN NOT NULL` | `FALSE` | Only meaningful when `owner_user_id IS NULL`. `TRUE` = visible to non-admin users on Discover (unless hidden per-user). `FALSE` = Admin-only. Personal lists (`owner_user_id IS NOT NULL`) always enforce `shared_with_users = FALSE`. |

**Indexes to add:**
- `idx_import_lists_owner_user_id` on `(owner_user_id)` — fast lookup of a user's personal lists and global lists (`owner_user_id IS NULL`).
- `idx_import_lists_discover_visibility` on `(enabled, show_on_discover, owner_user_id, shared_with_users)` — fast Discover shelf catalog projection.

> **Backfill rule for existing rows:** Existing rows get `owner_user_id = NULL` and `shared_with_users = FALSE` (privacy-safe default). On a 1-user instance, the single user is an effective Admin, so they continue to see all global lists immediately with zero regression.

### 3.2 New Table: `user_import_list_preferences`

Stores per-user Show/Hide overrides (and optional per-user sort order) for **shared global lists** (and optionally built-in shelves later):

```sql
CREATE TABLE user_import_list_preferences (
    user_id         TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    import_list_id  BIGINT NOT NULL REFERENCES import_lists(id) ON DELETE CASCADE,
    hidden          BOOLEAN NOT NULL DEFAULT FALSE,
    updated_at      TIMESTAMP WITH TIME ZONE NOT NULL,
    PRIMARY KEY (user_id, import_list_id)
);

CREATE INDEX idx_user_import_list_prefs_list
    ON user_import_list_preferences (import_list_id);
```

- Uses `OnConflict::columns([UserId, ImportListId]).update_columns([Hidden, UpdatedAt])` for dual-DB atomic upserts.
- Note on `ON DELETE CASCADE`: Deleting a user cleanly removes both their personal `import_lists` (and cascaded `import_list_items` / `import_list_tags`) and their `user_import_list_preferences`.

### 3.3 `ConfigStore` Setting for Multi-User Transition Banner

Register a typed `SettingDescriptor` in `ConfigStore` (never raw `settings` writes):

- Key: `import_lists.multi_user_share_prompt`
- Values (enum):
  - `"pending"` *(default)* — banner is eligible to show once `non_admin_user_count > 0` (or `total_user_count > 1`) AND at least one global `import_lists` row exists.
  - `"resolved"` — admin has chosen *Share all*, *Keep private (Admin only)*, or *Choose per list* (or dismissed). Banner never reappears.
- Optional server cap setting: `import_lists.max_personal_lists_per_user` (default `15`, range `1..=50`).

---

## 4. Visibility & Transition State Machine

### 4.1 When Does the Admin Banner Show?
Computed read-only via `ReadDb` (no DB writes during `GET`):

```text
show_multi_user_banner =
    actor.is_effective_admin()
    && config_store.get("import_lists.multi_user_share_prompt") == "pending"
    && total_user_count > 1
    && global_import_list_count > 0
```

When the admin clicks a banner action (`POST /api/v1/import-lists/multi-user-sharing`):
- `mode = "share_all"`: Inside one `write_tx`, sets `shared_with_users = TRUE` on all `import_lists WHERE owner_user_id IS NULL` and sets `import_lists.multi_user_share_prompt = "resolved"`.
- `mode = "admin_only"`: Inside one `write_tx`, sets `shared_with_users = FALSE` on all `import_lists WHERE owner_user_id IS NULL` and sets `import_lists.multi_user_share_prompt = "resolved"`.
- `mode = "per_list"` (or `"dismiss"`): Sets `import_lists.multi_user_share_prompt = "resolved"` and leaves per-list `shared_with_users` values as-is for manual toggling.

### 4.2 Discover Shelf Visibility Matrix (`ReadModelService`)

Update `list_discover_shelves_catalog(&self, actor: &ActorContext)` and `discover_shelf_for_user(&self, actor: &ActorContext, shelf_id: &str, ...)`:

| List Ownership | `enabled && show_on_discover` | Who Can See & Query It? |
| :--- | :--- | :--- |
| **Global (`owner_user_id IS NULL`)**, `shared_with_users = FALSE` | `true` | Effective Admins **only** (unless that admin hid it in `user_import_list_preferences`). |
| **Global (`owner_user_id IS NULL`)**, `shared_with_users = TRUE` | `true` | **All authenticated users**, minus any user with `user_import_list_preferences.hidden = TRUE` for that list. |
| **Personal (`owner_user_id = Some(U)`)** | `true` | **Strictly user `U` only** (even admins do not see another user's private personal list on Discover). |
| **Any list** | `false` | **Nobody on Discover** (runs silently in background if `enabled = true`). |

> **Security invariant:** `discover_shelf_for_user` MUST enforce the exact same visibility predicate when fetching items for `import_list:{id}` — returning `404 Not Found` (not `403`, to avoid ID enumeration) if the caller cannot view that list.

---

## 5. RBAC, Permissions & Security Invariants

Following `AGENTS.md` §2.7 and `.agents/skills/marquee-rbac-guard`:

### 5.1 Permission Model
Option A *(recommended — explicit admin toggle)*:
- Add a new canonical `Permission::PersonalLists` (`"lists.personal"`) to `marquee-domain::Permission`.
  - Default role seeding (`bootstrap`): granted to `Admin` and `User` roles; omitted from restricted/guest roles.
  - Gives admins a single checkbox in **Settings → Roles** to enable or disable personal Import Lists per role.
- *(Alternative Option B: reuse `Permission::RequestsCreate` if we don't want a 14th permission — but Option A lets an admin allow requests without allowing external list syncing, or allow browse-only personal lists without allowing requests.)*

### 5.2 Action & Field Enforcement for Personal Lists
When `owner_user_id = Some(actor.user_id)`:
1. **`action` restriction:**
   - `ImportListAction::AddToLibrary` is **rejected (`403 Forbidden`)** on personal lists (even if the user is an admin; server-wide `AddToLibrary` belongs on global lists).
   - `ImportListAction::CreateRequest` requires `actor.has(Permission::RequestsCreate)` (re-verified live inside `write_tx` via `resolve_actor_permissions_tx`, and re-checked at sync execution time before creating each request!).
   - `ImportListAction::BrowseOnly` is always allowed when the user has `Permission::PersonalLists`.
2. **Forced invariants on personal lists:**
   - `owner_user_id` is always stamped from `actor.user_id` (never trusted from request body).
   - `request_user_id` is always stamped as `Some(actor.user_id)` so `CreateRequest` attributes requests to the list owner and enforces their quota & auto-approve rules.
   - `shared_with_users` is forced to `false`.
   - `target_library_id`, `quality_profile_id`, `root_folder_id`, `monitored`, `search_on_add`, `tag_ids` are ignored / cleared (`None` / `false` / empty).
   - `max_items_per_sync` and `sync_interval_minutes` are clamped to safe server bounds (e.g. min interval `60` min, max items `100`) to protect outbound rate limits.
   - Per-user list count cap enforced inside `write_tx` against `import_lists.max_personal_lists_per_user`.

### 5.3 Interactive Session Control Plane
All personal list mutations and OAuth endpoints **MUST reject `AuthMethod::ApiKey`** (interactive cookie session only), matching `/account/{plex,mdblist,trakt}*` and `/import-lists/providers/trakt/oauth/*`:
- `GET/POST/PUT/DELETE /api/v1/account/lists*`
- `POST /api/v1/account/lists/oauth/*`
- `PUT /api/v1/discover/shelves/{id}/visibility`

### 5.4 Secrets & OAuth Grant Scoping
- Every personal list's OAuth token / BYO API key is encrypted with ChaCha20-Poly1305 in `import_lists.secret_enc` (never stored in `user_identities`, which remains strictly login-only).
- **Critical OAuth grant binding:** In `ImportListService`'s `moka` caches (`provider_oauth_pending`, `provider_oauth_grants`, `trakt_pending_codes`, `trakt_oauth_grants`), bind every pending state and grant to `actor_user_id: UserId` so User B can never redeem an `oauth_grant_id` initiated by User A.

---

## 6. HTTP API Surface (`/api/v1/*`)

All routes annotated with `utoipa` and reflected in `ui/openapi.json` → `ui/src/api/schema.d.ts`.

### 6.1 Global Admin Import Lists (Existing + Extensions)
- `GET /api/v1/import-lists` (`ReadDb`, `SystemSettings`):
  - Returns only global lists (`owner_user_id IS NULL`), plus `multi_user_banner: { show: bool, non_admin_user_count: i64 }`.
  - Each `ImportListView` adds `shared_with_users: bool`.
- `POST /api/v1/import-lists` / `PUT /api/v1/import-lists/{id}` (`WriteDb`, `SystemSettings`):
  - Accepts `shared_with_users: bool`.
- `POST /api/v1/import-lists/multi-user-sharing` (`WriteDb`, `SystemSettings`, interactive session):
  - Body: `{ "mode": "share_all" | "admin_only" | "per_list" | "dismiss" }`.

### 6.2 Personal User Lists (New — Interactive Session Only)
- `GET /api/v1/account/lists` (`ReadDb`, `PersonalLists`, interactive session):
  - Returns the caller's personal lists (`owner_user_id = actor.user_id`) + list of available shared global lists with the caller's current `hidden` flag (so users can manage Show/Hide for both in one place).
- `POST /api/v1/account/lists` (`WriteDb`, `PersonalLists`, interactive session)
- `PUT /api/v1/account/lists/{id}` (`WriteDb`, `PersonalLists`, interactive session) — verifies `owner_user_id == Some(actor.user_id)`.
- `DELETE /api/v1/account/lists/{id}` (`WriteDb`, `PersonalLists`, interactive session) — verifies `owner_user_id == Some(actor.user_id)`.
- `POST /api/v1/account/lists/{id}/test` (`ReadDb`, `PersonalLists`, interactive session) — dry-run fetch without holding a DB transaction.
- `POST /api/v1/account/lists/{id}/sync` (`WriteDb`, `PersonalLists`, interactive session) — enqueues `JOB_IMPORT_LIST_SYNC` (`202 Accepted` `{ job_id }`), scoped to owner.
- `GET /api/v1/account/lists/oauth/providers` (`ReadDb`, `PersonalLists`, interactive session) — returns Relay OAuth provider availability.
- `POST /api/v1/account/lists/oauth/{provider}/start` & `POST /api/v1/account/lists/oauth/{provider}/poll` (`PersonalLists`, interactive session) — reuses `ImportListService` OAuth broker with `actor_user_id` binding.

### 6.3 Per-User Show / Hide on Shared Lists
- `PUT /api/v1/account/lists/shared/{id}/visibility` (`WriteDb`, authenticated interactive session):
  - Body: `{ "hidden": true | false }`
  - Validates target list is a global shared list (or admin's own global list), upserts `user_import_list_preferences`.

---

## 7. Core-vs-Sidecar & Background Sync Architecture

- **Sidecar boundary (`crates/marquee-core/src/import_lists/`):**
  - `ImportListService` remains a 1-way sidecar. It must **never** query `users` / `roles` / `user_roles` directly to check user counts or permissions.
  - Instead, Core (`IamService` / `AuthService`) exposes a narrow read-only helper (e.g. `IamService::active_user_count(&ReadDb)`) and `ActorContext` / `resolve_actor_permissions_tx` for live permission checks.
- **Background Sync (`sync.rs` & `jobs.rs`):**
  - `JOB_IMPORT_LIST_SYNC_ALL` iterates enabled lists (both global and personal).
  - For personal lists with `action = CreateRequest`:
    - Before creating requests, verify the owner still holds `Permission::PersonalLists` and `Permission::RequestsCreate` (in case their role was downgraded after creating the list). If revoked, fall back to `BrowseOnly` sync (still refreshes `import_list_items`, logs a non-fatal notice, does not create requests).
    - Requests are created via `RequestService` as `owner_user_id` so quota limits, auto-approve, and notifications work identically to manual requests.
  - Rate-limit safety: `HttpResilience` per-provider buckets (`trakt`, `mdblist`, `tmdb_relay`, etc.) already protect outbound APIs globally inside `AppRuntime`. Stagger personal list syncs or jitter next-run times so N users don't thundering-herd on the same minute.

---

## 8. Frontend UI / UX Plan (`ui/`)

1. **Settings → Import Lists (`ImportListsSettingsView.vue`):**
   - Renders the dismissible **Multi-User Sharing Banner** when `multi_user_banner.show === true` with the 3 quick actions (*Share all*, *Admin only*, *Choose per list*).
   - Adds a compact **`Shared with users`** toggle on each global list row/modal (hidden or subtly labeled when `total_user_count === 1` so solo admins see zero clutter).
2. **User Settings / Profile (`ProfileView.vue` → new `MyListsSection.vue` + `useAccountLists.ts`):**
   - Shown when the user has `Permission::PersonalLists`.
   - **My Lists:** Add/edit/delete/test/sync personal lists using the exact same provider field components (`ui/src/components/settings/import-lists/*`) and `OAuthConnectCard.vue` already built for Admin Import Lists — with admin-only fields (*Add to Library*, target library/quality profile/root folder, tags) omitted.
   - **Shared Server Lists (Show / Hide):** Compact list of admin-shared lists with a simple **Show / Hide** switch per list.
3. **Discover (`DiscoverView.vue`):**
   - No structural overhaul needed — `list_discover_shelves_catalog` already drives the shelves.
   - Add a quick **"Hide shelf"** button in the shelf header menu for shared/personal list shelves so users can hide a list right from Discover without visiting Profile.
4. **Create User / Invite Modal (optional nice-to-have):**
   - If `total_user_count === 1` and global import lists exist, show a one-line note: *"Your global Import Lists will stay private to you until you choose to share them in Settings → Import Lists."*

---

## 9. Folding Existing Watchlist Sync into My Lists

Today `ProfileView.vue` has 3 standalone watchlist cards (`PlexWatchlistAccountCard`, `MdbListWatchlistAccountCard`, `TraktWatchlistAccountCard`) backed by `user_watchlist_*` tables. Per review decision, these are folded directly into **My Lists** rather than kept as a separate section:
- **UI consolidation:** Remove `PlexWatchlistAccountCard`, `MdbListWatchlistAccountCard`, and `TraktWatchlistAccountCard` from `ProfileView.vue` and manage all personal watchlists and custom lists inside the unified `MyListsSection.vue`.
- **Seamless data migration:** Migrate existing `user_watchlist_links` rows (Plex, Trakt, MDBList) into personal `import_lists` rows (`owner_user_id = Some(user_id)`) so existing users keep their connections and encrypted tokens seamlessly, and personal watchlist-backed lists can continue feeding the `Your Watchlist` shelf (and optional `CreateRequest` auto-request).
- **Unified OAuth broker:** Route all OAuth providers (including Trakt & Plex) through the Marquee Relay OAuth broker in `ImportListService`, eliminating the legacy global-Metadata-key dependency in `crates/marquee-core/src/watchlist/trakt/link.rs`.

---

## 10. Verification & Test Matrix

Before shipping, cover all invariants in `cargo nextest` (SQLite + PostgreSQL):
1. **Route Matrix & Zero-Escape RBAC:** Every new `/api/v1/account/lists*` and `/api/v1/import-lists/multi-user-sharing` route enforces its typed permission + rejects `AuthMethod::ApiKey`.
2. **Tenant Isolation:** User A cannot read, edit, delete, sync, or redeem an OAuth grant belonging to User B (returns `404`). Admin cannot see User B's private personal list on Discover.
3. **Privilege Escalation:** Personal list creation rejects `AddToLibrary`, ignores `target_library_id`/`quality_profile_id`/`shared_with_users=true`, and respects role revocation during background sync.
4. **Single-User → Multi-User Transition:**
   - 1 user: banner hidden, admin sees all global lists on Discover.
   - 2nd user added: banner visible to admin, 2nd user does **not** see unshared global lists.
   - Admin clicks `share_all`: banner disappears, 2nd user sees global lists, 2nd user hides one list → hidden only for 2nd user, still visible to admin.
5. **Dual-DB Parity:** Migration + `user_import_list_preferences` upserts + `ON DELETE CASCADE` pass on both SQLite and PostgreSQL 17.
6. **Sidecar & Doc Guards:** `sidecar_boundaries.rs` passes (no core imports of sidecars, no direct `users` table queries from `import_lists`), OpenAPI schema + `ui/src/api/schema.d.ts` + `i18n:check` + Vitest pass.
