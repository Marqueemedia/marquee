//! Per-user permission override management (`set_user_permission_overrides`).
//!
//! Owns validating, authorizing, and replacing `user_permission_overrides` rows for a target user.
//! Does *not* own user lifecycle CRUD (`iam::users`) or role CRUD (`iam::roles`).
//! Invariants: follows canonical PG lock order (`roles(Admin)` -> `users(target)`); checks live
//! actor permissions (`system.users`, effective Admin, subset) *before* returning target-state
//! `409 Conflict` when rejecting ghost `Deny` overrides on a system `Admin`.

use std::collections::{BTreeMap, BTreeSet};

use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use serde_json::json;

use marquee_db::entities::{user_permission_overrides, user_roles, users};
use marquee_domain::{
    PermissionEffect, UserId,
    permissions::{ALL_PERMISSIONS, PermissionOverride, compute_effective_permissions},
};

use crate::auth::{AuditContext, load_principal_conn, record_audit_tx};
use crate::error::CoreError;

use super::anti_escalation::{
    ensure_perms_subset, load_role_policies_tx, lock_admin_role_tx, lock_users_sorted_tx,
    principal_is_system_admin, resolve_actor_context_tx,
};
use super::{IamService, PermissionOverrideInput, UserView};

impl IamService {
    pub async fn set_user_permission_overrides(
        &self,
        id: UserId,
        overrides: Vec<PermissionOverrideInput>,
        actor_id: Option<UserId>,
        audit: AuditContext,
    ) -> Result<UserView, CoreError> {
        self.set_user_permission_overrides_with_actor_permissions(
            id, overrides, actor_id, None, audit,
        )
        .await
    }

    pub async fn set_user_permission_overrides_with_actor_permissions(
        &self,
        id: UserId,
        overrides: Vec<PermissionOverrideInput>,
        actor_id: Option<UserId>,
        actor_permissions: Option<&BTreeSet<String>>,
        audit: AuditContext,
    ) -> Result<UserView, CoreError> {
        let mut deduped = BTreeMap::new();
        for ov in overrides {
            let trimmed = ov.permission.trim();
            if !ALL_PERMISSIONS.contains(&trimmed) {
                return Err(CoreError::validation(
                    format!("Unknown permission '{trimmed}'"),
                    Some("overrides"),
                ));
            }
            if deduped.insert(trimmed.to_string(), ov.effect).is_some() {
                return Err(CoreError::validation(
                    format!("Duplicate permission override for '{trimmed}'"),
                    Some("overrides"),
                ));
            }
        }
        let has_any_deny = deduped.values().any(|eff| *eff == PermissionEffect::Deny);
        let overrides: Vec<PermissionOverrideInput> = deduped
            .into_iter()
            .map(|(permission, effect)| PermissionOverrideInput { permission, effect })
            .collect();
        let uid_str = id.to_string();
        let actor_str = actor_id.map(|u| u.to_string());
        let actor_perms_cap = actor_permissions.cloned();
        let privilege_guards = self.user_privilege_guards.clone();
        let lifecycle_hooks = self.iam_lifecycle_hooks.clone();
        self.db
            .write_tx(|tx| {
                let uid_str = uid_str.clone();
                let actor_str = actor_str.clone();
                let actor_perms_cap = actor_perms_cap.clone();
                let privilege_guards = privilege_guards.clone();
                let lifecycle_hooks = lifecycle_hooks.clone();
                let overrides = overrides.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    // Canonical PG lock order: Admin role -> target/actor users sorted by id.
                    let _ = lock_admin_role_tx(tx).await?;
                    let mut lock_uids = vec![id];
                    if let Some(aid) = actor_id {
                        lock_uids.push(aid);
                    }
                    lock_users_sorted_tx(tx, &lock_uids).await?;

                    // Authorize acting user BEFORE inspecting/revealing target-state 409 conflicts.
                    let actor =
                        resolve_actor_context_tx(tx, actor_id, actor_perms_cap.as_ref(), false)
                            .await?;
                    if let Some(ref actor_ctx) = actor {
                        if !actor_ctx.permissions.contains("system.users") {
                            return Err(CoreError::Forbidden(
                                "Missing required permission 'system.users'".to_string(),
                            ));
                        }
                        if actor_id == Some(id) && !actor_ctx.is_effective_admin {
                            return Err(CoreError::Forbidden(
                                "Cannot modify your own permission overrides".to_string(),
                            ));
                        }
                    }

                    let existing = users::Entity::find_by_id(&uid_str)
                        .one(tx)
                        .await?
                        .ok_or_else(|| CoreError::NotFound(format!("User {id} not found")))?;
                    let target_principal = load_principal_conn(tx, &existing).await?;
                    let target_is_admin = principal_is_system_admin(&target_principal);

                    if let Some(ref actor_ctx) = actor {
                        if target_is_admin && !actor_ctx.is_effective_admin {
                            return Err(CoreError::Forbidden(
                                "Only Admins can modify permission overrides for a system Admin user"
                                    .to_string(),
                            ));
                        }
                        ensure_perms_subset(
                            &actor_ctx.permissions,
                            &target_principal.permissions,
                            "Cannot modify permission overrides for a user who holds permissions you do not hold",
                        )?;
                        if actor_id != Some(id)
                            && let Some(ref live_principal) = actor_ctx.principal
                        {
                            for guard in &privilege_guards {
                                guard
                                    .ensure_actor_can_manage_target_user_tx(
                                        tx,
                                        live_principal,
                                        &target_principal,
                                    )
                                    .await?;
                            }
                        }
                        for ov in &overrides {
                            if ov.effect == PermissionEffect::Grant
                                && !actor_ctx.permissions.contains(&ov.permission)
                            {
                                return Err(CoreError::Forbidden(format!(
                                    "Cannot grant permission '{}' that you do not hold",
                                    ov.permission
                                )));
                            }
                        }
                        let target_role_ids: Vec<i64> = user_roles::Entity::find()
                            .filter(user_roles::Column::UserId.eq(&uid_str))
                            .all(tx)
                            .await?
                            .into_iter()
                            .map(|ur| ur.role_id)
                            .collect();
                        let role_policies = load_role_policies_tx(tx, &target_role_ids).await?;
                        let domain_overrides: Vec<PermissionOverride> = overrides
                            .iter()
                            .map(|ov| PermissionOverride {
                                permission: ov.permission.clone(),
                                effect: ov.effect,
                            })
                            .collect();
                        let resulting_perms =
                            compute_effective_permissions(&role_policies, &domain_overrides);
                        ensure_perms_subset(
                            &actor_ctx.permissions,
                            &resulting_perms,
                            "Cannot grant permissions you do not hold",
                        )?;
                    }

                    // System Admin unconditionally holds all permissions; reject ghost Deny rows (IAM-12).
                    if target_is_admin && has_any_deny {
                        return Err(CoreError::Conflict(
                            "Cannot apply Deny permission overrides to a system Admin user; demote from Admin first"
                                .to_string(),
                        ));
                    }

                    user_permission_overrides::Entity::delete_many()
                        .filter(user_permission_overrides::Column::UserId.eq(&uid_str))
                        .exec(tx)
                        .await?;
                    let mut granted_perms = Vec::new();
                    let mut denied_perms = Vec::new();
                    for ov in overrides {
                        match ov.effect {
                            PermissionEffect::Grant => granted_perms.push(ov.permission.clone()),
                            PermissionEffect::Deny => denied_perms.push(ov.permission.clone()),
                        }
                        user_permission_overrides::ActiveModel {
                            user_id: Set(uid_str.clone()),
                            permission: Set(ov.permission),
                            effect: Set(ov.effect.as_str().to_string()),
                        }
                        .insert(tx)
                        .await?;
                    }
                    // Re-verify sidecar effective privileges against the post-override principal
                    // (catches Grant("requests.auto_approve") activating auto_approve: None grants).
                    if let Some(ref actor_ctx) = actor
                        && !actor_ctx.is_effective_admin
                        && actor_id != Some(id)
                        && let Some(ref live_principal) = actor_ctx.principal
                    {
                        let post_principal = load_principal_conn(tx, &existing).await?;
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
                    for hook in &lifecycle_hooks {
                        hook.after_user_updated_tx(tx, id, existing.disabled).await?;
                    }
                    record_audit_tx(
                        tx,
                        actor_str.as_deref(),
                        "iam.user_overrides_updated",
                        None,
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({
                            "target_user_id": uid_str,
                            "username": existing.username,
                            "grants": granted_perms,
                            "denies": denied_perms,
                        })),
                    )
                    .await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await?;
        self.auth.sessions().invalidate_user(id).await;
        self.get_user(id).await
    }
}
