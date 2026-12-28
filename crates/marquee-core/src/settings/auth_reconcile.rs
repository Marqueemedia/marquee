//! Transactional active-Admin lockout checks, session revocation, and role reconciliation on auth updates.
//!
//! Owns [`ensure_active_admin_has_usable_login_tx`], [`reconcile_auth_settings_change_tx`], and
//! [`plex_allowed_machines_tightened`].
//! Does *not* own provider login flows (`crate::external_auth`) or auth settings validation
//! (`settings/auth.rs`).
//! Invariants: callers must already hold canonical PG locks `roles(Admin) -> settings(auth)` and
//! advisory locks before entering; locks affected `users` sorted once before mutating `user_roles`;
//! promotes at least one usable active Admin to `source = "manual"` before removing the last Admin
//! link; invokes `IamLifecycleHook::after_user_updated_tx` for every affected user inside `tx`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use sea_orm::sea_query::OnConflict;
use sea_orm::{ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, Set};

use marquee_db::entities::{roles, sessions, user_roles, users};
use marquee_domain::{UserId, permissions::ROLE_ADMIN};

use crate::auth::{AuthLoginPolicySnapshot, normalize_provider_issuer, user_has_usable_login_tx};
use crate::error::CoreError;
use crate::hooks::IamLifecycleHook;
use crate::iam::anti_escalation::lock_users_sorted_tx;

use super::AuthSettings;

#[derive(Debug, Clone)]
enum RoleReconcileMode {
    FullClear,
    PruneUnmapped(BTreeSet<String>),
}

/// Returns `true` when `plex.allowed_machine_ids` became more restrictive (unrestricted to
/// restricted, or any previously allowed machine ID was removed).
pub(crate) fn plex_allowed_machines_tightened(prev: &[String], next: &[String]) -> bool {
    if next.is_empty() {
        return false;
    }
    if prev.is_empty() {
        return true;
    }
    let next_set: HashSet<&str> = next.iter().map(|s| s.trim()).collect();
    prev.iter().any(|p| !next_set.contains(p.trim()))
}

fn provider_session_revocations(prev: &AuthSettings, next: &AuthSettings) -> Vec<&'static str> {
    let mut revoke = Vec::new();
    if prev.forward_auth.enabled
        && (!next.forward_auth.enabled
            || prev.forward_auth.effective_headers() != next.forward_auth.effective_headers()
            || prev.forward_auth.group_role_map != next.forward_auth.group_role_map
            || prev.forward_auth.default_role != next.forward_auth.default_role)
    {
        revoke.push("forward_auth");
    }
    if prev.oidc.enabled
        && (!next.oidc.enabled
            || normalize_provider_issuer(&prev.oidc.issuer_url)
                != normalize_provider_issuer(&next.oidc.issuer_url)
            || prev.oidc.client_id != next.oidc.client_id
            || prev.oidc.group_claim != next.oidc.group_claim
            || prev.oidc.group_role_map != next.oidc.group_role_map
            || prev.oidc.default_role != next.oidc.default_role)
    {
        revoke.push("oidc");
    }
    if prev.plex.enabled
        && (!next.plex.enabled
            || (!prev.plex.require_server_access && next.plex.require_server_access)
            || (next.plex.require_server_access
                && plex_allowed_machines_tightened(
                    &prev.plex.allowed_machine_ids,
                    &next.plex.allowed_machine_ids,
                ))
            || prev.plex.default_role != next.plex.default_role)
    {
        revoke.push("plex");
    }
    if prev.jellyfin.enabled
        && (!next.jellyfin.enabled
            || normalize_provider_issuer(&prev.jellyfin.server_url)
                != normalize_provider_issuer(&next.jellyfin.server_url)
            || prev.jellyfin.default_role != next.jellyfin.default_role)
    {
        revoke.push("jellyfin");
    }
    revoke
}

fn provider_role_reconcile_modes(
    prev: &AuthSettings,
    next: &AuthSettings,
) -> Vec<(&'static str, RoleReconcileMode, String)> {
    let mut modes = Vec::new();

    let oidc_source_changed = normalize_provider_issuer(&prev.oidc.issuer_url)
        != normalize_provider_issuer(&next.oidc.issuer_url)
        || prev.oidc.client_id != next.oidc.client_id
        || prev.oidc.group_claim != next.oidc.group_claim;
    if (prev.oidc.enabled && !next.oidc.enabled)
        || (prev.oidc.enabled && oidc_source_changed)
        || (prev.oidc.group_role_map != next.oidc.group_role_map
            && next.oidc.group_role_map.is_empty())
    {
        modes.push((
            "oidc",
            RoleReconcileMode::FullClear,
            next.oidc.default_role.clone(),
        ));
    } else if prev.oidc.group_role_map != next.oidc.group_role_map
        && !next.oidc.group_role_map.is_empty()
    {
        let keep: BTreeSet<String> = next.oidc.group_role_map.values().cloned().collect();
        modes.push((
            "oidc",
            RoleReconcileMode::PruneUnmapped(keep),
            next.oidc.default_role.clone(),
        ));
    }

    let fa_source_changed =
        prev.forward_auth.effective_headers() != next.forward_auth.effective_headers();
    if (prev.forward_auth.enabled && !next.forward_auth.enabled)
        || (prev.forward_auth.enabled && fa_source_changed)
        || (prev.forward_auth.group_role_map != next.forward_auth.group_role_map
            && next.forward_auth.group_role_map.is_empty())
    {
        modes.push((
            "forward_auth",
            RoleReconcileMode::FullClear,
            next.forward_auth.default_role.clone(),
        ));
    } else if prev.forward_auth.group_role_map != next.forward_auth.group_role_map
        && !next.forward_auth.group_role_map.is_empty()
    {
        let keep: BTreeSet<String> = next
            .forward_auth
            .group_role_map
            .values()
            .cloned()
            .collect();
        modes.push((
            "forward_auth",
            RoleReconcileMode::PruneUnmapped(keep),
            next.forward_auth.default_role.clone(),
        ));
    }

    modes
}

async fn insert_manual_role_idempotent_tx(
    tx: &DatabaseTransaction,
    user_id: &str,
    role_id: i64,
) -> Result<(), CoreError> {
    let am = user_roles::ActiveModel {
        user_id: Set(user_id.to_string()),
        role_id: Set(role_id),
        source: Set("manual".to_string()),
    };
    user_roles::Entity::insert(am)
        .on_conflict(
            OnConflict::columns([
                user_roles::Column::UserId,
                user_roles::Column::RoleId,
                user_roles::Column::Source,
            ])
            .do_nothing()
            .to_owned(),
        )
        .exec_without_returning(tx)
        .await?;
    Ok(())
}

/// Ensures at least one active system `Admin` user retains a usable login method under `next_settings`.
pub(crate) async fn ensure_active_admin_has_usable_login_tx(
    tx: &DatabaseTransaction,
    admin_role: &roles::Model,
    next_settings: &AuthSettings,
    trusted_proxies_configured: bool,
) -> Result<(), CoreError> {
    let admin_ids: Vec<String> = user_roles::Entity::find()
        .filter(user_roles::Column::RoleId.eq(admin_role.id))
        .all(tx)
        .await?
        .into_iter()
        .map(|ur| ur.user_id)
        .collect();
    let active_admins = if admin_ids.is_empty() {
        Vec::new()
    } else {
        users::Entity::find()
            .filter(users::Column::Id.is_in(admin_ids))
            .filter(users::Column::Disabled.eq(false))
            .all(tx)
            .await?
    };
    if active_admins.is_empty() {
        return Ok(());
    }

    let next_policy = AuthLoginPolicySnapshot::from_auth_settings_with_proxy(
        next_settings,
        trusted_proxies_configured,
    );
    let oidc_group_maps_admin = !next_settings.oidc.group_claim.trim().is_empty()
        && next_settings
            .oidc
            .group_role_map
            .values()
            .any(|r| r == ROLE_ADMIN);
    let fa_group_maps_admin = !next_settings
        .forward_auth
        .effective_headers()
        .2
        .trim()
        .is_empty()
        && next_settings
            .forward_auth
            .group_role_map
            .values()
            .any(|r| r == ROLE_ADMIN);

    let auto_provisions_admin = (next_policy.oidc_issuer.is_some()
        && next_settings.oidc.auto_provision
        && (next_settings.oidc.default_role == ROLE_ADMIN || oidc_group_maps_admin))
        || (next_policy.plex_usable
            && next_settings.plex.auto_provision
            && next_settings.plex.default_role == ROLE_ADMIN)
        || (next_policy.jellyfin_issuer.is_some()
            && next_settings.jellyfin.auto_provision
            && next_settings.jellyfin.default_role == ROLE_ADMIN)
        || (next_policy.forward_auth_enabled
            && next_settings.forward_auth.auto_provision
            && (next_settings.forward_auth.default_role == ROLE_ADMIN || fa_group_maps_admin));

    if auto_provisions_admin {
        return Ok(());
    }

    for admin_user in &active_admins {
        if user_has_usable_login_tx(tx, admin_user, &next_policy, None).await? {
            return Ok(());
        }
    }

    let field = if !next_settings.local_auth_enabled {
        "local_auth_enabled"
    } else {
        "auth"
    };
    Err(CoreError::validation(
        "This authentication configuration would leave zero active Admin accounts with a usable login method",
        Some(field),
    ))
}

/// Revokes stale provider sessions and reconciles IdP-synced `user_roles` (`oidc`, `forward_auth`)
/// atomically inside `write_tx`. Returns `true` when any session rows were deleted or any user's
/// synced roles changed so callers must call `SessionStore::invalidate_all()` post-commit.
pub(crate) async fn reconcile_auth_settings_change_tx(
    tx: &DatabaseTransaction,
    admin_role: Option<&roles::Model>,
    prev: &AuthSettings,
    next: &AuthSettings,
    trusted_proxies_configured: bool,
    iam_lifecycle_hooks: &[Arc<dyn IamLifecycleHook>],
) -> Result<bool, CoreError> {
    let revoke_providers = provider_session_revocations(prev, next);
    let mut sessions_revoked = false;
    if !revoke_providers.is_empty() {
        sessions::Entity::delete_many()
            .filter(sessions::Column::AuthProvider.is_in(revoke_providers))
            .exec(tx)
            .await?;
        // Signal cache/SSE invalidation whenever revoked provider policy changed.
        sessions_revoked = true;
    }

    let role_modes = provider_role_reconcile_modes(prev, next);
    if role_modes.is_empty() {
        return Ok(sessions_revoked);
    }

    let all_roles: Vec<roles::Model> = roles::Entity::find().all(tx).await?;
    let role_id_by_name: HashMap<&str, i64> =
        all_roles.iter().map(|r| (r.name.as_str(), r.id)).collect();
    let fallback_by_provider: HashMap<&'static str, String> = role_modes
        .iter()
        .map(|(p, _, def)| (*p, def.clone()))
        .collect();

    let sources: Vec<&str> = role_modes.iter().map(|(p, _, _)| *p).collect();
    let existing_synced = user_roles::Entity::find()
        .filter(user_roles::Column::Source.is_in(sources))
        .all(tx)
        .await?;

    let mut initial_candidates: Vec<(String, i64, String)> = Vec::new();
    for ur in existing_synced {
        let Some((_, mode, _)) = role_modes.iter().find(|(p, _, _)| *p == ur.source) else {
            continue;
        };
        let remove = match mode {
            RoleReconcileMode::FullClear => true,
            RoleReconcileMode::PruneUnmapped(keep_names) => !keep_names
                .iter()
                .filter_map(|n| role_id_by_name.get(n.as_str()).copied())
                .any(|id| id == ur.role_id),
        };
        if remove {
            initial_candidates.push((ur.user_id, ur.role_id, ur.source));
        }
    }

    if initial_candidates.is_empty() {
        return Ok(sessions_revoked);
    }

    let mut affected_uids: Vec<UserId> = initial_candidates
        .iter()
        .filter_map(|(uid, _, _)| uid.parse::<UserId>().ok())
        .collect();
    affected_uids.sort();
    affected_uids.dedup();
    lock_users_sorted_tx(tx, &affected_uids).await?;

    let affected_uid_strs: Vec<String> = affected_uids.iter().map(ToString::to_string).collect();
    let locked_users: HashMap<String, users::Model> = users::Entity::find()
        .filter(users::Column::Id.is_in(affected_uid_strs.clone()))
        .all(tx)
        .await?
        .into_iter()
        .map(|u| (u.id.clone(), u))
        .collect();
    let locked_links = user_roles::Entity::find()
        .filter(user_roles::Column::UserId.is_in(affected_uid_strs))
        .all(tx)
        .await?;

    // Recompute exact candidate deletions under lock.
    let mut to_delete: Vec<(String, i64, String)> = Vec::new();
    let mut delete_set: HashSet<(String, i64, String)> = HashSet::new();
    let mut removed_providers_by_user: BTreeMap<String, Vec<&'static str>> = BTreeMap::new();
    for ur in &locked_links {
        let Some((prov, mode, _)) = role_modes.iter().find(|(p, _, _)| *p == ur.source) else {
            continue;
        };
        let remove = match mode {
            RoleReconcileMode::FullClear => true,
            RoleReconcileMode::PruneUnmapped(keep_names) => !keep_names
                .iter()
                .filter_map(|n| role_id_by_name.get(n.as_str()).copied())
                .any(|id| id == ur.role_id),
        };
        if remove {
            let key = (ur.user_id.clone(), ur.role_id, ur.source.clone());
            if delete_set.insert(key.clone()) {
                to_delete.push(key);
                removed_providers_by_user
                    .entry(ur.user_id.clone())
                    .or_default()
                    .push(*prov);
            }
        }
    }

    if to_delete.is_empty() {
        return Ok(sessions_revoked);
    }

    // Last usable Admin protection: ensure at least one active Admin keeps `admin_role.id`
    // via a row NOT being deleted and retains a usable login under `next`.
    let mut promoted_admin_uid: Option<String> = None;
    if let Some(ar) = admin_role
        && to_delete.iter().any(|(_, rid, _)| *rid == ar.id)
    {
        let all_admin_links = user_roles::Entity::find()
            .filter(user_roles::Column::RoleId.eq(ar.id))
            .all(tx)
            .await?;
        let mut surviving_admin_uids: BTreeSet<String> = BTreeSet::new();
        let mut losing_affected_admin_uids: BTreeSet<String> = BTreeSet::new();
        for ur in &all_admin_links {
            let key = (ur.user_id.clone(), ur.role_id, ur.source.clone());
            if delete_set.contains(&key) {
                losing_affected_admin_uids.insert(ur.user_id.clone());
            } else {
                surviving_admin_uids.insert(ur.user_id.clone());
            }
        }

        let next_policy =
            AuthLoginPolicySnapshot::from_auth_settings_with_proxy(next, trusted_proxies_configured);
        let mut has_surviving_usable_admin = false;
        if !surviving_admin_uids.is_empty() {
            let surviving_users = users::Entity::find()
                .filter(users::Column::Id.is_in(surviving_admin_uids.into_iter().collect::<Vec<_>>()))
                .filter(users::Column::Disabled.eq(false))
                .all(tx)
                .await?;
            for u in &surviving_users {
                if user_has_usable_login_tx(tx, u, &next_policy, None).await? {
                    has_surviving_usable_admin = true;
                    break;
                }
            }
        }

        if !has_surviving_usable_admin {
            let mut first_active_losing: Option<String> = None;
            for uid_str in &losing_affected_admin_uids {
                let Some(u) = locked_users.get(uid_str) else {
                    continue;
                };
                if u.disabled {
                    continue;
                }
                if first_active_losing.is_none() {
                    first_active_losing = Some(uid_str.clone());
                }
                if user_has_usable_login_tx(tx, u, &next_policy, None).await? {
                    promoted_admin_uid = Some(uid_str.clone());
                    break;
                }
            }
            if promoted_admin_uid.is_none() {
                promoted_admin_uid = first_active_losing;
            }
            if let Some(ref uid_str) = promoted_admin_uid {
                insert_manual_role_idempotent_tx(tx, uid_str, ar.id).await?;
                tracing::warn!(
                    user_id = %uid_str,
                    "Promoted Admin role to manual during auth settings reconciliation to prevent last-admin lockout"
                );
            }
        }
    }

    // Group deletions by `(role_id, source)` for compact, deterministic DML.
    let mut grouped_deletes: BTreeMap<(i64, String), Vec<String>> = BTreeMap::new();
    for (uid, rid, src) in &to_delete {
        grouped_deletes
            .entry((*rid, src.clone()))
            .or_default()
            .push(uid.clone());
    }
    for ((rid, src), uids) in grouped_deletes {
        user_roles::Entity::delete_many()
            .filter(user_roles::Column::RoleId.eq(rid))
            .filter(user_roles::Column::Source.eq(src))
            .filter(user_roles::Column::UserId.is_in(uids))
            .exec(tx)
            .await?;
    }

    // Seed fallback `manual` role for any affected user left with zero roles.
    let mut remaining_count_by_user: HashMap<&str, usize> = HashMap::new();
    for ur in &locked_links {
        let key = (ur.user_id.clone(), ur.role_id, ur.source.clone());
        if !delete_set.contains(&key) {
            *remaining_count_by_user
                .entry(ur.user_id.as_str())
                .or_insert(0) += 1;
        }
    }
    if let Some(ref uid_str) = promoted_admin_uid {
        *remaining_count_by_user.entry(uid_str.as_str()).or_insert(0) += 1;
    }

    let mut changed_uid_strs: Vec<String> = Vec::new();
    for (uid_str, provs) in &removed_providers_by_user {
        changed_uid_strs.push(uid_str.clone());
        if remaining_count_by_user.get(uid_str.as_str()).copied().unwrap_or(0) == 0 {
            let mut sorted_provs: Vec<&'static str> = provs.clone();
            sorted_provs.sort_unstable();
            let candidate_name = sorted_provs
                .first()
                .and_then(|p| fallback_by_provider.get(p).map(String::as_str))
                .unwrap_or("Viewer");
            // Never permanently elevate a user to manual `Admin` via fallback seeding;
            // Admin preservation is handled strictly by the last-usable-Admin block above.
            let fallback_name = if candidate_name == ROLE_ADMIN {
                "Viewer"
            } else {
                candidate_name
            };
            let fallback_rid = role_id_by_name
                .get(fallback_name)
                .or_else(|| role_id_by_name.get("Viewer"))
                .copied();
            if let Some(rid) = fallback_rid {
                insert_manual_role_idempotent_tx(tx, uid_str, rid).await?;
            }
        }
    }

    if !changed_uid_strs.is_empty() {
        sessions::Entity::delete_many()
            .filter(sessions::Column::UserId.is_in(changed_uid_strs.clone()))
            .exec(tx)
            .await?;
        for uid_str in &changed_uid_strs {
            let Ok(uid) = uid_str.parse::<UserId>() else {
                continue;
            };
            let disabled = locked_users
                .get(uid_str)
                .is_some_and(|u| u.disabled);
            for hook in iam_lifecycle_hooks {
                hook.after_user_updated_tx(tx, uid, disabled).await?;
            }
        }
    }

    Ok(true)
}
