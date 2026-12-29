---
name: marquee-rbac-guard
description: >-
  Enforces Marquee v2 Zero-Escape RBAC, authentication, session/API-key isolation,
  anti-escalation, SSE filtering, and Core-vs-Sidecar authorization invariants.
  Activate whenever adding or modifying HTTP routes (/api/v1/*, /api/v3/*, SSE),
  auth/IAM/external_auth services, API keys, invites, requests, watchlists,
  import lists, or core service mutations.
---

# Marquee v2 — Zero-Escape RBAC & Authorization Guard

Use this runbook before designing or editing any code that touches authentication, permissions, user/role/identity tables, or HTTP endpoints.

## Canonical References
- Live Codebase Map: [docs/CODEBASE_MAP.md](../../../docs/CODEBASE_MAP.md)
- System Architecture Blueprint: [docs/V2_DESIGN.md](../../../docs/V2_DESIGN.md)
- Workspace Invariants: [AGENTS.md](../../../AGENTS.md)
- Automated RBAC & Boundary Guards: [crates/marquee-server/tests/integration/rbac_zero_escape_matrix.rs](../../../crates/marquee-server/tests/integration/rbac_zero_escape_matrix.rs) · [crates/marquee-core/tests/sidecar_boundaries.rs](../../../crates/marquee-core/tests/sidecar_boundaries.rs)

## Non-Negotiable Rules

1. **Every Route Must Explicitly Declare Its Policy (Zero Implicit Defaults):**
   - No `/api/v1/*` or `/api/v3/*` handler may omit an explicit auth classification (`Public`, `SelfServiceRead`, `SelfServiceSession`, or explicit permission requirement).
   - Keep `/api/v3/*` (`marquee-arr-v3`) permissions **at least as strict** as `/api/v1/*` — never downgrade `system.settings` or `library.manage` to `library.view`/`queue.view`.
   - Ensure `/api/v1/*` and `/api/v3/*` both pass through `security_audit_middleware` and `api_key_failure_limiter`.

2. **Interactive Session (`AuthMethod::Session`) Required on Identity & Security Control Plane:**
   - Reject `AuthMethod::ApiKey` on all mutations affecting:
     - `/iam/users*`, `/iam/roles*` (prevent leaked Admin API keys from minting interactive Admin sessions)
     - `/invites*` (list decrypted codes, create, revoke)
     - `/security/api-keys*`, `/security/sessions*`
     - `/settings/auth*`, `/settings/auth/providers/*/users/*`
     - `/settings/general` security fields (`trusted_proxies`, `public_url`, `frame_ancestors`)
     - `/system/backups/*/restore*`
     - `/account/{plex,mdblist,trakt}*` and `/import-lists/providers/trakt/oauth/*` (and keep all cookie-only paths registered in `is_cookie_only_auth_endpoint`)

3. **Zero Privilege Amplification via Scoped Keys, Impersonation, or Background Workers:**
   - Background workers (`import_lists`, `watchlist`, `jobs`) must **re-verify `!user.disabled`** and required permissions at execution time.
   - Never allow a user without `system.users` + `requests.manage` + live anti-escalation checks to attach another user's `request_user_id` to an automated list/job.
   - Never let a read-only (`library.view` / `calendar.view`) scoped API key trigger writes or background auto-request syncs.
   - Host filesystem root folder registration (`POST /libraries` with `root_folders`, `POST /libraries/{id}/root-folders`, `POST /api/v3/rootfolder`) requires `system.settings` so `ensure_path_within_configured_roots` cannot be bypassed.

4. **Live-DB Anti-Escalation, Core IAM Integrity & Identity Federation:**
   - Every privilege, role, policy, invite, or cross-user session mutation must reload live actor permissions inside `write_tx` (`resolve_actor_permissions_tx`), expand roles via `expand_role_permissions`, intersect with `actor_permissions_cap`, enforce `ensure_perms_subset`, require `is_effective_admin()` when mutating system `Admin` users or assigning `is_system` roles, and write an `audit_logs` row (with exact changed fields, never passing >32-char IDs into `audit_logs.provider VARCHAR(32)`) in the same transaction.
   - **Never** clobber `user_roles.source` on manual edits (preserve IdP-synced `oidc`/`forward_auth` rows; clear them when `group_role_map` is emptied; audit external role syncs).
   - **Never** allow deleting/renaming roles referenced in `settings.auth` without blocking or atomically updating references; always reject self-delete / self-disable (`409`) before touching `users` (avoiding `fk_audit_logs_user` 500 crashes).
   - **Never** store non-login tokens (such as MDBList API keys) in `user_identities`; lockout protection (`ensure_not_last_admin`, `ensure_not_last_admin_if_sole_identity_tx`, `can_remove_identity`) must count only *usable* login methods (password only when `local_auth_enabled`, plus active login identities for enabled providers).
   - Scope federated identities by issuer/origin (`(provider, issuer, sub)` for OIDC; origin for Jellyfin/Silo); fail closed when `plex.require_server_access && allowed_machine_ids.is_empty()`; never let self-service `plex_link_poll` overwrite an existing `provider_subject` with a different Plex user; verify `!user.disabled` *before* mutating tokens or synced roles.
   - Enforce case-insensitive uniqueness (`LOWER(username)`, `LOWER(email)`, `LOWER(roles.name)`), hash all passwords exclusively via `AuthService::hash_password_for_user`, keep passwords/tokens in `SecretString` (no plaintext `Debug`), and default new UI user forms to lowest-privilege (`Viewer`/`Requester`, never `Admin`).
   - Core services (`auth/`, `iam/`, `external_auth/`) must **never** import sidecar entities (`media_requests`, `user_invites`, `user_watchlist_items`, `import_lists`). Instead, enforce sidecar non-RBAC capability anti-escalation (such as `requests` profile grants, `auto_approve`, and quotas) across **every** Core user/role mutation and delegation path (`create_user`, `update_user`, `delete_user`, `set_user_permission_overrides`, `validate_actor_delegates_to_user_tx`) via the `UserPrivilegeGuard` hook in `crates/marquee-core/src/hooks.rs`, and forbid non-Admin self-role modification.
   - **API ID-Array Validation (4-Case Contract):** Every new or modified endpoint accepting an array of IDs must explicitly test `[999_999_999]` (non-existent), `[other_parent_child_id]` (foreign scope), `[valid, valid]` (duplicates), and `[]` (empty) — returning `400`/`404` or idempotently deduping, **never** `500`.

5. **Real-Time Revocation & Cache Safety:**
   - Snapshot `SessionStore::epoch()` **before** `write_tx` on every session read **and** every session creation (`initial_setup`, `login_local_with_ttl`, `issue_session_for_user`), skipping cache insertion if the epoch changed.
   - Filter SSE `/api/v1/events` strictly against permissions & API key scopes and terminate/revalidate live streams upon `SessionStore` revocation events.
   - Never write to the DB during HTTP `GET` handlers (e.g., calendar feed tokens must be read-only on `GET` and minted/rotated on `POST`).

## Verification Checklist
1. Add or update negative RBAC tests covering: unauthenticated (`401`), zero-perm user (`403`), `Viewer` (`403` on writes/privileged reads), narrow scoped API key (`403`), and unscoped Admin API key (`403` on session-only routes).
2. Add anti-escalation regression tests (non-Admin cannot grant/revoke/modify higher-privilege roles/users/sessions/invites; last-Admin lockout preserved).
3. Run:
   ```bash
   cargo nextest run -P fast -p marquee-core -p marquee-server -p marquee-arr-v3
   cargo clippy --workspace --all-targets -- -D warnings
   ```
