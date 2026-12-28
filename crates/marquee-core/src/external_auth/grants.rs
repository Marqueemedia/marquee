//! External user provisioning and access-grant management (Plex/Jellyfin bulk import & grants).
//!
//! Owns creating or linking Marquee accounts for discovered external media server users and
//! revoking provider grants. Does *not* own Plex OAuth PIN login (`external_auth::plex`) or
//! server friend discovery (`external_auth::discovery`).
//! Invariants: scopes Jellyfin identities by configured `jellyfin.server_url`; enforces live
//! effective-Admin anti-escalation; checks usable login methods before removing/reassigning an
//! Admin's identity; notifies sidecars via `IdentityLifecycleHook` and logs `reassigned_from`.

use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder, Set,
};
use serde_json::json;

use marquee_db::entities::{roles, sessions, user_identities, user_roles, users};
use marquee_domain::UserId;

use crate::auth::{
    AuditContext, ensure_not_last_admin_with_proxy, load_auth_login_policy_tx, load_principal_conn,
    record_audit_tx, user_has_usable_login_tx,
};
use crate::error::{CoreError, is_unique_violation};
use crate::iam::anti_escalation::{
    ensure_perms_subset, load_roles_effective_permissions_conn, lock_admin_role_tx,
    lock_users_sorted_tx, principal_is_system_admin, resolve_actor_context_tx,
};

use super::identity::{
    allocate_unique_username, build_identity_metadata_json, normalize_and_validate_email,
    validate_subject,
};
use super::{
    ExternalAuthService, ExternalLinkedUserView, GrantExternalUserInput, IdentityMetadata,
    non_empty_trimmed, normalize_provider_issuer,
};

fn normalize_external_provider(raw: &str) -> Result<&'static str, CoreError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "plex" => Ok("plex"),
        "jellyfin" | "emby" => Ok("jellyfin"),
        other => Err(CoreError::validation(
            format!("Unsupported external auth provider '{other}'"),
            Some("provider"),
        )),
    }
}

/// Ensures removing or reassigning an external identity does not lock out the last active usable
/// Admin (filtering out non-login rows such as `mdblist` and honoring `local_auth_enabled`, FED-01).
async fn ensure_not_last_admin_if_sole_identity_tx(
    tx: &DatabaseTransaction,
    user: &users::Model,
    removing_identity_id: i64,
    env_trusted_proxies_configured: bool,
) -> Result<(), CoreError> {
    let policy = load_auth_login_policy_tx(tx, env_trusted_proxies_configured).await?;
    let still_has_login =
        user_has_usable_login_tx(tx, user, &policy, Some(removing_identity_id)).await?;
    if !still_has_login && let Ok(parsed_uid) = user.id.parse::<UserId>() {
        ensure_not_last_admin_with_proxy(tx, parsed_uid, env_trusted_proxies_configured).await?;
    }
    Ok(())
}

impl ExternalAuthService {
    async fn resolve_grant_provider_issuer_tx(
        tx: &DatabaseTransaction,
        config_store: &crate::config_store::ConfigStore,
        provider: &str,
    ) -> Result<String, CoreError> {
        if provider == "jellyfin" {
            let cfg: crate::settings::AuthSettings = config_store
                .get_json_tx(tx, crate::settings::CONFIG_KEY_AUTH)
                .await?
                .unwrap_or_default();
            let norm = normalize_provider_issuer(&cfg.jellyfin.server_url);
            if norm.is_empty() {
                return Err(CoreError::validation(
                    "Configure and save Jellyfin / Emby Server URL in Auth Settings before granting Jellyfin user access",
                    Some("server_url"),
                ));
            }
            Ok(norm)
        } else {
            Ok(String::new())
        }
    }

    pub async fn grant_external_user_access(
        &self,
        raw_provider: &str,
        input: GrantExternalUserInput,
        actor_id: Option<UserId>,
        audit: AuditContext,
    ) -> Result<ExternalLinkedUserView, CoreError> {
        let provider = normalize_external_provider(raw_provider)?;
        let external_id = validate_subject(&input.external_id, "external_id")?;
        let external_username = input.external_username.trim().to_string();
        let external_email =
            normalize_and_validate_email(input.external_email.as_deref(), "external_email")?;
        let mode = input.mode.trim().to_ascii_lowercase();
        let now = Utc::now().fixed_offset();
        let actor_str = actor_id.map(|u| u.to_string());
        let meta_json = build_identity_metadata_json(&external_username, external_email.as_deref());
        let hooks = self.identity_hooks.clone();
        let privilege_guards = self.user_privilege_guards.clone();
        let config_store = self.settings.config_store();

        let env_proxy = self.auth.env_trusted_proxies_configured();
        let (user_id, username, email, role_names, ident_created_at, reassigned_from) = self
            .db
            .write_tx_retry(|tx| {
                let external_id = external_id.clone();
                let external_username = external_username.clone();
                let external_email = external_email.clone();
                let mode = mode.clone();
                let marquee_user_id = input.marquee_user_id.clone();
                let role_opt = input.role.clone();
                let meta_json = meta_json.clone();
                let actor_str = actor_str.clone();
                let hooks = hooks.clone();
                let privilege_guards = privilege_guards.clone();
                let config_store = config_store.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    // Canonical PG lock order: Admin role -> settings(auth) -> single sorted users batch.
                    let _ = lock_admin_role_tx(tx).await?;
                    let _ = crate::iam::anti_escalation::lock_settings_auth_tx(tx).await?;
                    let provider_issuer =
                        Self::resolve_grant_provider_issuer_tx(tx, &config_store, provider).await?;

                    let peek_existing = user_identities::Entity::find()
                        .filter(user_identities::Column::Provider.eq(provider))
                        .filter(user_identities::Column::ProviderIssuer.eq(&provider_issuer))
                        .filter(user_identities::Column::ProviderSubject.eq(&external_id))
                        .one(tx)
                        .await?;
                    let mut lock_uids: Vec<UserId> = Vec::with_capacity(3);
                    if let Some(aid) = actor_id {
                        lock_uids.push(aid);
                    }
                    if mode == "link"
                        && let Some(uid_str) = non_empty_trimmed(marquee_user_id.as_deref())
                        && let Ok(uid) = uid_str.parse::<UserId>()
                    {
                        lock_uids.push(uid);
                    }
                    if let Some(ref ex) = peek_existing
                        && let Ok(prev_uid) = ex.user_id.parse::<UserId>()
                    {
                        lock_uids.push(prev_uid);
                    }
                    if !lock_uids.is_empty() {
                        lock_users_sorted_tx(tx, &lock_uids).await?;
                    }

                    let actor = resolve_actor_context_tx(tx, actor_id, None, false).await?;
                    if let Some(ref actor_ctx) = actor
                        && (!actor_ctx.permissions.contains("system.settings")
                            || !actor_ctx.permissions.contains("system.users"))
                    {
                        return Err(CoreError::Forbidden(
                            "Granting external user access requires 'system.settings' and 'system.users'"
                                .into(),
                        ));
                    }

                    let existing_ident = user_identities::Entity::find()
                        .filter(user_identities::Column::Provider.eq(provider))
                        .filter(user_identities::Column::ProviderIssuer.eq(&provider_issuer))
                        .filter(user_identities::Column::ProviderSubject.eq(&external_id))
                        .one(tx)
                        .await?;
                    if existing_ident.as_ref().map(|e| (e.id, e.user_id.as_str()))
                        != peek_existing.as_ref().map(|e| (e.id, e.user_id.as_str()))
                    {
                        return Err(CoreError::Conflict(
                            "External identity changed concurrently; please retry".into(),
                        ));
                    }

                    let target_user = if mode == "link" {
                        let uid = non_empty_trimmed(marquee_user_id.as_deref()).ok_or_else(|| {
                            CoreError::validation(
                                "marquee_user_id is required when mode is 'link'",
                                Some("marquee_user_id"),
                            )
                        })?;
                        let user = users::Entity::find_by_id(uid)
                            .one(tx)
                            .await?
                            .ok_or_else(|| CoreError::NotFound(format!("User {uid} not found")))?;
                        if user.disabled {
                            return Err(CoreError::validation(
                                "Cannot link an external identity to a disabled user",
                                Some("marquee_user_id"),
                            ));
                        }
                        if let Some(ref actor_ctx) = actor {
                            let target_principal = load_principal_conn(tx, &user).await?;
                            if principal_is_system_admin(&target_principal)
                                && !actor_ctx.is_effective_admin
                            {
                                return Err(CoreError::Forbidden(
                                    "Only Admins can link an external identity to a system Admin user"
                                        .into(),
                                ));
                            }
                            ensure_perms_subset(
                                &actor_ctx.permissions,
                                &target_principal.permissions,
                                "Cannot link an external identity to a user with permissions you do not hold",
                            )?;
                            if !actor_ctx.is_effective_admin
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
                        user
                    } else if mode == "create" {
                        if existing_ident.is_some() {
                            return Err(CoreError::Conflict(format!(
                                "External {provider} identity '{external_id}' is already linked; revoke it or use mode 'link' to reassign"
                            )));
                        }
                        let role_name = non_empty_trimmed(role_opt.as_deref()).unwrap_or("Viewer");
                        let role_row = roles::Entity::find()
                            .filter(roles::Column::Name.eq(role_name))
                            .one(tx)
                            .await?
                            .ok_or_else(|| {
                                CoreError::validation(
                                    format!("Role '{role_name}' does not exist"),
                                    Some("role"),
                                )
                            })?;
                        if let Some(ref actor_ctx) = actor {
                            if role_row.is_system && !actor_ctx.is_effective_admin {
                                return Err(CoreError::Forbidden(
                                    "Only Admins can create an external user with a system role"
                                        .into(),
                                ));
                            }
                            let role_perms =
                                load_roles_effective_permissions_conn(tx, &[role_row.id]).await?;
                            ensure_perms_subset(
                                &actor_ctx.permissions,
                                &role_perms,
                                "Cannot create an external user with a role holding permissions you do not hold",
                            )?;
                            if !actor_ctx.is_effective_admin
                                && let Some(ref live_principal) = actor_ctx.principal
                            {
                                for guard in &privilege_guards {
                                    guard
                                        .ensure_actor_can_assign_roles_tx(
                                            tx,
                                            live_principal,
                                            &[role_row.id],
                                        )
                                        .await?;
                                }
                            }
                        }

                        let candidate =
                            allocate_unique_username(tx, &external_username, provider).await?;
                        let new_uid = UserId::new_v7().to_string();
                        let created = users::ActiveModel {
                            id: Set(new_uid),
                            username: Set(candidate),
                            email: Set(external_email.clone()),
                            password_hash: Set(None),
                            disabled: Set(false),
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

                        user_roles::ActiveModel {
                            user_id: Set(created.id.clone()),
                            role_id: Set(role_row.id),
                            source: Set("manual".to_string()),
                        }
                        .insert(tx)
                        .await?;

                        created
                    } else {
                        return Err(CoreError::validation(
                            "mode must be 'link' or 'create'",
                            Some("mode"),
                        ));
                    };

                    let mut reassigned_from: Option<String> = None;
                    let ident_created_at = if let Some(existing_ident) = existing_ident {
                        let is_reassignment = existing_ident.user_id != target_user.id;
                        if is_reassignment {
                            if let Some(prev_user) =
                                users::Entity::find_by_id(&existing_ident.user_id)
                                    .one(tx)
                                    .await?
                            {
                                if let Some(ref actor_ctx) = actor {
                                    let prev_principal =
                                        load_principal_conn(tx, &prev_user).await?;
                                    if principal_is_system_admin(&prev_principal)
                                        && !actor_ctx.is_effective_admin
                                    {
                                        return Err(CoreError::Forbidden(
                                            "Only Admins can reassign an external identity from a system Admin user"
                                                .into(),
                                        ));
                                    }
                                    ensure_perms_subset(
                                        &actor_ctx.permissions,
                                        &prev_principal.permissions,
                                        "Cannot reassign an external identity from a user with permissions you do not hold",
                                    )?;
                                    if !actor_ctx.is_effective_admin
                                        && let Some(ref live_principal) = actor_ctx.principal
                                    {
                                        for guard in &privilege_guards {
                                            guard
                                                .ensure_actor_can_manage_target_user_tx(
                                                    tx,
                                                    live_principal,
                                                    &prev_principal,
                                                )
                                                .await?;
                                        }
                                    }
                                }
                                if actor_id.is_some_and(|aid| aid.to_string() == prev_user.id) {
                                    let policy = load_auth_login_policy_tx(tx, env_proxy).await?;
                                    if !user_has_usable_login_tx(
                                        tx,
                                        &prev_user,
                                        &policy,
                                        Some(existing_ident.id),
                                    )
                                    .await?
                                    {
                                        return Err(CoreError::Conflict(
                                            "Cannot reassign your only usable login method".into(),
                                        ));
                                    }
                                }
                                ensure_not_last_admin_if_sole_identity_tx(
                                    tx,
                                    &prev_user,
                                    existing_ident.id,
                                    env_proxy,
                                )
                                .await?;
                            }
                            sessions::Entity::delete_many()
                                .filter(sessions::Column::UserId.eq(&existing_ident.user_id))
                                .exec(tx)
                                .await?;
                            if let (Ok(from_uid), Ok(to_uid)) = (
                                existing_ident.user_id.parse::<UserId>(),
                                target_user.id.parse::<UserId>(),
                            ) {
                                for hook in &hooks {
                                    hook.on_identity_reassigned_tx(tx, from_uid, to_uid, provider)
                                        .await?;
                                }
                            }
                            reassigned_from = Some(existing_ident.user_id.clone());
                        }
                        let orig_created_at = existing_ident.created_at;
                        let mut merged_meta =
                            IdentityMetadata::from_json(existing_ident.metadata_json.as_deref());
                        if let Some(u) = non_empty_trimmed(Some(&external_username)) {
                            merged_meta.username = Some(u.to_string());
                        }
                        if let Some(em) = external_email
                            .as_deref()
                            .and_then(|s| non_empty_trimmed(Some(s)))
                        {
                            merged_meta.email = Some(em.to_string());
                        }
                        if is_reassignment {
                            merged_meta.token_stale = false;
                        }
                        let mut active: user_identities::ActiveModel = existing_ident.into();
                        active.user_id = Set(target_user.id.clone());
                        active.metadata_json = Set(Some(merged_meta.to_json_string()));
                        // Clear stored OAuth token when reassigning an identity to a different user
                        // so the new user never inherits the previous user's encrypted token.
                        if is_reassignment {
                            active.access_token_enc = Set(None);
                            active.token_updated_at = Set(None);
                        }
                        active.updated_at = Set(now);
                        active.update(tx).await.map_err(|e| {
                            if is_unique_violation(&e) {
                                CoreError::Conflict(format!(
                                    "Target user already has a linked {provider} identity"
                                ))
                            } else {
                                CoreError::from(e)
                            }
                        })?;
                        orig_created_at
                    } else {
                        user_identities::ActiveModel {
                            user_id: Set(target_user.id.clone()),
                            provider: Set(provider.to_string()),
                            provider_issuer: Set(provider_issuer.clone()),
                            provider_subject: Set(external_id.clone()),
                            metadata_json: Set(meta_json),
                            created_at: Set(now),
                            updated_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await
                        .map_err(|e| {
                            if is_unique_violation(&e) {
                                CoreError::Conflict(format!(
                                    "Target user already has a linked {provider} identity"
                                ))
                            } else {
                                CoreError::from(e)
                            }
                        })?;
                        now
                    };

                    let ur_rows = user_roles::Entity::find()
                        .filter(user_roles::Column::UserId.eq(&target_user.id))
                        .all(tx)
                        .await?;
                    let role_ids: Vec<i64> = ur_rows.into_iter().map(|ur| ur.role_id).collect();
                    let role_names: Vec<String> = if role_ids.is_empty() {
                        Vec::new()
                    } else {
                        roles::Entity::find()
                            .filter(roles::Column::Id.is_in(role_ids))
                            .order_by_asc(roles::Column::Name)
                            .all(tx)
                            .await?
                            .into_iter()
                            .map(|r| r.name)
                            .collect()
                    };

                    record_audit_tx(
                        tx,
                        actor_str.as_deref(),
                        &format!("auth.{provider}_access_granted"),
                        Some(provider),
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({
                            "provider": provider,
                            "external_id": external_id,
                            "mode": mode,
                            "target_user_id": target_user.id,
                            "reassigned_from": reassigned_from,
                        })),
                    )
                    .await?;

                    Ok::<_, CoreError>((
                        target_user.id,
                        target_user.username,
                        target_user.email,
                        role_names,
                        ident_created_at,
                        reassigned_from,
                    ))
                })
            })
            .await?;

        if let Some(prev_uid_str) = reassigned_from
            && let Ok(prev_uid) = prev_uid_str.parse::<UserId>()
        {
            self.auth.sessions().invalidate_user(prev_uid).await;
            for hook in &self.identity_hooks {
                hook.after_identity_changed(&[prev_uid], provider).await;
            }
        }

        Ok(ExternalLinkedUserView {
            provider: provider.to_string(),
            external_id,
            external_username: non_empty_trimmed(Some(&external_username)).map(str::to_string),
            external_email,
            user_id,
            username,
            email,
            roles: role_names,
            created_at: ident_created_at.to_rfc3339(),
        })
    }

    pub async fn revoke_external_user_access(
        &self,
        raw_provider: &str,
        external_id: &str,
        actor_id: Option<UserId>,
        audit: AuditContext,
    ) -> Result<(), CoreError> {
        let provider = normalize_external_provider(raw_provider)?;
        let subject = validate_subject(external_id, "external_id")?;
        let actor_str = actor_id.map(|u| u.to_string());
        let hooks = self.identity_hooks.clone();
        let privilege_guards = self.user_privilege_guards.clone();
        let config_store = self.settings.config_store();
        let env_proxy = self.auth.env_trusted_proxies_configured();
        let revoked_uid = self
            .db
            .write_tx_retry(|tx| {
                let subject = subject.clone();
                let actor_str = actor_str.clone();
                let hooks = hooks.clone();
                let privilege_guards = privilege_guards.clone();
                let config_store = config_store.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    // Canonical PG lock order: Admin role -> settings(auth) -> single sorted users batch.
                    let _ = lock_admin_role_tx(tx).await?;
                    let _ = crate::iam::anti_escalation::lock_settings_auth_tx(tx).await?;
                    let provider_issuer =
                        Self::resolve_grant_provider_issuer_tx(tx, &config_store, provider).await?;

                    let peek_existing = user_identities::Entity::find()
                        .filter(user_identities::Column::Provider.eq(provider))
                        .filter(user_identities::Column::ProviderIssuer.eq(&provider_issuer))
                        .filter(user_identities::Column::ProviderSubject.eq(&subject))
                        .one(tx)
                        .await?;
                    let mut lock_uids: Vec<UserId> = Vec::with_capacity(2);
                    if let Some(aid) = actor_id {
                        lock_uids.push(aid);
                    }
                    if let Some(ref ex) = peek_existing
                        && let Ok(uid) = ex.user_id.parse::<UserId>()
                    {
                        lock_uids.push(uid);
                    }
                    if !lock_uids.is_empty() {
                        lock_users_sorted_tx(tx, &lock_uids).await?;
                    }

                    let actor = resolve_actor_context_tx(tx, actor_id, None, false).await?;
                    if let Some(ref actor_ctx) = actor
                        && (!actor_ctx.permissions.contains("system.settings")
                            || !actor_ctx.permissions.contains("system.users"))
                    {
                        return Err(CoreError::Forbidden(
                            "Revoking external user access requires 'system.settings' and 'system.users'"
                                .into(),
                        ));
                    }
                    let Some(existing) = user_identities::Entity::find()
                        .filter(user_identities::Column::Provider.eq(provider))
                        .filter(user_identities::Column::ProviderIssuer.eq(&provider_issuer))
                        .filter(user_identities::Column::ProviderSubject.eq(&subject))
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Granted {provider} identity '{subject}' not found"
                        )));
                    };
                    if Some((existing.id, existing.user_id.as_str()))
                        != peek_existing.as_ref().map(|e| (e.id, e.user_id.as_str()))
                    {
                        return Err(CoreError::Conflict(
                            "External identity changed concurrently; please retry".into(),
                        ));
                    }
                    let uid = existing.user_id.clone();
                    if let Some(target_user) = users::Entity::find_by_id(&uid).one(tx).await? {
                        if let Some(ref actor_ctx) = actor {
                            let target_principal = load_principal_conn(tx, &target_user).await?;
                            if principal_is_system_admin(&target_principal)
                                && !actor_ctx.is_effective_admin
                            {
                                return Err(CoreError::Forbidden(
                                    "Only Admins can revoke an external identity for a system Admin user"
                                        .into(),
                                ));
                            }
                            ensure_perms_subset(
                                &actor_ctx.permissions,
                                &target_principal.permissions,
                                "Cannot revoke an external identity for a user with permissions you do not hold",
                            )?;
                            if !actor_ctx.is_effective_admin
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
                        if actor_id.is_some_and(|aid| aid.to_string() == target_user.id) {
                            let policy = load_auth_login_policy_tx(tx, env_proxy).await?;
                            if !user_has_usable_login_tx(
                                tx,
                                &target_user,
                                &policy,
                                Some(existing.id),
                            )
                            .await?
                            {
                                return Err(CoreError::Conflict(
                                    "Cannot revoke your only usable login method".into(),
                                ));
                            }
                        }
                        ensure_not_last_admin_if_sole_identity_tx(
                            tx,
                            &target_user,
                            existing.id,
                            env_proxy,
                        )
                        .await?;
                    }
                    user_identities::Entity::delete_by_id(existing.id)
                        .exec(tx)
                        .await?;
                    sessions::Entity::delete_many()
                        .filter(sessions::Column::UserId.eq(&uid))
                        .exec(tx)
                        .await?;
                    if let Ok(parsed_uid) = uid.parse::<UserId>() {
                        for hook in &hooks {
                            hook.on_identity_unlinked_tx(tx, parsed_uid, provider)
                                .await?;
                        }
                    }
                    record_audit_tx(
                        tx,
                        actor_str.as_deref(),
                        &format!("auth.{provider}_access_revoked"),
                        Some(provider),
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({
                            "provider": provider,
                            "external_id": subject,
                            "target_user_id": uid,
                        })),
                    )
                    .await?;
                    Ok::<String, CoreError>(uid)
                })
            })
            .await?;

        if let Ok(parsed_uid) = revoked_uid.parse::<UserId>() {
            self.auth.sessions().invalidate_user(parsed_uid).await;
            for hook in &self.identity_hooks {
                hook.after_identity_changed(&[parsed_uid], provider).await;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_external_provider_maps_emby_to_jellyfin() {
        assert_eq!(normalize_external_provider("plex").unwrap(), "plex");
        assert_eq!(normalize_external_provider("  PLEX ").unwrap(), "plex");
        assert_eq!(normalize_external_provider("jellyfin").unwrap(), "jellyfin");
        assert_eq!(normalize_external_provider("Emby").unwrap(), "jellyfin");
        assert!(normalize_external_provider("oidc").is_err());
        assert!(normalize_external_provider("").is_err());
    }
}
