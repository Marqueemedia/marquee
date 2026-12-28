//! IAM user lifecycle mutations (`create_user`, `update_user`, `delete_user`).
//!
//! Owns creating, updating, and deleting `users` plus manual `user_roles` updates inside
//! write transactions.
//! Does *not* own read projections (`iam::user_views`), permission overrides
//! (`iam::user_overrides`), role CRUD (`iam::roles`), or anti-escalation helpers
//! (`iam::anti_escalation`).
//! Invariants: follows canonical PG lock order (`roles(Admin)` -> target `roles` sorted ->
//! `users` sorted); preserves IdP-synced `user_roles.source` rows; rejects self-delete and
//! self-disable (`409`); records exact `username_changed`/`email_changed` flags in audit logs.

use std::collections::{BTreeSet, HashSet};

use chrono::Utc;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use secrecy::ExposeSecret;
use serde_json::json;

use marquee_db::entities::{roles, sessions, user_permission_overrides, user_roles, users};
use marquee_domain::{PermissionEffect, UserId, permissions::ROLE_ADMIN};

use crate::auth::{
    AuditContext, ensure_not_last_admin_with_proxy, find_user_by_username_ci, load_principal_conn,
    normalize_and_validate_email, record_audit_tx, validate_username,
};
use crate::error::{CoreError, is_unique_violation};

use super::anti_escalation::{
    MANUAL_ROLE_SOURCES, ensure_perms_subset, fetch_and_verify_roles_tx,
    load_roles_effective_permissions_tx, lock_admin_role_tx, lock_roles_sorted_tx,
    lock_users_sorted_tx, principal_is_system_admin, resolve_actor_context_tx,
};
use super::{CreateUserInput, IamService, UpdateUserInput, UserView};

impl IamService {
    pub async fn create_user(
        &self,
        input: CreateUserInput,
        actor_id: Option<UserId>,
        audit: AuditContext,
    ) -> Result<UserView, CoreError> {
        self.create_user_with_actor_permissions(input, actor_id, None, audit)
            .await
    }

    pub async fn create_user_with_actor_permissions(
        &self,
        input: CreateUserInput,
        actor_id: Option<UserId>,
        actor_permissions: Option<&BTreeSet<String>>,
        audit: AuditContext,
    ) -> Result<UserView, CoreError> {
        let username = validate_username(&input.username, "username")?;
        let email = normalize_and_validate_email(input.email.as_deref(), "email")?;
        let password_hash = match input
            .password
            .as_ref()
            .filter(|s| !s.expose_secret().is_empty())
        {
            Some(pw) => Some(self.auth.hash_secret_password_for_user(pw).await?),
            None => None,
        };
        let new_id = UserId::new_v7();
        let now = Utc::now().fixed_offset();
        let mut seen_roles = BTreeSet::new();
        let role_ids: Vec<i64> = input
            .role_ids
            .into_iter()
            .map(|r| r.as_i64())
            .filter(|rid| seen_roles.insert(*rid))
            .collect();
        let actor_str = actor_id.map(|u| u.to_string());
        let actor_perms_cap = actor_permissions.cloned();
        let privilege_guards = self.user_privilege_guards.clone();

        let saved = self
            .db
            .write_tx(|tx| {
                let username = username.clone();
                let email = email.clone();
                let password_hash = password_hash.clone();
                let role_ids = role_ids.clone();
                let actor_str = actor_str.clone();
                let actor_perms_cap = actor_perms_cap.clone();
                let privilege_guards = privilege_guards.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    // Canonical PG lock order: Admin role -> target roles sorted -> actor user.
                    let _ = lock_admin_role_tx(tx).await?;
                    lock_roles_sorted_tx(tx, &role_ids).await?;
                    if let Some(aid) = actor_id {
                        lock_users_sorted_tx(tx, &[aid]).await?;
                    }

                    let target_roles = fetch_and_verify_roles_tx(tx, &role_ids).await?;
                    if let Some(actor) =
                        resolve_actor_context_tx(tx, actor_id, actor_perms_cap.as_ref(), false)
                            .await?
                    {
                        if !actor.permissions.contains("system.users") {
                            return Err(CoreError::Forbidden(
                                "Missing required permission 'system.users'".to_string(),
                            ));
                        }
                        if target_roles.iter().any(|r| r.is_system) && !actor.is_effective_admin {
                            return Err(CoreError::Forbidden(
                                "Only Admins can assign system roles".to_string(),
                            ));
                        }
                        let assigned_perms =
                            load_roles_effective_permissions_tx(tx, &role_ids).await?;
                        ensure_perms_subset(
                            &actor.permissions,
                            &assigned_perms,
                            "Cannot assign roles granting permissions you do not hold",
                        )?;
                        if let Some(ref live_principal) = actor.principal {
                            for guard in &privilege_guards {
                                guard
                                    .ensure_actor_can_assign_roles_tx(tx, live_principal, &role_ids)
                                    .await?;
                            }
                        }
                    }

                    if !username.is_ascii()
                        && find_user_by_username_ci(tx, &username).await?.is_some()
                    {
                        return Err(CoreError::Conflict("Username already exists".to_string()));
                    }

                    let row = users::ActiveModel {
                        id: Set(new_id.to_string()),
                        username: Set(username.clone()),
                        email: Set(email),
                        password_hash: Set(password_hash),
                        disabled: Set(input.disabled),
                        preferences_json: Set("{}".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                    }
                    .insert(tx)
                    .await
                    .map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict("Username or email already exists".into())
                        } else {
                            CoreError::from(e)
                        }
                    })?;

                    for rid in &role_ids {
                        user_roles::ActiveModel {
                            user_id: Set(row.id.clone()),
                            role_id: Set(*rid),
                            source: Set("manual".to_string()),
                        }
                        .insert(tx)
                        .await?;
                    }

                    // Re-verify sidecar effective privileges against the newly created principal
                    // (catches auto_approve: None inheritance when combined with requests.auto_approve).
                    if let Some(actor) =
                        resolve_actor_context_tx(tx, actor_id, actor_perms_cap.as_ref(), false)
                            .await?
                        && !actor.is_effective_admin
                        && let Some(ref live_principal) = actor.principal
                    {
                        let post_principal = load_principal_conn(tx, &row).await?;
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

                    record_audit_tx(
                        tx,
                        actor_str.as_deref(),
                        "iam.user_created",
                        None,
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({
                            "target_user_id": row.id,
                            "username": username,
                            "role_ids": role_ids,
                            "disabled": input.disabled,
                        })),
                    )
                    .await?;

                    Ok::<_, CoreError>(row)
                })
            })
            .await?;

        self.build_user_view(&saved).await
    }

    pub async fn update_user(
        &self,
        id: UserId,
        input: UpdateUserInput,
        actor_id: Option<UserId>,
        audit: AuditContext,
    ) -> Result<UserView, CoreError> {
        self.update_user_with_actor_permissions(id, input, actor_id, None, audit)
            .await
    }

    pub async fn update_user_with_actor_permissions(
        &self,
        id: UserId,
        input: UpdateUserInput,
        actor_id: Option<UserId>,
        actor_permissions: Option<&BTreeSet<String>>,
        audit: AuditContext,
    ) -> Result<UserView, CoreError> {
        // Prevent an administrator from disabling their own active session (IAM-05).
        if actor_id == Some(id) && input.disabled == Some(true) {
            return Err(CoreError::Conflict(
                "Cannot disable your own account".to_string(),
            ));
        }

        // Validate input upfront before burning Argon2 CPU or acquiring the DB write lock.
        let validated_username = match input.username {
            Some(ref u) => Some(validate_username(u, "username")?),
            None => None,
        };
        let validated_email = match input.email {
            Some(ref email_opt) => {
                Some(normalize_and_validate_email(email_opt.as_deref(), "email")?)
            }
            None => None,
        };
        let deduped_role_ids = input.role_ids.map(|list| {
            let mut seen = BTreeSet::new();
            list.into_iter()
                .map(|r| r.as_i64())
                .filter(|rid| seen.insert(*rid))
                .collect::<Vec<i64>>()
        });
        let new_pw_hash = match input
            .password
            .as_ref()
            .filter(|s| !s.expose_secret().is_empty())
        {
            Some(pw) => Some(self.auth.hash_secret_password_for_user(pw).await?),
            None => None,
        };
        let now = Utc::now().fixed_offset();
        let actor_str = actor_id.map(|u| u.to_string());
        let actor_perms_cap = actor_permissions.cloned();
        let privilege_guards = self.user_privilege_guards.clone();
        let lifecycle_hooks = self.iam_lifecycle_hooks.clone();
        let uid_str = id.to_string();
        let auth_env_proxy = self.auth.env_trusted_proxies_configured();

        let saved = self
            .db
            .write_tx(|tx| {
                let validated_username = validated_username.clone();
                let validated_email = validated_email.clone();
                let deduped_role_ids = deduped_role_ids.clone();
                let audit = audit.clone();
                let input_disabled = input.disabled;
                let new_pw_hash = new_pw_hash.clone();
                let actor_str = actor_str.clone();
                let actor_perms_cap = actor_perms_cap.clone();
                let privilege_guards = privilege_guards.clone();
                let lifecycle_hooks = lifecycle_hooks.clone();
                let uid_str = uid_str.clone();
                Box::pin(async move {
                    // Canonical PG lock order: Admin role -> target roles sorted -> users sorted.
                    let admin_role = lock_admin_role_tx(tx).await?;
                    if let Some(ref new_roles) = deduped_role_ids {
                        lock_roles_sorted_tx(tx, new_roles).await?;
                    }
                    let mut lock_uids = vec![id];
                    if let Some(aid) = actor_id {
                        lock_uids.push(aid);
                    }
                    lock_users_sorted_tx(tx, &lock_uids).await?;

                    let actor =
                        resolve_actor_context_tx(tx, actor_id, actor_perms_cap.as_ref(), false)
                            .await?;
                    if let Some(ref actor_ctx) = actor {
                        if !actor_ctx.permissions.contains("system.users") {
                            return Err(CoreError::Forbidden(
                                "Missing required permission 'system.users'".to_string(),
                            ));
                        }
                        if actor_id == Some(id)
                            && deduped_role_ids.is_some()
                            && !actor_ctx.is_effective_admin
                        {
                            return Err(CoreError::Forbidden(
                                "Cannot modify your own role assignments".to_string(),
                            ));
                        }
                    }

                    let existing = users::Entity::find_by_id(&uid_str)
                        .one(tx)
                        .await?
                        .ok_or_else(|| CoreError::NotFound(format!("User {id} not found")))?;

                    if let Some(ref actor_ctx) = actor {
                        let target_principal = load_principal_conn(tx, &existing).await?;
                        if principal_is_system_admin(&target_principal)
                            && !actor_ctx.is_effective_admin
                        {
                            return Err(CoreError::Forbidden(
                                "Only Admins can modify a system Admin user".to_string(),
                            ));
                        }
                        ensure_perms_subset(
                            &actor_ctx.permissions,
                            &target_principal.permissions,
                            "Cannot modify a user who holds permissions you do not hold",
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
                    }

                    let mut promoted_to_admin = false;
                    let mut needs_last_admin_check = input_disabled == Some(true);
                    let mut preserved_idp_role_ids: HashSet<i64> = HashSet::new();
                    if let Some(ref new_roles) = deduped_role_ids {
                        let target_roles = fetch_and_verify_roles_tx(tx, new_roles).await?;
                        if target_roles.iter().any(|r| r.name == ROLE_ADMIN && r.is_system) {
                            promoted_to_admin = true;
                        }
                        if let Some(ref actor_ctx) = actor {
                            if target_roles.iter().any(|r| r.is_system)
                                && !actor_ctx.is_effective_admin
                            {
                                return Err(CoreError::Forbidden(
                                    "Only Admins can assign system roles".to_string(),
                                ));
                            }
                            let assigned_perms =
                                load_roles_effective_permissions_tx(tx, new_roles).await?;
                            ensure_perms_subset(
                                &actor_ctx.permissions,
                                &assigned_perms,
                                "Cannot assign roles granting permissions you do not hold",
                            )?;
                            if let Some(ref live_principal) = actor_ctx.principal {
                                for guard in &privilege_guards {
                                    guard
                                        .ensure_actor_can_assign_roles_tx(
                                            tx,
                                            live_principal,
                                            new_roles,
                                        )
                                        .await?;
                                }
                            }
                        }
                        // Collect IdP-synced roles that will be preserved across manual updates (IAM-02).
                        let existing_links = user_roles::Entity::find()
                            .filter(user_roles::Column::UserId.eq(&uid_str))
                            .all(tx)
                            .await?;
                        for link in existing_links {
                            if !MANUAL_ROLE_SOURCES.contains(&link.source.as_str()) {
                                preserved_idp_role_ids.insert(link.role_id);
                            }
                        }
                        if !needs_last_admin_check {
                            let admin_role_id = match admin_role {
                                Some(ref ar) => Some(ar.id),
                                None => roles::Entity::find()
                                    .filter(roles::Column::Name.eq(ROLE_ADMIN))
                                    .filter(roles::Column::IsSystem.eq(true))
                                    .one(tx)
                                    .await?
                                    .map(|r| r.id),
                            };
                            if let Some(arid) = admin_role_id
                                && !new_roles.contains(&arid)
                                && !preserved_idp_role_ids.contains(&arid)
                            {
                                needs_last_admin_check = true;
                            }
                        }
                    }
                    if needs_last_admin_check {
                        ensure_not_last_admin_with_proxy(
                            tx,
                            id,
                            auth_env_proxy,
                        )
                        .await?;
                    }

                    if let Some(ref uname) = validated_username
                        && !uname.is_ascii()
                        && let Some(conflict) = find_user_by_username_ci(tx, uname).await?
                        && conflict.id != uid_str
                    {
                        return Err(CoreError::Conflict(
                            "Username or email already exists".into(),
                        ));
                    }

                    let username_changed = validated_username
                        .as_deref()
                        .is_some_and(|u| u != existing.username);
                    let email_changed = validated_email
                        .as_ref()
                        .is_some_and(|e| e != &existing.email);
                    let password_changed = new_pw_hash.is_some();
                    let roles_updated = deduped_role_ids.is_some();

                    let mut am: users::ActiveModel = existing.into();
                    if let Some(uname) = validated_username {
                        am.username = Set(uname);
                    }
                    if let Some(email_opt) = validated_email {
                        am.email = Set(email_opt);
                    }
                    let should_revoke_sessions = password_changed || input_disabled == Some(true);
                    if let Some(hash) = new_pw_hash {
                        am.password_hash = Set(Some(hash));
                    }
                    if let Some(dis) = input_disabled {
                        am.disabled = Set(dis);
                    }
                    am.updated_at = Set(now);

                    let updated = am.update(tx).await.map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict("Username or email already exists".into())
                        } else {
                            CoreError::from(e)
                        }
                    })?;

                    if should_revoke_sessions {
                        sessions::Entity::delete_many()
                            .filter(sessions::Column::UserId.eq(&uid_str))
                            .exec(tx)
                            .await?;
                    }

                    if let Some(ref new_roles) = deduped_role_ids {
                        // Replace only manual/local/invite role assignments; preserve IdP-synced
                        // (`oidc`, `forward_auth`, etc.) rows without duplicating them into `manual`
                        // rows so future IdP group revocations still take effect cleanly (IAM-02).
                        user_roles::Entity::delete_many()
                            .filter(user_roles::Column::UserId.eq(&uid_str))
                            .filter(user_roles::Column::Source.is_in(MANUAL_ROLE_SOURCES))
                            .exec(tx)
                            .await?;
                        for &rid in new_roles {
                            if preserved_idp_role_ids.contains(&rid) {
                                continue;
                            }
                            user_roles::ActiveModel {
                                user_id: Set(uid_str.clone()),
                                role_id: Set(rid),
                                source: Set("manual".to_string()),
                            }
                            .insert(tx)
                            .await?;
                        }
                        // System Admin unconditionally holds all permissions; prune ghost Deny overrides (IAM-12).
                        if promoted_to_admin {
                            user_permission_overrides::Entity::delete_many()
                                .filter(user_permission_overrides::Column::UserId.eq(&uid_str))
                                .filter(
                                    user_permission_overrides::Column::Effect
                                        .eq(PermissionEffect::Deny.as_str()),
                                )
                                .exec(tx)
                                .await?;
                        }
                    }

                    // Re-verify sidecar effective privileges against the post-mutation principal
                    // (catches preserved IdP roles + existing user grants + newly assigned roles).
                    if let Some(ref actor_ctx) = actor
                        && !actor_ctx.is_effective_admin
                        && actor_id != Some(id)
                        && let Some(ref live_principal) = actor_ctx.principal
                    {
                        let post_principal = load_principal_conn(tx, &updated).await?;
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

                    if input_disabled == Some(true) || deduped_role_ids.is_some() {
                        for hook in &lifecycle_hooks {
                            hook.after_user_updated_tx(tx, id, updated.disabled).await?;
                        }
                    }

                    record_audit_tx(
                        tx,
                        actor_str.as_deref(),
                        "iam.user_updated",
                        None,
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({
                            "target_user_id": uid_str,
                            "username": updated.username,
                            "username_changed": username_changed,
                            "email_changed": email_changed,
                            "password_changed": password_changed,
                            "disabled": input_disabled,
                            "roles_updated": roles_updated,
                            "role_ids": deduped_role_ids,
                        })),
                    )
                    .await?;

                    Ok::<_, CoreError>(updated)
                })
            })
            .await?;

        self.auth.sessions().invalidate_user(id).await;
        self.build_user_view(&saved).await
    }

    pub async fn delete_user(
        &self,
        id: UserId,
        actor_id: Option<UserId>,
        audit: AuditContext,
    ) -> Result<(), CoreError> {
        self.delete_user_with_actor_permissions(id, actor_id, None, audit)
            .await
    }

    pub async fn delete_user_with_actor_permissions(
        &self,
        id: UserId,
        actor_id: Option<UserId>,
        actor_permissions: Option<&BTreeSet<String>>,
        audit: AuditContext,
    ) -> Result<(), CoreError> {
        // Reject self-deletion before deleting the user row (avoids fk_audit_logs_user 500, IAM-05).
        if actor_id == Some(id) {
            return Err(CoreError::Conflict(
                "Cannot delete your own account".to_string(),
            ));
        }

        let uid_str = id.to_string();
        let actor_str = actor_id.map(|u| u.to_string());
        let actor_perms_cap = actor_permissions.cloned();
        let privilege_guards = self.user_privilege_guards.clone();
        let lifecycle_hooks = self.iam_lifecycle_hooks.clone();
        let auth_env_proxy = self.auth.env_trusted_proxies_configured();
        self.db
            .write_tx(|tx| {
                let uid_str = uid_str.clone();
                let actor_str = actor_str.clone();
                let actor_perms_cap = actor_perms_cap.clone();
                let privilege_guards = privilege_guards.clone();
                let lifecycle_hooks = lifecycle_hooks.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    // Canonical PG lock order: Admin role -> target/actor users sorted by id.
                    let _ = lock_admin_role_tx(tx).await?;
                    let mut lock_uids = vec![id];
                    if let Some(aid) = actor_id {
                        lock_uids.push(aid);
                    }
                    lock_users_sorted_tx(tx, &lock_uids).await?;

                    let actor =
                        resolve_actor_context_tx(tx, actor_id, actor_perms_cap.as_ref(), false)
                            .await?;
                    if let Some(ref actor_ctx) = actor
                        && !actor_ctx.permissions.contains("system.users")
                    {
                        return Err(CoreError::Forbidden(
                            "Missing required permission 'system.users'".to_string(),
                        ));
                    }

                    let existing = users::Entity::find_by_id(&uid_str)
                        .one(tx)
                        .await?
                        .ok_or_else(|| CoreError::NotFound(format!("User {id} not found")))?;
                    let deleted_username = existing.username.clone();
                    if let Some(ref actor_ctx) = actor {
                        let target_principal = load_principal_conn(tx, &existing).await?;
                        if principal_is_system_admin(&target_principal)
                            && !actor_ctx.is_effective_admin
                        {
                            return Err(CoreError::Forbidden(
                                "Only Admins can delete a system Admin user".to_string(),
                            ));
                        }
                        ensure_perms_subset(
                            &actor_ctx.permissions,
                            &target_principal.permissions,
                            "Cannot delete a user who holds permissions you do not hold",
                        )?;
                        if let Some(ref live_principal) = actor_ctx.principal {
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
                    }
                    ensure_not_last_admin_with_proxy(tx, id, auth_env_proxy).await?;
                    for hook in &lifecycle_hooks {
                        hook.before_user_deleted_tx(tx, id).await?;
                    }
                    let res = users::Entity::delete_by_id(&uid_str).exec(tx).await?;
                    if res.rows_affected == 0 {
                        return Err(CoreError::NotFound(format!("User {id} not found")));
                    }
                    record_audit_tx(
                        tx,
                        actor_str.as_deref(),
                        "iam.user_deleted",
                        None,
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({
                            "target_user_id": uid_str,
                            "username": deleted_username,
                        })),
                    )
                    .await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await?;
        self.auth.sessions().invalidate_user(id).await;
        Ok(())
    }
}
