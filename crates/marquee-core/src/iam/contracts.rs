//! Scoped Core IAM contracts exposed to sidecars (`requests/`, `invites/`, `watchlist/`,
//! `import_lists/`) and internal Core modules (`external_auth/`).
//!
//! Owns read-only RBAC summaries (`batch_user_rbac_summaries_conn`, `list_role_summaries_conn`,
//! `batch_usernames_conn`, `load_active_principal_conn`), unified live-DB anti-escalation guards
//! (`ensure_actor_can_manage_role_tx`, `ensure_actor_can_manage_user_tx`,
//! `validate_actor_delegates_to_user_tx`), and transactional user provisioning
//! (`provision_user_tx`).
//! Does *not* own sidecar tables or HTTP routes.
//! Invariants: all sidecar authorization and user/role reads route through these contracts so
//! sidecars never import Core auth/RBAC SeaORM entities directly.

use std::collections::{BTreeSet, HashMap, HashSet};

use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseTransaction, EntityTrait, QueryFilter,
    QueryOrder, QuerySelect, Set,
};

use marquee_db::PgLockExt;
use marquee_db::entities::{
    role_permissions, roles, user_permission_overrides, user_roles, users,
};
use marquee_domain::{
    PermissionEffect, UserId,
    permissions::{
        PermissionOverride, ROLE_ADMIN, RolePolicy, compute_effective_permissions,
        expand_role_permissions,
    },
};

use crate::auth::{AuthMethod, AuthPrincipal, find_user_by_username_ci, load_principal_conn};
use crate::error::{CoreError, is_unique_violation};

use super::anti_escalation::{
    ResolvedActor, ensure_perms_subset, principal_is_system_admin, resolve_actor_context_tx,
};
use super::IamService;

/// Read-only RBAC projection for a single user, computed canonically from the 5 Core IAM tables.
#[derive(Debug, Clone)]
pub(crate) struct UserRbacSummary {
    pub id: UserId,
    pub username: String,
    pub email: Option<String>,
    pub disabled: bool,
    pub has_local_password: bool,
    pub role_ids: Vec<i64>,
    pub roles: Vec<String>,
    pub effective_permissions: BTreeSet<String>,
}

/// Read-only RBAC projection for a single role with expanded effective permissions.
#[derive(Debug, Clone)]
pub(crate) struct RoleRbacSummary {
    pub id: i64,
    pub name: String,
    #[allow(dead_code)]
    pub description: String,
    pub is_system: bool,
    pub effective_permissions: BTreeSet<String>,
}

/// Parameters for creating a user and assigning roles inside an existing DB write transaction.
#[derive(Clone)]
pub(crate) struct ProvisionUserSpec {
    pub id: UserId,
    pub username: String,
    pub email: Option<String>,
    pub password_hash: Option<String>,
    pub role_ids: Vec<i64>,
    pub role_source: &'static str,
    pub disabled: bool,
}

/// Policy knobs for [`IamService::ensure_actor_can_manage_role_tx`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct ManageRoleOptions {
    /// Acting user must hold at least one of these permissions (live DB ∩ API key cap).
    pub required_any_perms: &'static [&'static str],
    /// When `true`, non-Admins cannot modify policies for any built-in `is_system` role.
    pub forbid_non_admin_system_roles: bool,
    /// When `true`, actors cannot modify policies for a role they themselves currently hold.
    pub forbid_self_held_role: bool,
    /// When `true` (used by `invites`), actors lacking `system.users` cannot grant/manage roles
    /// with `requests.manage` or any `system.*` permission (prevents Moderator peer/admin invites).
    pub block_moderator_privileged_roles: bool,
}

/// Policy knobs for [`IamService::ensure_actor_can_manage_user_tx`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct ManageUserOptions {
    /// Acting user must hold at least one of these permissions (live DB ∩ API key cap).
    pub required_any_perms: &'static [&'static str],
    /// When `true`, actors cannot mutate their own target policy.
    pub forbid_self: bool,
}

fn expand_single_role(role: &roles::Model, raw_perms: &[String]) -> BTreeSet<String> {
    expand_role_permissions(&RolePolicy {
        name: role.name.clone(),
        is_system: role.is_system,
        permissions: raw_perms.to_vec(),
    })
}

/// Counts of non-disabled user accounts exposed to sidecars without leaking IAM tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ActiveUserCounts {
    pub total_active_users: u64,
    pub non_admin_active_users: u64,
}

impl IamService {
    /// Counts active (non-disabled) users and how many do not hold the system `Admin` role.
    pub(crate) async fn active_user_counts_conn<C: ConnectionTrait>(
        conn: &C,
    ) -> Result<ActiveUserCounts, CoreError> {
        let active_users: Vec<String> = users::Entity::find()
            .select_only()
            .column(users::Column::Id)
            .filter(users::Column::Disabled.eq(false))
            .into_tuple::<String>()
            .all(conn)
            .await?;
        let total_active_users = active_users.len() as u64;
        if active_users.is_empty() {
            return Ok(ActiveUserCounts {
                total_active_users: 0,
                non_admin_active_users: 0,
            });
        }
        let admin_role_ids: Vec<i64> = roles::Entity::find()
            .select_only()
            .column(roles::Column::Id)
            .filter(roles::Column::Name.eq(ROLE_ADMIN))
            .filter(roles::Column::IsSystem.eq(true))
            .into_tuple::<i64>()
            .all(conn)
            .await?;
        let admin_user_ids: HashSet<String> = if admin_role_ids.is_empty() {
            HashSet::new()
        } else {
            user_roles::Entity::find()
                .select_only()
                .column(user_roles::Column::UserId)
                .filter(user_roles::Column::RoleId.is_in(admin_role_ids))
                .into_tuple::<String>()
                .all(conn)
                .await?
                .into_iter()
                .collect()
        };
        let non_admin_active_users = active_users
            .iter()
            .filter(|uid| !admin_user_ids.contains(*uid))
            .count() as u64;
        Ok(ActiveUserCounts {
            total_active_users,
            non_admin_active_users,
        })
    }

    /// Single source of truth for batch-loading all users' RBAC summaries (`users`, `roles`,
    /// `role_permissions`, `user_roles`, `user_permission_overrides`).
    pub(crate) async fn batch_user_rbac_summaries_conn<C: ConnectionTrait>(
        conn: &C,
    ) -> Result<Vec<UserRbacSummary>, CoreError> {
        let user_rows = users::Entity::find()
            .order_by_asc(users::Column::Username)
            .all(conn)
            .await?;
        let role_rows = roles::Entity::find().all(conn).await?;
        let rp_rows = role_permissions::Entity::find().all(conn).await?;
        let ur_rows = user_roles::Entity::find().all(conn).await?;
        let ov_rows = user_permission_overrides::Entity::find().all(conn).await?;

        let roles_by_id: HashMap<i64, roles::Model> =
            role_rows.into_iter().map(|r| (r.id, r)).collect();
        let mut perms_by_role: HashMap<i64, Vec<String>> = HashMap::new();
        for rp in rp_rows {
            perms_by_role
                .entry(rp.role_id)
                .or_default()
                .push(rp.permission);
        }
        let mut role_ids_by_user: HashMap<String, Vec<i64>> = HashMap::new();
        for ur in ur_rows {
            let entry = role_ids_by_user.entry(ur.user_id).or_default();
            if !entry.contains(&ur.role_id) {
                entry.push(ur.role_id);
            }
        }
        let mut ov_by_user: HashMap<String, Vec<PermissionOverride>> = HashMap::new();
        for ov in ov_rows {
            if let Ok(effect) = ov.effect.parse::<PermissionEffect>() {
                ov_by_user
                    .entry(ov.user_id)
                    .or_default()
                    .push(PermissionOverride {
                        permission: ov.permission,
                        effect,
                    });
            }
        }

        let mut out = Vec::with_capacity(user_rows.len());
        for user in user_rows {
            let Ok(uid) = user.id.parse::<UserId>() else {
                continue;
            };
            let mut rids = role_ids_by_user.remove(&user.id).unwrap_or_default();
            rids.sort_unstable();
            let mut role_names = BTreeSet::new();
            let mut policies = Vec::with_capacity(rids.len());
            for rid in &rids {
                if let Some(r) = roles_by_id.get(rid) {
                    role_names.insert(r.name.clone());
                    policies.push(RolePolicy {
                        name: r.name.clone(),
                        is_system: r.is_system,
                        permissions: perms_by_role.get(&r.id).cloned().unwrap_or_default(),
                    });
                }
            }
            let overrides = ov_by_user.remove(&user.id).unwrap_or_default();
            let effective_permissions = compute_effective_permissions(&policies, &overrides);
            out.push(UserRbacSummary {
                id: uid,
                username: user.username,
                email: user.email,
                disabled: user.disabled,
                has_local_password: user
                    .password_hash
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty()),
                role_ids: rids,
                roles: role_names.into_iter().collect(),
                effective_permissions,
            });
        }
        Ok(out)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct UserEmailNotificationTarget {
    pub email: String,
    pub email_notifications_enabled: bool,
}

impl IamService {
    /// Loads an active (non-disabled) user's email address and opt-in preference
    /// (`preferences_json.email_notifications_enabled`, defaulting to `true`) on `ReadDb`.
    pub(crate) async fn get_user_email_notification_target(
        &self,
        user_id: UserId,
    ) -> Result<Option<UserEmailNotificationTarget>, CoreError> {
        let Some(user) = users::Entity::find_by_id(user_id.to_string())
            .one(self.db.read().conn())
            .await?
        else {
            return Ok(None);
        };
        if user.disabled {
            return Ok(None);
        }
        let Some(email) = user
            .email
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(None);
        };
        let email_notifications_enabled = serde_json::from_str::<serde_json::Value>(
            &user.preferences_json,
        )
        .ok()
        .and_then(|v| v.get("email_notifications_enabled").and_then(|b| b.as_bool()))
        .unwrap_or(true);
        Ok(Some(UserEmailNotificationTarget {
            email: email.to_string(),
            email_notifications_enabled,
        }))
    }

    /// Loads a single user's canonical RBAC summary on `ReadDb` or a transaction.
    pub(crate) async fn get_user_rbac_summary_conn<C: ConnectionTrait>(
        conn: &C,
        user_id: UserId,
    ) -> Result<Option<UserRbacSummary>, CoreError> {
        let Some(user) = users::Entity::find_by_id(user_id.to_string())
            .one(conn)
            .await?
        else {
            return Ok(None);
        };
        let principal = load_principal_conn(conn, &user).await?;
        let mut rids: Vec<i64> = user_roles::Entity::find()
            .select_only()
            .column(user_roles::Column::RoleId)
            .filter(user_roles::Column::UserId.eq(&user.id))
            .into_tuple::<i64>()
            .all(conn)
            .await?;
        rids.sort_unstable();
        rids.dedup();
        Ok(Some(UserRbacSummary {
            id: user_id,
            username: user.username,
            email: user.email,
            disabled: user.disabled,
            has_local_password: user
                .password_hash
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
            role_ids: rids,
            roles: principal.roles,
            effective_permissions: principal.permissions,
        }))
    }

    /// Lists all roles with their expanded effective permissions.
    pub(crate) async fn list_role_summaries_conn<C: ConnectionTrait>(
        conn: &C,
    ) -> Result<Vec<RoleRbacSummary>, CoreError> {
        let role_rows = roles::Entity::find()
            .order_by_asc(roles::Column::Id)
            .all(conn)
            .await?;
        let rp_rows = role_permissions::Entity::find().all(conn).await?;
        let mut perms_by_role: HashMap<i64, Vec<String>> = HashMap::new();
        for rp in rp_rows {
            perms_by_role
                .entry(rp.role_id)
                .or_default()
                .push(rp.permission);
        }
        Ok(role_rows
            .into_iter()
            .map(|r| {
                let raw = perms_by_role.remove(&r.id).unwrap_or_default();
                let effective_permissions = expand_single_role(&r, &raw);
                RoleRbacSummary {
                    id: r.id,
                    name: r.name,
                    description: r.description,
                    is_system: r.is_system,
                    effective_permissions,
                }
            })
            .collect())
    }

    /// Loads a single role summary by ID with expanded effective permissions.
    pub(crate) async fn get_role_summary_conn<C: ConnectionTrait>(
        conn: &C,
        role_id: i64,
    ) -> Result<Option<RoleRbacSummary>, CoreError> {
        let Some(role) = roles::Entity::find_by_id(role_id).one(conn).await? else {
            return Ok(None);
        };
        let raw: Vec<String> = role_permissions::Entity::find()
            .select_only()
            .column(role_permissions::Column::Permission)
            .filter(role_permissions::Column::RoleId.eq(role.id))
            .into_tuple::<String>()
            .all(conn)
            .await?;
        let effective_permissions = expand_single_role(&role, &raw);
        Ok(Some(RoleRbacSummary {
            id: role.id,
            name: role.name,
            description: role.description,
            is_system: role.is_system,
            effective_permissions,
        }))
    }

    /// Loads a single role summary by exact name with expanded effective permissions.
    pub(crate) async fn find_role_summary_by_name_conn<C: ConnectionTrait>(
        conn: &C,
        name: &str,
    ) -> Result<Option<RoleRbacSummary>, CoreError> {
        let Some(role) = roles::Entity::find()
            .filter(roles::Column::Name.eq(name))
            .one(conn)
            .await?
        else {
            return Ok(None);
        };
        let raw: Vec<String> = role_permissions::Entity::find()
            .select_only()
            .column(role_permissions::Column::Permission)
            .filter(role_permissions::Column::RoleId.eq(role.id))
            .into_tuple::<String>()
            .all(conn)
            .await?;
        let effective_permissions = expand_single_role(&role, &raw);
        Ok(Some(RoleRbacSummary {
            id: role.id,
            name: role.name,
            description: role.description,
            is_system: role.is_system,
            effective_permissions,
        }))
    }

    /// Batch-maps user UUID strings to usernames (for sidecar view hydration).
    pub(crate) async fn batch_usernames_conn<C: ConnectionTrait>(
        conn: &C,
        user_ids: &[String],
    ) -> Result<HashMap<String, String>, CoreError> {
        if user_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let mut unique: Vec<String> = user_ids.to_vec();
        unique.sort();
        unique.dedup();
        let mut out = HashMap::with_capacity(unique.len());
        for chunk in unique.chunks(500) {
            let rows: Vec<(String, String)> = users::Entity::find()
                .select_only()
                .column(users::Column::Id)
                .column(users::Column::Username)
                .filter(users::Column::Id.is_in(chunk.to_vec()))
                .into_tuple::<(String, String)>()
                .all(conn)
                .await?;
            out.extend(rows);
        }
        Ok(out)
    }

    /// Returns the distinct role IDs currently assigned to `user_id`.
    pub(crate) async fn user_role_ids_conn<C: ConnectionTrait>(
        conn: &C,
        user_id: UserId,
    ) -> Result<Vec<i64>, CoreError> {
        let mut rids: Vec<i64> = user_roles::Entity::find()
            .select_only()
            .column(user_roles::Column::RoleId)
            .filter(user_roles::Column::UserId.eq(user_id.to_string()))
            .into_tuple::<i64>()
            .all(conn)
            .await?;
        rids.sort_unstable();
        rids.dedup();
        Ok(rids)
    }

    /// Checks whether a user record exists.
    pub(crate) async fn user_exists_conn<C: ConnectionTrait>(
        conn: &C,
        user_id: UserId,
    ) -> Result<bool, CoreError> {
        let found = users::Entity::find_by_id(user_id.to_string())
            .select_only()
            .column(users::Column::Id)
            .into_tuple::<String>()
            .one(conn)
            .await?;
        Ok(found.is_some())
    }

    /// Given a list of user UUID strings, returns the subset whose accounts exist and are not disabled.
    pub(crate) async fn filter_active_user_ids_conn<C: ConnectionTrait>(
        conn: &C,
        user_ids: &[String],
    ) -> Result<HashSet<String>, CoreError> {
        if user_ids.is_empty() {
            return Ok(HashSet::new());
        }
        let mut active = HashSet::new();
        for chunk in user_ids.chunks(500) {
            let rows: Vec<String> = users::Entity::find()
                .select_only()
                .column(users::Column::Id)
                .filter(users::Column::Id.is_in(chunk.to_vec()))
                .filter(users::Column::Disabled.eq(false))
                .into_tuple::<String>()
                .all(conn)
                .await?;
            active.extend(rows);
        }
        Ok(active)
    }

    /// Loads an `AuthPrincipal` only if the user exists AND is not disabled.
    ///
    /// Returns `Ok(None)` when the user is missing or disabled so background workers
    /// (`watchlist`, `import_lists`) never execute actions for disabled accounts.
    pub(crate) async fn load_active_principal_conn<C: ConnectionTrait>(
        conn: &C,
        user_id: UserId,
    ) -> Result<Option<AuthPrincipal>, CoreError> {
        let Some(user) = users::Entity::find_by_id(user_id.to_string())
            .one(conn)
            .await?
        else {
            return Ok(None);
        };
        if user.disabled {
            return Ok(None);
        }
        Ok(Some(load_principal_conn(conn, &user).await?))
    }

    /// Reloads a caller's live DB principal inside `tx`, rejecting missing or disabled accounts,
    /// intersecting live permissions with the API-key scope when `principal.auth_method` is a
    /// scoped API key, and preserving credential/session metadata.
    pub(crate) async fn resolve_live_principal_tx(
        tx: &DatabaseTransaction,
        principal: &AuthPrincipal,
    ) -> Result<AuthPrincipal, CoreError> {
        let user = users::Entity::find_by_id(principal.user_id.to_string())
            .one(tx)
            .await?
            .ok_or_else(|| CoreError::Forbidden("Acting user does not exist".into()))?;
        if user.disabled {
            return Err(CoreError::Forbidden("Acting user is disabled".into()));
        }
        let mut live = load_principal_conn(tx, &user).await?;
        if matches!(principal.auth_method, AuthMethod::ApiKey { scoped: true }) {
            live.permissions
                .retain(|p| principal.permissions.contains(p));
        }
        live.auth_method = principal.auth_method;
        live.api_key_id = principal.api_key_id;
        live.session_token_hash = principal.session_token_hash.clone();
        live.session_provider = principal.session_provider.clone();
        live.session_subject = principal.session_subject.clone();
        live.credential_expires_at = principal.credential_expires_at;
        live.auth_epoch = principal.auth_epoch;
        Ok(live)
    }

    /// Acquires an exclusive PG row lock on `roles(role_id)` so sidecars (`invites/`) preserve
    /// canonical `roles -> user_invites` lock ordering without importing `entities::roles`.
    pub(crate) async fn lock_role_row_tx(
        tx: &DatabaseTransaction,
        role_id: i64,
    ) -> Result<(), CoreError> {
        let _ = roles::Entity::find_by_id(role_id)
            .lock_exclusive_pg(tx)
            .one(tx)
            .await?;
        Ok(())
    }

    /// Live-DB anti-escalation check for sidecar operations that manage or grant a target role.
    ///
    /// Reloads live actor permissions inside `tx`, checks `required_any_perms`, blocks granting or
    /// modifying `Admin` unless `is_effective_admin`, enforces `target_perms ⊆ actor_perms`, and
    /// optionally enforces `forbid_self_held_role` and `block_moderator_privileged_roles`.
    pub(crate) async fn ensure_actor_can_manage_role_tx(
        tx: &DatabaseTransaction,
        actor_id: Option<UserId>,
        actor_permissions_cap: Option<&BTreeSet<String>>,
        actor_is_scoped_key: bool,
        role_id: i64,
        opts: ManageRoleOptions,
    ) -> Result<(Option<ResolvedActor>, RoleRbacSummary), CoreError> {
        let actor =
            resolve_actor_context_tx(tx, actor_id, actor_permissions_cap, actor_is_scoped_key)
                .await?;
        let role = Self::get_role_summary_conn(tx, role_id)
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("Role {role_id} not found")))?;

        if let Some(ref live_actor) = actor {
            if !opts.required_any_perms.is_empty()
                && !opts
                    .required_any_perms
                    .iter()
                    .any(|p| live_actor.permissions.contains(*p))
            {
                return Err(CoreError::Forbidden(
                    "Missing required permission to manage this role".to_string(),
                ));
            }
            if opts.forbid_non_admin_system_roles
                && role.is_system
                && !live_actor.is_effective_admin
            {
                return Err(CoreError::Forbidden(
                    "Only Admins can modify policies for system roles".to_string(),
                ));
            }
            if opts.forbid_self_held_role
                && let Some(aid) = actor_id
                && !live_actor.is_effective_admin
            {
                let actor_rids = Self::user_role_ids_conn(tx, aid).await?;
                if actor_rids.contains(&role.id) {
                    return Err(CoreError::Forbidden(
                        "Cannot modify policy for a role you hold".to_string(),
                    ));
                }
            }
            if role.name == ROLE_ADMIN && !live_actor.is_effective_admin {
                return Err(CoreError::Forbidden(
                    "Only Admins can manage or grant the Admin role".to_string(),
                ));
            }
            if opts.block_moderator_privileged_roles
                && !live_actor.is_effective_admin
                && !live_actor.permissions.contains("system.users")
                && role
                    .effective_permissions
                    .iter()
                    .any(|p| p == "requests.manage" || p.starts_with("system."))
            {
                return Err(CoreError::Forbidden(
                    "Only Admins or user managers can manage invites for moderator or system roles"
                        .to_string(),
                ));
            }
            ensure_perms_subset(
                &live_actor.permissions,
                &role.effective_permissions,
                "Cannot manage or grant a role with permissions you do not hold",
            )?;
        }

        Ok((actor, role))
    }

    /// Live-DB anti-escalation check for sidecar operations mutating a target user's policies.
    pub(crate) async fn ensure_actor_can_manage_user_tx(
        tx: &DatabaseTransaction,
        actor_id: Option<UserId>,
        actor_permissions_cap: Option<&BTreeSet<String>>,
        actor_is_scoped_key: bool,
        target_user_id: UserId,
        opts: ManageUserOptions,
    ) -> Result<(Option<ResolvedActor>, AuthPrincipal), CoreError> {
        let actor =
            resolve_actor_context_tx(tx, actor_id, actor_permissions_cap, actor_is_scoped_key)
                .await?;
        let target_user = users::Entity::find_by_id(target_user_id.to_string())
            .one(tx)
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("User {target_user_id} not found")))?;
        let target_principal = load_principal_conn(tx, &target_user).await?;

        if let Some(ref live_actor) = actor {
            if !opts.required_any_perms.is_empty()
                && !opts
                    .required_any_perms
                    .iter()
                    .any(|p| live_actor.permissions.contains(*p))
            {
                return Err(CoreError::Forbidden(
                    "Missing required permission to manage this user".to_string(),
                ));
            }
            if opts.forbid_self
                && actor_id == Some(target_user_id)
                && !live_actor.is_effective_admin
            {
                return Err(CoreError::Forbidden(
                    "Cannot modify your own policy".to_string(),
                ));
            }
            if principal_is_system_admin(&target_principal) && !live_actor.is_effective_admin {
                return Err(CoreError::Forbidden(
                    "Only Admins can modify an Admin user's policy".to_string(),
                ));
            }
            ensure_perms_subset(
                &live_actor.permissions,
                &target_principal.permissions,
                "Cannot modify a user who holds permissions you do not hold",
            )?;
        }

        Ok((actor, target_principal))
    }

    /// Validates that an acting caller may delegate automated sidecar actions (such as an import
    /// list's `request_user_id`) to `target_user_id`, rejecting disabled targets, targets missing
    /// `target_required_any_perms`, and privilege amplification even when `actor_id == Some(target_user_id)`
    /// (prevents scoped API keys from self-escalating through background workers).
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn validate_actor_delegates_to_user_tx(
        tx: &DatabaseTransaction,
        actor_id: Option<UserId>,
        actor_permissions_cap: Option<&BTreeSet<String>>,
        actor_is_scoped_key: bool,
        target_user_id: UserId,
        target_required_any_perms: &[&str],
        target_missing_perm_msg: &str,
        cross_user_required_perms: &[&str],
    ) -> Result<AuthPrincipal, CoreError> {
        let actor =
            resolve_actor_context_tx(tx, actor_id, actor_permissions_cap, actor_is_scoped_key)
                .await?;
        let target_user = users::Entity::find_by_id(target_user_id.to_string())
            .one(tx)
            .await?
            .ok_or_else(|| CoreError::validation("Selected user does not exist", Some("request_user_id")))?;
        if target_user.disabled {
            return Err(CoreError::validation(
                "Selected user is disabled",
                Some("request_user_id"),
            ));
        }
        let target_principal = load_principal_conn(tx, &target_user).await?;
        if !target_required_any_perms.is_empty()
            && !target_required_any_perms
                .iter()
                .any(|p| target_principal.has_permission(p))
        {
            return Err(CoreError::validation(
                target_missing_perm_msg,
                Some("request_user_id"),
            ));
        }

        if let Some(ref live_actor) = actor {
            if actor_id != Some(target_user_id) {
                for perm in cross_user_required_perms {
                    if !live_actor.permissions.contains(*perm) {
                        return Err(CoreError::Forbidden(format!(
                            "Missing required permission '{perm}' to delegate actions to another user"
                        )));
                    }
                }
            }
            if principal_is_system_admin(&target_principal) && !live_actor.is_effective_admin {
                return Err(CoreError::Forbidden(
                    "Only an unrestricted Admin can bind automated actions to an Admin user"
                        .to_string(),
                ));
            }
            ensure_perms_subset(
                &live_actor.permissions,
                &target_principal.permissions,
                "Cannot bind automated actions to a user holding permissions your credentials do not hold",
            )?;
        }

        Ok(target_principal)
    }

    /// Exclusive PostgreSQL row locks on `users` sorted by `id` for sidecars preserving canonical lock order.
    pub(crate) async fn lock_users_sorted_tx(
        tx: &DatabaseTransaction,
        user_ids: &[UserId],
    ) -> Result<(), CoreError> {
        super::anti_escalation::lock_users_sorted_tx(tx, user_ids).await
    }

    /// Canonical transactional user creation helper (inserts `users` with Unicode-safe check and assigns `role_ids`).
    pub(crate) async fn provision_user_tx(
        tx: &DatabaseTransaction,
        spec: ProvisionUserSpec,
    ) -> Result<users::Model, CoreError> {
        if !spec.username.is_ascii() && find_user_by_username_ci(tx, &spec.username).await?.is_some() {
            return Err(CoreError::Conflict("Username already exists".to_string()));
        }
        let now = Utc::now().fixed_offset();
        let inserted = users::ActiveModel {
            id: Set(spec.id.to_string()),
            username: Set(spec.username),
            email: Set(spec.email),
            password_hash: Set(spec.password_hash),
            disabled: Set(spec.disabled),
            preferences_json: Set("{}".to_string()),
            created_at: Set(now),
            updated_at: Set(now),
        }
        .insert(tx)
        .await
        .map_err(|e| {
            if is_unique_violation(&e) {
                CoreError::Conflict("Username or email already exists".to_string())
            } else {
                CoreError::from(e)
            }
        })?;
        let mut seen = HashSet::new();
        for rid in spec.role_ids {
            if seen.insert(rid) {
                user_roles::ActiveModel {
                    user_id: Set(inserted.id.clone()),
                    role_id: Set(rid),
                    source: Set(spec.role_source.to_string()),
                }
                .insert(tx)
                .await?;
            }
        }
        Ok(inserted)
    }
}
