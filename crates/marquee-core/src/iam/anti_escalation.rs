//! Live-DB anti-escalation checks, role policy loaders, and canonical PostgreSQL lock helpers.
//!
//! Owns `MANUAL_ROLE_SOURCES`, `ResolvedActor`, `resolve_actor_context_tx`,
//! `resolve_actor_permissions_tx`, `ensure_perms_subset`, `fetch_and_verify_roles_tx`,
//! `load_role_policies_*`, `load_roles_effective_permissions_*`, and canonical PG lock-order
//! helpers (`lock_admin_role_tx`, `lock_settings_auth_tx`, `lock_roles_sorted_tx`,
//! `lock_role_with_admin_anchor_tx`, `lock_users_sorted_tx`).
//! Does *not* own user/role CRUD (`iam::users`, `iam::roles`) or HTTP routes.
//! Invariants: canonical PG lock order is `roles(Admin, is_system=true)` -> `settings(auth)` ->
//! other `roles` sorted by `id` -> `users` sorted by `id`; `is_effective_admin` is `false` for
//! scoped API keys even when they hold every permission.

use std::collections::{BTreeSet, HashMap, HashSet};

use sea_orm::{ColumnTrait, ConnectionTrait, DatabaseTransaction, EntityTrait, QueryFilter};

use marquee_db::PgLockExt;
use marquee_db::entities::{role_permissions, roles, settings, users};
use marquee_domain::UserId;
use marquee_domain::permissions::{ROLE_ADMIN, RolePolicy, compute_effective_permissions};

use crate::auth::{AuthMethod, AuthPrincipal, load_principal_conn};
use crate::error::CoreError;
use crate::settings::CONFIG_KEY_AUTH;

pub(crate) const MANUAL_ROLE_SOURCES: [&str; 3] = ["manual", "local", "invite"];

/// Live DB snapshot of the acting user's effective permissions and system-Admin status.
pub(crate) struct ResolvedActor {
    pub permissions: BTreeSet<String>,
    pub is_effective_admin: bool,
    pub principal: Option<AuthPrincipal>,
}

/// Canonical lock step 1: exclusive row lock on the system `Admin` role on PostgreSQL.
pub(crate) async fn lock_admin_role_tx(
    tx: &DatabaseTransaction,
) -> Result<Option<roles::Model>, CoreError> {
    Ok(roles::Entity::find()
        .filter(roles::Column::Name.eq(ROLE_ADMIN))
        .filter(roles::Column::IsSystem.eq(true))
        .lock_exclusive_pg(tx)
        .one(tx)
        .await?)
}

/// Canonical lock step 2: exclusive row lock on `settings(CONFIG_KEY_AUTH)` on PostgreSQL.
pub(crate) async fn lock_settings_auth_tx(
    tx: &DatabaseTransaction,
) -> Result<Option<settings::Model>, CoreError> {
    Ok(settings::Entity::find_by_id(CONFIG_KEY_AUTH)
        .lock_exclusive_pg(tx)
        .one(tx)
        .await?)
}

/// Canonical lock step 3: exclusive row locks on non-admin roles sorted by primary key `id`.
pub(crate) async fn lock_roles_sorted_tx(
    tx: &DatabaseTransaction,
    role_ids: &[i64],
) -> Result<(), CoreError> {
    let mut ids: Vec<i64> = role_ids.to_vec();
    ids.sort_unstable();
    ids.dedup();
    for rid in ids {
        let _ = roles::Entity::find_by_id(rid)
            .lock_exclusive_pg(tx)
            .one(tx)
            .await?;
    }
    Ok(())
}

/// Acquires canonical PG locks for a single role: `roles(Admin)` anchor -> `roles(role_id)`.
/// Serializes sidecar role operations (`invites/`) with `delete_user` / `update_user` /
/// `update_role` / `delete_role` so FK `FOR KEY SHARE` checks during `ON DELETE SET NULL`
/// cannot deadlock with `users` row locks.
pub(crate) async fn lock_role_with_admin_anchor_tx(
    tx: &DatabaseTransaction,
    role_id: i64,
) -> Result<(), CoreError> {
    let admin_role = lock_admin_role_tx(tx).await?;
    if admin_role.as_ref().map(|r| r.id) != Some(role_id) {
        lock_roles_sorted_tx(tx, &[role_id]).await?;
    }
    Ok(())
}

/// Canonical lock step 4: exclusive row locks on users sorted by primary key `id`.
pub(crate) async fn lock_users_sorted_tx(
    tx: &DatabaseTransaction,
    user_ids: &[UserId],
) -> Result<(), CoreError> {
    let mut ids: Vec<String> = user_ids.iter().map(|u| u.to_string()).collect();
    ids.sort();
    ids.dedup();
    for uid in ids {
        let _ = users::Entity::find_by_id(&uid)
            .lock_exclusive_pg(tx)
            .one(tx)
            .await?;
    }
    Ok(())
}

/// Verify all requested role IDs exist and return their `roles::Model` rows.
pub(crate) async fn fetch_and_verify_roles_tx(
    tx: &DatabaseTransaction,
    role_ids: &[i64],
) -> Result<Vec<roles::Model>, CoreError> {
    if role_ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows = roles::Entity::find()
        .filter(roles::Column::Id.is_in(role_ids.to_vec()))
        .all(tx)
        .await?;
    let found: HashSet<i64> = rows.iter().map(|r| r.id).collect();
    for rid in role_ids {
        if !found.contains(rid) {
            return Err(CoreError::validation(
                format!("Role {rid} does not exist"),
                Some("role_ids"),
            ));
        }
    }
    Ok(rows)
}

/// Resolve the acting principal's live DB permissions and effective system-Admin status inside
/// the write transaction (IAM-01).
///
/// When `actor_id` is `Some`, reloads live DB permissions (rejecting missing or disabled actors)
/// and intersects with `actor_permissions_cap` when provided (e.g. scoped API keys).
/// An actor is an effective system Admin only when they hold `ROLE_ADMIN` in the DB, are NOT
/// constrained by a narrower permission cap, AND are NOT authenticated via a scoped API key.
pub(crate) async fn resolve_actor_context_tx(
    tx: &DatabaseTransaction,
    actor_id: Option<UserId>,
    actor_permissions_cap: Option<&BTreeSet<String>>,
    actor_is_scoped_key: bool,
) -> Result<Option<ResolvedActor>, CoreError> {
    match actor_id {
        Some(aid) => {
            let actor_user = users::Entity::find_by_id(aid.to_string())
                .one(tx)
                .await?
                .ok_or_else(|| CoreError::Forbidden("Acting user does not exist".into()))?;
            if actor_user.disabled {
                return Err(CoreError::Forbidden("Acting user is disabled".into()));
            }
            let principal = load_principal_conn(tx, &actor_user).await?;
            let holds_admin_role = principal.roles.iter().any(|r| r == ROLE_ADMIN);
            let mut perms = principal.permissions.clone();
            let mut capped_narrower = false;
            if let Some(cap) = actor_permissions_cap {
                let before_len = perms.len();
                perms.retain(|p| cap.contains(p));
                if perms.len() < before_len {
                    capped_narrower = true;
                }
            }
            let mut live_principal = principal;
            live_principal.permissions = perms.clone();
            live_principal.auth_method = if actor_is_scoped_key || capped_narrower {
                AuthMethod::ApiKey { scoped: true }
            } else {
                AuthMethod::Session
            };
            Ok(Some(ResolvedActor {
                permissions: perms,
                is_effective_admin: holds_admin_role && !capped_narrower && !actor_is_scoped_key,
                principal: Some(live_principal),
            }))
        }
        None => Ok(actor_permissions_cap.map(|cap| ResolvedActor {
            permissions: cap.clone(),
            is_effective_admin: false,
            principal: None,
        })),
    }
}

/// Convenience wrapper returning only the resolved permission set for callers that do not
/// need `is_effective_admin`.
pub(crate) async fn resolve_actor_permissions_tx(
    tx: &DatabaseTransaction,
    actor_id: Option<UserId>,
    actor_permissions_cap: Option<&BTreeSet<String>>,
    actor_is_scoped_key: bool,
) -> Result<Option<BTreeSet<String>>, CoreError> {
    Ok(
        resolve_actor_context_tx(tx, actor_id, actor_permissions_cap, actor_is_scoped_key)
            .await?
            .map(|ctx| ctx.permissions),
    )
}

pub(crate) fn ensure_perms_subset(
    actor_perms: &BTreeSet<String>,
    required: &BTreeSet<String>,
    message: &str,
) -> Result<(), CoreError> {
    if required.iter().any(|p| !actor_perms.contains(p)) {
        return Err(CoreError::Forbidden(message.to_string()));
    }
    Ok(())
}

pub(crate) fn principal_is_system_admin(principal: &AuthPrincipal) -> bool {
    principal.roles.iter().any(|r| r == ROLE_ADMIN)
}

pub(crate) async fn load_role_policies_conn<C: ConnectionTrait>(
    conn: &C,
    role_ids: &[i64],
) -> Result<Vec<RolePolicy>, CoreError> {
    if role_ids.is_empty() {
        return Ok(Vec::new());
    }
    let role_rows = roles::Entity::find()
        .filter(roles::Column::Id.is_in(role_ids.to_vec()))
        .all(conn)
        .await?;
    let perm_rows = role_permissions::Entity::find()
        .filter(role_permissions::Column::RoleId.is_in(role_ids.to_vec()))
        .all(conn)
        .await?;
    let mut perms_by_role: HashMap<i64, Vec<String>> = HashMap::new();
    for rp in perm_rows {
        perms_by_role
            .entry(rp.role_id)
            .or_default()
            .push(rp.permission);
    }
    Ok(role_rows
        .into_iter()
        .map(|r| RolePolicy {
            name: r.name,
            is_system: r.is_system,
            permissions: perms_by_role.remove(&r.id).unwrap_or_default(),
        })
        .collect())
}

pub(crate) async fn load_role_policies_tx(
    tx: &DatabaseTransaction,
    role_ids: &[i64],
) -> Result<Vec<RolePolicy>, CoreError> {
    load_role_policies_conn(tx, role_ids).await
}

pub(crate) async fn load_roles_effective_permissions_conn<C: ConnectionTrait>(
    conn: &C,
    role_ids: &[i64],
) -> Result<BTreeSet<String>, CoreError> {
    let policies = load_role_policies_conn(conn, role_ids).await?;
    Ok(compute_effective_permissions(&policies, &[]))
}

pub(crate) async fn load_roles_effective_permissions_tx(
    tx: &DatabaseTransaction,
    role_ids: &[i64],
) -> Result<BTreeSet<String>, CoreError> {
    load_roles_effective_permissions_conn(tx, role_ids).await
}
