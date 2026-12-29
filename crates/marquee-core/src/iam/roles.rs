//! IAM role CRUD, case-insensitive uniqueness, `settings.auth` referential integrity, and delete guards.
//!
//! Owns creating, updating, listing, and deleting custom and built-in Marquee roles.
//! Does *not* own sidecar tables (`user_invites`, `role_request_*`); delegates sidecar deletion
//! checks through `RoleDeleteGuard` hooks registered on `IamService`.
//! Invariants: locks target role rows on Postgres during update/delete; atomically updates
//! `settings.auth` role references on custom role rename; blocks deleting roles referenced by
//! active users, `settings.auth`, or registered sidecar `RoleDeleteGuard`s.

use std::collections::{BTreeSet, HashMap};

use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseBackend, DatabaseTransaction,
    EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, Set,
    sea_query::{Expr, ExprTrait, Func},
};
use serde_json::json;

use marquee_db::entities::{role_permissions, roles, user_roles, users};
use marquee_domain::{
    RoleId, UserId,
    permissions::{
        ALL_PERMISSIONS, RolePolicy, expand_role_permissions, is_builtin_role_case_insensitive,
    },
};

use crate::auth::{AuditContext, load_principal_conn, record_audit_tx};
use crate::error::{CoreError, is_unique_violation};
use crate::settings::CONFIG_KEY_AUTH;

use super::anti_escalation::{
    ensure_perms_subset, lock_admin_role_tx, lock_roles_sorted_tx, lock_settings_auth_tx,
    lock_users_sorted_tx, resolve_actor_context_tx, resolve_actor_permissions_tx,
};
use super::roles_auth_refs::{auth_settings_references_any_tx, rewrite_auth_settings_role_name_tx};
use super::{IamService, RoleView, SaveRoleInput};

const MAX_ROLE_NAME_LEN: usize = 64;
const MAX_ROLE_DESC_LEN: usize = 512;

fn validate_role_name(raw: &str) -> Result<String, CoreError> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > MAX_ROLE_NAME_LEN || name.len() > MAX_ROLE_NAME_LEN
    {
        return Err(CoreError::validation(
            format!("Role name must be between 1 and {MAX_ROLE_NAME_LEN} characters"),
            Some("name"),
        ));
    }
    if name.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "Role name must not contain control characters",
            Some("name"),
        ));
    }
    Ok(name.to_string())
}

fn normalize_role_description(raw: Option<&str>) -> Result<String, CoreError> {
    let trimmed = raw.map(str::trim).unwrap_or("");
    if trimmed.len() > MAX_ROLE_DESC_LEN {
        return Err(CoreError::validation(
            format!("Role description must not exceed {MAX_ROLE_DESC_LEN} characters"),
            Some("description"),
        ));
    }
    Ok(trimmed.to_string())
}

fn validate_permissions(perms: &[String]) -> Result<Vec<String>, CoreError> {
    let mut out = BTreeSet::new();
    for p in perms {
        let trimmed = p.trim();
        if !ALL_PERMISSIONS.contains(&trimmed) {
            return Err(CoreError::validation(
                format!("Unknown permission '{trimmed}'"),
                Some("permissions"),
            ));
        }
        out.insert(trimmed.to_string());
    }
    Ok(out.into_iter().collect())
}

/// Case-insensitive Unicode-safe role collision check (SQLite `LOWER()` is ASCII-only).
async fn role_name_exists_ci(
    tx: &DatabaseTransaction,
    name: &str,
    exclude_id: Option<i64>,
) -> Result<bool, CoreError> {
    let name_lower = name.to_lowercase();
    let mut indexed_q = roles::Entity::find()
        .filter(Expr::expr(Func::lower(Expr::col(roles::Column::Name))).eq(name_lower.clone()));
    if let Some(id) = exclude_id {
        indexed_q = indexed_q.filter(roles::Column::Id.ne(id));
    }
    if indexed_q
        .all(tx)
        .await?
        .into_iter()
        .any(|r| r.name.to_lowercase() == name_lower)
    {
        return Ok(true);
    }
    if name.is_ascii() || tx.get_database_backend() != DatabaseBackend::Sqlite {
        return Ok(false);
    }
    let mut scan_q = roles::Entity::find();
    if let Some(id) = exclude_id {
        scan_q = scan_q.filter(roles::Column::Id.ne(id));
    }
    Ok(scan_q
        .all(tx)
        .await?
        .into_iter()
        .any(|r| r.name.to_lowercase() == name_lower))
}

async fn load_expanded_role_permissions_tx(
    tx: &DatabaseTransaction,
    role: &roles::Model,
) -> Result<BTreeSet<String>, CoreError> {
    let rows: Vec<String> = role_permissions::Entity::find()
        .filter(role_permissions::Column::RoleId.eq(role.id))
        .all(tx)
        .await?
        .into_iter()
        .map(|rp| rp.permission)
        .collect();
    Ok(expand_role_permissions(&RolePolicy {
        name: role.name.clone(),
        is_system: role.is_system,
        permissions: rows,
    }))
}

impl IamService {
    pub async fn list_roles(&self) -> Result<Vec<RoleView>, CoreError> {
        let conn = self.db.read().conn();
        let role_rows = roles::Entity::find()
            .order_by_asc(roles::Column::Id)
            .all(conn)
            .await?;
        let perm_rows = role_permissions::Entity::find().all(conn).await?;
        let mut perm_map: HashMap<i64, Vec<String>> = HashMap::new();
        for p in perm_rows {
            perm_map.entry(p.role_id).or_default().push(p.permission);
        }
        Ok(role_rows
            .into_iter()
            .map(|r| {
                let mut perms = perm_map.remove(&r.id).unwrap_or_default();
                perms.sort();
                RoleView {
                    id: RoleId::new(r.id),
                    name: r.name,
                    description: if r.description.is_empty() {
                        None
                    } else {
                        Some(r.description)
                    },
                    is_system: r.is_system,
                    permissions: perms,
                    created_at: r.created_at.with_timezone(&Utc),
                    updated_at: r.updated_at.with_timezone(&Utc),
                }
            })
            .collect())
    }

    pub async fn create_role(
        &self,
        input: SaveRoleInput,
        actor_id: Option<UserId>,
        audit: AuditContext,
    ) -> Result<RoleView, CoreError> {
        self.create_role_with_actor_permissions(input, actor_id, None, audit)
            .await
    }

    pub async fn create_role_with_actor_permissions(
        &self,
        input: SaveRoleInput,
        actor_id: Option<UserId>,
        actor_permissions: Option<&BTreeSet<String>>,
        audit: AuditContext,
    ) -> Result<RoleView, CoreError> {
        let name = validate_role_name(&input.name)?;
        let description = normalize_role_description(input.description.as_deref())?;
        let perms = validate_permissions(&input.permissions)?;
        let now = Utc::now().fixed_offset();
        let actor_str = actor_id.map(|u| u.to_string());
        let actor_perms_cap = actor_permissions.cloned();

        let saved = self
            .db
            .write_tx(|tx| {
                let name = name.clone();
                let description = description.clone();
                let perms = perms.clone();
                let actor_str = actor_str.clone();
                let actor_perms_cap = actor_perms_cap.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    if let Some(actor_perms) = resolve_actor_permissions_tx(
                        tx,
                        actor_id,
                        actor_perms_cap.as_ref(),
                        false,
                    )
                    .await?
                    {
                        if !actor_perms.contains("system.users") {
                            return Err(CoreError::Forbidden(
                                "Missing required permission 'system.users'".to_string(),
                            ));
                        }
                        let requested: BTreeSet<String> = perms.iter().cloned().collect();
                        ensure_perms_subset(
                            &actor_perms,
                            &requested,
                            "Cannot create a role with permissions you do not hold",
                        )?;
                    }
                    if is_builtin_role_case_insensitive(&name) {
                        return Err(CoreError::Conflict(format!(
                            "Role name '{name}' conflicts with a built-in role"
                        )));
                    }
                    // Unicode-safe case-insensitive collision check (SQLite LOWER is ASCII-only).
                    if role_name_exists_ci(tx, &name, None).await? {
                        return Err(CoreError::Conflict(
                            "A role with this name already exists".into(),
                        ));
                    }
                    let row = roles::ActiveModel {
                        name: Set(name.clone()),
                        description: Set(description),
                        is_system: Set(false),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await
                    .map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict("A role with this name already exists".into())
                        } else {
                            CoreError::from(e)
                        }
                    })?;
                    for p in &perms {
                        role_permissions::ActiveModel {
                            role_id: Set(row.id),
                            permission: Set(p.clone()),
                        }
                        .insert(tx)
                        .await?;
                    }
                    record_audit_tx(
                        tx,
                        actor_str.as_deref(),
                        "iam.role_created",
                        None,
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({ "role_id": row.id, "role_name": name, "permissions": perms })),
                    )
                    .await?;
                    Ok::<_, CoreError>(row)
                })
            })
            .await?;

        Ok(RoleView {
            id: RoleId::new(saved.id),
            name: saved.name,
            description: if saved.description.is_empty() {
                None
            } else {
                Some(saved.description)
            },
            is_system: saved.is_system,
            permissions: perms,
            created_at: saved.created_at.with_timezone(&Utc),
            updated_at: saved.updated_at.with_timezone(&Utc),
        })
    }

    pub async fn update_role(
        &self,
        id: RoleId,
        input: SaveRoleInput,
        actor_id: Option<UserId>,
        audit: AuditContext,
    ) -> Result<RoleView, CoreError> {
        self.update_role_with_actor_permissions(id, input, actor_id, None, audit)
            .await
    }

    pub async fn update_role_with_actor_permissions(
        &self,
        id: RoleId,
        input: SaveRoleInput,
        actor_id: Option<UserId>,
        actor_permissions: Option<&BTreeSet<String>>,
        audit: AuditContext,
    ) -> Result<RoleView, CoreError> {
        let name = validate_role_name(&input.name)?;
        let description = normalize_role_description(input.description.as_deref())?;
        let perms = validate_permissions(&input.permissions)?;
        let now = Utc::now().fixed_offset();
        let actor_str = actor_id.map(|u| u.to_string());
        let actor_perms_cap = actor_permissions.cloned();
        let privilege_guards = self.user_privilege_guards.clone();
        let lifecycle_hooks = self.iam_lifecycle_hooks.clone();

        let (saved, auth_settings_updated) = self
            .db
            .write_tx(|tx| {
                let name = name.clone();
                let description = description.clone();
                let perms = perms.clone();
                let actor_str = actor_str.clone();
                let actor_perms_cap = actor_perms_cap.clone();
                let privilege_guards = privilege_guards.clone();
                let lifecycle_hooks = lifecycle_hooks.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    // Canonical PG lock order: Admin role -> settings(auth) -> target role -> users sorted.
                    let _ = lock_admin_role_tx(tx).await?;
                    let _ = lock_settings_auth_tx(tx).await?;
                    lock_roles_sorted_tx(tx, &[id.as_i64()]).await?;
                    let assigned_user_ids: Vec<UserId> = user_roles::Entity::find()
                        .filter(user_roles::Column::RoleId.eq(id.as_i64()))
                        .all(tx)
                        .await?
                        .into_iter()
                        .filter_map(|ur| ur.user_id.parse::<UserId>().ok())
                        .collect();
                    let mut lock_uids = assigned_user_ids.clone();
                    if let Some(aid) = actor_id {
                        lock_uids.push(aid);
                    }
                    if !lock_uids.is_empty() {
                        lock_users_sorted_tx(tx, &lock_uids).await?;
                    }

                    // Authorize actor BEFORE returning target-state 409 conflicts.
                    let actor_ctx =
                        resolve_actor_context_tx(tx, actor_id, actor_perms_cap.as_ref(), false)
                            .await?;
                    if let Some(ref ac) = actor_ctx
                        && !ac.permissions.contains("system.users")
                    {
                        return Err(CoreError::Forbidden(
                            "Missing required permission 'system.users'".to_string(),
                        ));
                    }

                    let existing = roles::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                        .ok_or_else(|| CoreError::NotFound(format!("Role {id} not found")))?;
                    if let Some(ref ac) = actor_ctx {
                        let existing_expanded =
                            load_expanded_role_permissions_tx(tx, &existing).await?;
                        ensure_perms_subset(
                            &ac.permissions,
                            &existing_expanded,
                            "Cannot modify a role that grants permissions you do not hold",
                        )?;
                        let requested_expanded = expand_role_permissions(&RolePolicy {
                            name: name.clone(),
                            is_system: existing.is_system,
                            permissions: perms.clone(),
                        });
                        ensure_perms_subset(
                            &ac.permissions,
                            &requested_expanded,
                            "Cannot assign permissions to a role that you do not hold",
                        )?;
                        if !ac.is_effective_admin {
                            if marquee_domain::permissions::is_builtin_role(&existing.name) {
                                return Err(CoreError::Forbidden(
                                    "Only Admins can modify built-in roles".to_string(),
                                ));
                            }
                            if let Some(aid) = actor_id {
                                let holds_role = user_roles::Entity::find()
                                    .filter(user_roles::Column::UserId.eq(aid.to_string()))
                                    .filter(user_roles::Column::RoleId.eq(existing.id))
                                    .count(tx)
                                    .await?
                                    > 0;
                                if holds_role {
                                    return Err(CoreError::Forbidden(
                                        "Cannot modify a role assigned to your own account"
                                            .to_string(),
                                    ));
                                }
                            }
                            if auth_settings_references_any_tx(tx, &[&existing.name, &name]).await?
                            {
                                return Err(CoreError::Forbidden(
                                    "Only Admins can modify roles referenced in Auth Settings"
                                        .to_string(),
                                ));
                            }
                            if let Some(ref live_principal) = ac.principal {
                                for guard in &privilege_guards {
                                    guard
                                        .ensure_actor_can_manage_role_policy_tx(
                                            tx,
                                            live_principal,
                                            existing.id,
                                            &existing_expanded,
                                        )
                                        .await?;
                                    guard
                                        .ensure_actor_can_manage_role_policy_tx(
                                            tx,
                                            live_principal,
                                            existing.id,
                                            &requested_expanded,
                                        )
                                        .await?;
                                }
                            }
                        }
                    }
                    if existing.is_system {
                        return Err(CoreError::Conflict(
                            "System roles cannot be modified".to_string(),
                        ));
                    }
                    if marquee_domain::permissions::is_builtin_role(&existing.name) {
                        if existing.name != name {
                            return Err(CoreError::Conflict(
                                "Built-in roles cannot be renamed".to_string(),
                            ));
                        }
                    } else if is_builtin_role_case_insensitive(&name) {
                        return Err(CoreError::Conflict(format!(
                            "Role name '{name}' conflicts with a built-in role"
                        )));
                    }

                    let old_name = existing.name.clone();
                    let renamed = old_name != name;
                    if renamed && role_name_exists_ci(tx, &name, Some(existing.id)).await? {
                        return Err(CoreError::Conflict(
                            "A role with this name already exists".into(),
                        ));
                    }

                    let mut am: roles::ActiveModel = existing.into();
                    am.name = Set(name.clone());
                    am.description = Set(description);
                    am.updated_at = Set(now);
                    let row = am.update(tx).await.map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict("A role with this name already exists".into())
                        } else {
                            CoreError::from(e)
                        }
                    })?;

                    let auth_updated = if renamed {
                        rewrite_auth_settings_role_name_tx(tx, &old_name, &name, now).await?
                    } else {
                        false
                    };

                    role_permissions::Entity::delete_many()
                        .filter(role_permissions::Column::RoleId.eq(row.id))
                        .exec(tx)
                        .await?;
                    for p in &perms {
                        role_permissions::ActiveModel {
                            role_id: Set(row.id),
                            permission: Set(p.clone()),
                        }
                        .insert(tx)
                        .await?;
                    }
                    // Re-verify every assigned user's post-update effective privileges so adding
                    // `requests.auto_approve` or `requests.unlimited` cannot activate `auto_approve: None`
                    // grants on another role or per-user override held by those users.
                    if let Some(ref ac) = actor_ctx
                        && !ac.is_effective_admin
                        && let Some(ref live_principal) = ac.principal
                        && !assigned_user_ids.is_empty()
                    {
                        let assigned_strs: Vec<String> =
                            assigned_user_ids.iter().map(|u| u.to_string()).collect();
                        for chunk in assigned_strs.chunks(500) {
                            let assigned_users = users::Entity::find()
                                .filter(users::Column::Id.is_in(chunk.to_vec()))
                                .all(tx)
                                .await?;
                            for user in &assigned_users {
                                let post_principal = load_principal_conn(tx, user).await?;
                                for guard in &privilege_guards {
                                    guard
                                        .ensure_actor_can_manage_target_user_tx(
                                            tx,
                                            live_principal,
                                            &post_principal,
                                        )
                                        .await?;
                                }
                            }
                        }
                    }
                    for hook in &lifecycle_hooks {
                        hook.after_role_updated_tx(tx, row.id).await?;
                    }
                    record_audit_tx(
                        tx,
                        actor_str.as_deref(),
                        "iam.role_updated",
                        None,
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({
                            "role_id": row.id,
                            "role_name": name,
                            "previous_name": renamed.then_some(old_name),
                            "permissions": perms,
                        })),
                    )
                    .await?;
                    Ok::<_, CoreError>((row, auth_updated))
                })
            })
            .await?;

        if auth_settings_updated && let Some(ref config_store) = self.config_store {
            config_store.invalidate_key(CONFIG_KEY_AUTH).await;
        }
        self.auth.sessions().invalidate_all().await;

        Ok(RoleView {
            id: RoleId::new(saved.id),
            name: saved.name,
            description: if saved.description.is_empty() {
                None
            } else {
                Some(saved.description)
            },
            is_system: saved.is_system,
            permissions: perms,
            created_at: saved.created_at.with_timezone(&Utc),
            updated_at: saved.updated_at.with_timezone(&Utc),
        })
    }

    pub async fn delete_role(
        &self,
        id: RoleId,
        actor_id: Option<UserId>,
        audit: AuditContext,
    ) -> Result<(), CoreError> {
        self.delete_role_with_actor_permissions(id, actor_id, None, audit)
            .await
    }

    pub async fn delete_role_with_actor_permissions(
        &self,
        id: RoleId,
        actor_id: Option<UserId>,
        actor_permissions: Option<&BTreeSet<String>>,
        audit: AuditContext,
    ) -> Result<(), CoreError> {
        let actor_str = actor_id.map(|u| u.to_string());
        let actor_perms_cap = actor_permissions.cloned();
        let guards = self.role_delete_guards.clone();
        let privilege_guards = self.user_privilege_guards.clone();
        self.db
            .write_tx(|tx| {
                let actor_str = actor_str.clone();
                let actor_perms_cap = actor_perms_cap.clone();
                let guards = guards.clone();
                let privilege_guards = privilege_guards.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    // Canonical PG lock order: Admin role -> settings(auth) -> target role -> actor.
                    let _ = lock_admin_role_tx(tx).await?;
                    let _ = lock_settings_auth_tx(tx).await?;
                    lock_roles_sorted_tx(tx, &[id.as_i64()]).await?;
                    if let Some(aid) = actor_id {
                        lock_users_sorted_tx(tx, &[aid]).await?;
                    }

                    // Authorize actor BEFORE returning target-state 409 conflicts.
                    let actor_ctx =
                        resolve_actor_context_tx(tx, actor_id, actor_perms_cap.as_ref(), false)
                            .await?;
                    if let Some(ref ac) = actor_ctx
                        && !ac.permissions.contains("system.users")
                    {
                        return Err(CoreError::Forbidden(
                            "Missing required permission 'system.users'".to_string(),
                        ));
                    }

                    let existing = roles::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                        .ok_or_else(|| CoreError::NotFound(format!("Role {id} not found")))?;
                    if let Some(ref ac) = actor_ctx {
                        let existing_expanded =
                            load_expanded_role_permissions_tx(tx, &existing).await?;
                        ensure_perms_subset(
                            &ac.permissions,
                            &existing_expanded,
                            "Cannot delete a role that grants permissions you do not hold",
                        )?;
                        if !ac.is_effective_admin
                            && let Some(ref live_principal) = ac.principal
                        {
                            for guard in &privilege_guards {
                                guard
                                    .ensure_actor_can_manage_role_policy_tx(
                                        tx,
                                        live_principal,
                                        existing.id,
                                        &existing_expanded,
                                    )
                                    .await?;
                            }
                        }
                    }
                    if existing.is_system
                        || marquee_domain::permissions::is_builtin_role(&existing.name)
                    {
                        return Err(CoreError::Conflict(
                            "Built-in and system roles cannot be deleted".to_string(),
                        ));
                    }
                    let role_name = existing.name.clone();

                    // Block deletion while any user is still assigned this role (IAM-03).
                    let assigned_users = user_roles::Entity::find()
                        .filter(user_roles::Column::RoleId.eq(id.as_i64()))
                        .count(tx)
                        .await?;
                    if assigned_users > 0 {
                        return Err(CoreError::Conflict(format!(
                            "Cannot delete role '{role_name}' while it is assigned to {assigned_users} user(s). Reassign those users first."
                        )));
                    }

                    // Block deletion while settings.auth references this role (IAM-03).
                    if auth_settings_references_any_tx(tx, &[&role_name]).await? {
                        return Err(CoreError::Conflict(format!(
                            "Cannot delete role '{role_name}' because it is referenced in Auth Settings (default_role or group_role_map). Update Auth Settings first."
                        )));
                    }

                    // Invoke registered sidecar RoleDeleteGuards (e.g. InviteRoleDeleteGuard).
                    for guard in &guards {
                        guard.before_role_delete_tx(tx, id.as_i64()).await?;
                    }

                    roles::Entity::delete_by_id(id.as_i64())
                        .exec(tx)
                        .await
                        .map_err(|e| {
                            if crate::error::is_foreign_key_violation(&e) {
                                CoreError::Conflict(
                                    "Cannot delete role because it is still referenced by existing records"
                                        .to_string(),
                                )
                            } else {
                                CoreError::from(e)
                            }
                        })?;
                    record_audit_tx(
                        tx,
                        actor_str.as_deref(),
                        "iam.role_deleted",
                        None,
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({ "role_id": id.as_i64(), "role_name": role_name })),
                    )
                    .await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await?;
        self.auth.sessions().invalidate_all().await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_name_and_builtin_collision_checks() {
        assert_eq!(validate_role_name("  MediaOps  ").unwrap(), "MediaOps");
        assert!(validate_role_name("   ").is_err());
        assert!(validate_role_name("bad\nname").is_err());
        assert!(is_builtin_role_case_insensitive("admin"));
        assert!(is_builtin_role_case_insensitive("VIEWER"));
        assert!(!is_builtin_role_case_insensitive("CustomRole"));
    }

    #[test]
    fn validate_permissions_dedups_and_rejects_unknown() {
        let perms = validate_permissions(&[
            " library.view ".to_string(),
            "library.view".to_string(),
            "queue.view".to_string(),
        ])
        .unwrap();
        assert_eq!(perms, vec!["library.view", "queue.view"]);
        assert!(validate_permissions(&["not.a.perm".to_string()]).is_err());
    }
}
