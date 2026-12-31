//! Admin session inspection/revocation and login-identity unlinking.
//!
//! Owns `list_user_sessions`, `list_user_sessions_for_actor`, `revoke_session*`,
//! `revoke_other_sessions`, and `revoke_user_identity*`.
//! Does *not* own audit log querying or cleanup jobs (`iam/audit_jobs.rs`), interactive cookie
//! issuance (`auth/sessions.rs`), or external IdP login flows (`external_auth/`).
//! Invariants: admin cross-user session/identity revocations enforce live-DB anti-escalation;
//! identity unlinking enforces usable last-Admin & self-lockout protection, post-pruning
//! `UserPrivilegeGuard`, and invokes `IdentityLifecycleHook` and `IamLifecycleHook` inside `tx`.

use std::collections::BTreeSet;

use chrono::Utc;
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect};
use serde_json::json;

use marquee_db::entities::{sessions, user_identities, user_roles, users};
use marquee_domain::{
    SessionId, UserId, UserIdentityId, permissions::is_login_identity_provider,
};

use crate::auth::{
    AuditContext, ensure_not_last_admin_with_proxy, load_auth_login_policy_tx, load_principal_conn,
    record_audit_tx, user_has_usable_login_tx,
};
use crate::error::CoreError;

use super::anti_escalation::{
    ensure_perms_subset, lock_admin_role_tx, lock_users_sorted_tx, principal_is_system_admin,
    resolve_actor_context_tx,
};
use super::{IamService, SessionView};

impl IamService {
    pub async fn session_id_for_token(
        &self,
        raw_token: &str,
    ) -> Result<Option<SessionId>, CoreError> {
        if raw_token.trim().is_empty() {
            return Ok(None);
        }
        let token_hash = crate::crypto::sha256_hex(raw_token);
        self.session_id_for_token_hash(&token_hash).await
    }

    pub async fn session_id_for_token_hash(
        &self,
        token_hash: &str,
    ) -> Result<Option<SessionId>, CoreError> {
        if token_hash.trim().is_empty() {
            return Ok(None);
        }
        let row = sessions::Entity::find()
            .filter(sessions::Column::TokenHash.eq(token_hash))
            .one(self.db.read().conn())
            .await?;
        let Some(s) = row else {
            return Ok(None);
        };
        let sid: SessionId = s.id.parse().map_err(|e| {
            CoreError::Internal(anyhow::anyhow!("Invalid session UUID '{}': {e}", s.id))
        })?;
        Ok(Some(sid))
    }

    /// Lists active sessions for `target_user_id`, enforcing cross-user anti-escalation against
    /// `actor` (allow self; otherwise require `system.users`, block inspecting system Admins for
    /// non-Admins, and require `actor.permissions >= target.permissions`).
    pub async fn list_user_sessions_for_actor(
        &self,
        target_user_id: UserId,
        actor: &crate::auth::AuthPrincipal,
    ) -> Result<Vec<SessionView>, CoreError> {
        let conn = self.db.read().conn();
        if actor.user_id != target_user_id {
            if !actor.has_permission("system.users") {
                return Err(CoreError::Forbidden(
                    "Missing required permission 'system.users'".to_string(),
                ));
            }
            let target_user = users::Entity::find_by_id(target_user_id.to_string())
                .one(conn)
                .await?
                .ok_or_else(|| CoreError::NotFound(format!("User {target_user_id} not found")))?;
            let target_principal = load_principal_conn(conn, &target_user).await?;
            let actor_is_admin = actor.is_effective_admin();
            if principal_is_system_admin(&target_principal) && !actor_is_admin {
                return Err(CoreError::Forbidden(
                    "Only Admins can inspect sessions for a system Admin user".into(),
                ));
            }
            ensure_perms_subset(
                &actor.permissions,
                &target_principal.permissions,
                "Cannot inspect sessions for a user who holds permissions you do not hold",
            )?;
        } else {
            let exists = users::Entity::find_by_id(target_user_id.to_string())
                .one(conn)
                .await?
                .is_some();
            if !exists {
                return Err(CoreError::NotFound(format!("User {target_user_id} not found")));
            }
        }
        self.list_user_sessions(target_user_id).await
    }

    pub async fn list_user_sessions(&self, user_id: UserId) -> Result<Vec<SessionView>, CoreError> {
        let now = Utc::now().fixed_offset();
        let rows = sessions::Entity::find()
            .filter(sessions::Column::UserId.eq(user_id.to_string()))
            .filter(
                sea_orm::Condition::any()
                    .add(sessions::Column::ExpiresAt.gt(now))
                    .add(sessions::Column::RefreshExpiresAt.gt(now)),
            )
            .order_by_desc(sessions::Column::CreatedAt)
            .all(self.db.read().conn())
            .await?;
        let mut out = Vec::with_capacity(rows.len());
        for s in rows {
            let sid: SessionId = s.id.parse().map_err(|e| {
                CoreError::Internal(anyhow::anyhow!("Invalid session UUID '{}': {e}", s.id))
            })?;
            let uid: UserId = s.user_id.parse().map_err(|e| {
                CoreError::Internal(anyhow::anyhow!("Invalid user UUID '{}': {e}", s.user_id))
            })?;
            out.push(SessionView {
                id: sid,
                user_id: uid,
                ip_address: s.ip_address,
                user_agent: s.user_agent,
                auth_provider: s.auth_provider,
                client_kind: s.client_kind,
                device_name: s.device_name,
                device_model: s.device_model,
                app_version: s.app_version,
                last_seen_at: s.last_seen_at.map(|d| d.with_timezone(&Utc)),
                expires_at: s.expires_at.with_timezone(&Utc),
                refresh_expires_at: s.refresh_expires_at.map(|d| d.with_timezone(&Utc)),
                created_at: s.created_at.with_timezone(&Utc),
            });
        }
        Ok(out)
    }

    pub async fn revoke_session(
        &self,
        session_id: SessionId,
        expected_user_id: Option<UserId>,
        actor_id: Option<UserId>,
        audit: AuditContext,
    ) -> Result<(), CoreError> {
        self.revoke_session_with_actor_permissions(
            session_id,
            expected_user_id,
            actor_id,
            None,
            audit,
        )
        .await
    }

    /// Revokes a session. When revoking another user's session (`expected_user_id` is `None` and
    /// `actor_id != Some(target_user_id)`), enforces live-DB anti-escalation (IAM-12).
    pub async fn revoke_session_with_actor_permissions(
        &self,
        session_id: SessionId,
        expected_user_id: Option<UserId>,
        actor_id: Option<UserId>,
        actor_permissions: Option<&BTreeSet<String>>,
        audit: AuditContext,
    ) -> Result<(), CoreError> {
        self.revoke_session_with_actor_context(
            session_id,
            expected_user_id,
            actor_id,
            actor_permissions,
            false,
            audit,
        )
        .await
    }

    pub async fn revoke_session_with_actor_context(
        &self,
        session_id: SessionId,
        expected_user_id: Option<UserId>,
        actor_id: Option<UserId>,
        actor_permissions: Option<&BTreeSet<String>>,
        actor_is_scoped_key: bool,
        audit: AuditContext,
    ) -> Result<(), CoreError> {
        let sid_str = session_id.to_string();
        let actor_str = actor_id.map(|u| u.to_string());
        let actor_perms_cap = actor_permissions.cloned();
        let privilege_guards = self.user_privilege_guards.clone();
        let token_hash = self
            .db
            .write_tx_retry(|tx| {
                let sid_str = sid_str.clone();
                let actor_str = actor_str.clone();
                let actor_perms_cap = actor_perms_cap.clone();
                let privilege_guards = privilege_guards.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    // Canonical PG lock order: Admin role -> users sorted (target + actor).
                    let _ = lock_admin_role_tx(tx).await?;
                    let peek_uid = sessions::Entity::find_by_id(&sid_str)
                        .select_only()
                        .column(sessions::Column::UserId)
                        .into_tuple::<String>()
                        .one(tx)
                        .await?;

                    // Lock relevant users before reloading actor/target to avoid PG TOCTOU.
                    let mut lock_uids = Vec::with_capacity(2);
                    if let Some(ref puid) = peek_uid
                        && let Ok(parsed) = puid.parse::<UserId>()
                    {
                        lock_uids.push(parsed);
                    }
                    if let Some(aid) = actor_id {
                        lock_uids.push(aid);
                    }
                    if !lock_uids.is_empty() {
                        lock_users_sorted_tx(tx, &lock_uids).await?;
                    }

                    // Authorize callers without `expected_user_id` before leaking session 404s.
                    if expected_user_id.is_none()
                        && let Some(actor) = resolve_actor_context_tx(
                            tx,
                            actor_id,
                            actor_perms_cap.as_ref(),
                            actor_is_scoped_key,
                        )
                        .await?
                        && !actor.permissions.contains("system.users")
                    {
                        return Err(CoreError::Forbidden(
                            "Missing required permission 'system.users'".to_string(),
                        ));
                    }

                    let row = sessions::Entity::find_by_id(&sid_str)
                        .one(tx)
                        .await?
                        .ok_or_else(|| {
                            CoreError::NotFound(format!("Session {session_id} not found"))
                        })?;
                    if let Some(uid) = expected_user_id
                        && row.user_id != uid.to_string()
                    {
                        return Err(CoreError::Forbidden(
                            "Cannot revoke another user's session".into(),
                        ));
                    }
                    let target_uid = row.user_id.clone();

                    // Anti-escalation when revoking a session belonging to a different user (IAM-12).
                    if actor_str.as_deref() != Some(target_uid.as_str())
                        && let Some(actor) = resolve_actor_context_tx(
                            tx,
                            actor_id,
                            actor_perms_cap.as_ref(),
                            actor_is_scoped_key,
                        )
                        .await?
                    {
                        if !actor.permissions.contains("system.users") {
                            return Err(CoreError::Forbidden(
                                "Missing required permission 'system.users'".to_string(),
                            ));
                        }
                        if let Some(target_user) = users::Entity::find_by_id(&target_uid)
                            .one(tx)
                            .await?
                        {
                            let target_principal = load_principal_conn(tx, &target_user).await?;
                            if principal_is_system_admin(&target_principal)
                                && !actor.is_effective_admin
                            {
                                return Err(CoreError::Forbidden(
                                    "Only Admins can revoke sessions for a system Admin user"
                                        .into(),
                                ));
                            }
                            ensure_perms_subset(
                                &actor.permissions,
                                &target_principal.permissions,
                                "Cannot revoke a session for a user who holds permissions you do not hold",
                            )?;
                            if !actor.is_effective_admin
                                && let Some(ref live_principal) = actor.principal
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
                    }

                    let hash = row.token_hash.clone();
                    sessions::Entity::delete_by_id(&sid_str).exec(tx).await?;
                    record_audit_tx(
                        tx,
                        actor_str.as_deref(),
                        "auth.session_revoked",
                        row.auth_provider.as_deref(),
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({ "session_id": sid_str, "target_user_id": target_uid })),
                    )
                    .await?;
                    Ok::<String, CoreError>(hash)
                })
            })
            .await?;
        self.auth.sessions().invalidate(&token_hash).await;
        Ok(())
    }

    pub async fn revoke_other_sessions(
        &self,
        user_id: UserId,
        keep_session_id: Option<SessionId>,
        audit: AuditContext,
    ) -> Result<u64, CoreError> {
        let uid_str = user_id.to_string();
        let keep_str = keep_session_id.map(|s| s.to_string());
        let (hashes, revoked_count) = self
            .db
            .write_tx_retry(|tx| {
                let uid_str = uid_str.clone();
                let keep_str = keep_str.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    // Canonical PG lock order: lock `users(user_id)` FOR UPDATE BEFORE reading or
                    // deleting `sessions` so concurrent logins cannot slip into `SessionStore`
                    // un-invalidated and `fk_audit_logs_user` cannot deadlock (`40P01`).
                    lock_users_sorted_tx(tx, &[user_id]).await?;
                    let keep_hash = if let Some(ref k) = keep_str {
                        sessions::Entity::find_by_id(k)
                            .filter(sessions::Column::UserId.eq(&uid_str))
                            .select_only()
                            .column(sessions::Column::TokenHash)
                            .into_tuple::<String>()
                            .one(tx)
                            .await?
                    } else {
                        None
                    };

                    let mut select_q = sessions::Entity::find()
                        .select_only()
                        .column(sessions::Column::TokenHash)
                        .filter(sessions::Column::UserId.eq(&uid_str));
                    let mut delete_q =
                        sessions::Entity::delete_many().filter(sessions::Column::UserId.eq(&uid_str));

                    if let Some(ref kh) = keep_hash {
                        select_q = select_q.filter(sessions::Column::TokenHash.ne(kh));
                        delete_q = delete_q.filter(sessions::Column::TokenHash.ne(kh));
                    } else if let Some(ref k) = keep_str {
                        select_q = select_q.filter(sessions::Column::Id.ne(k));
                        delete_q = delete_q.filter(sessions::Column::Id.ne(k));
                    }

                    let hashes: Vec<String> = select_q.into_tuple::<String>().all(tx).await?;
                    let res = delete_q.exec(tx).await?;
                    let revoked_count = res.rows_affected;
                    record_audit_tx(
                        tx,
                        Some(&uid_str),
                        "auth.sessions_revoked_others",
                        None,
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({ "revoked_count": revoked_count })),
                    )
                    .await?;
                    Ok::<(Vec<String>, u64), CoreError>((hashes, revoked_count))
                })
            })
            .await?;
        self.auth.sessions().invalidate_batch(&hashes, &[]).await;
        Ok(revoked_count)
    }

    /// Admin-facing revocation of any linked login identity (`oidc`, `plex`, `jellyfin`,
    /// `forward_auth`) for a user, enforcing anti-escalation, usable last-Admin & self-lockout
    /// protection, session revocation, and `IdentityLifecycleHook` cleanup (FED-07).
    pub async fn revoke_user_identity_with_actor_permissions(
        &self,
        target_user_id: UserId,
        identity_id: UserIdentityId,
        actor_id: Option<UserId>,
        actor_permissions: Option<&BTreeSet<String>>,
        audit: AuditContext,
    ) -> Result<(), CoreError> {
        self.revoke_user_identity_with_actor_context(
            target_user_id,
            identity_id,
            actor_id,
            actor_permissions,
            false,
            audit,
        )
        .await
    }

    pub async fn revoke_user_identity_with_actor_context(
        &self,
        target_user_id: UserId,
        identity_id: UserIdentityId,
        actor_id: Option<UserId>,
        actor_permissions: Option<&BTreeSet<String>>,
        actor_is_scoped_key: bool,
        audit: AuditContext,
    ) -> Result<(), CoreError> {
        let uid_str = target_user_id.to_string();
        let actor_str = actor_id.map(|u| u.to_string());
        let actor_perms_cap = actor_permissions.cloned();
        let hooks = self.identity_hooks.clone();
        let iam_hooks = self.iam_lifecycle_hooks.clone();
        let privilege_guards = self.user_privilege_guards.clone();
        let env_proxy = self.auth.env_trusted_proxies_configured();

        let provider = self
            .db
            .write_tx_retry(|tx| {
                let uid_str = uid_str.clone();
                let actor_str = actor_str.clone();
                let actor_perms_cap = actor_perms_cap.clone();
                let hooks = hooks.clone();
                let iam_hooks = iam_hooks.clone();
                let privilege_guards = privilege_guards.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    // Canonical PG lock order: Admin role -> target/actor users sorted by id.
                    let admin_role = lock_admin_role_tx(tx).await?;
                    let mut lock_uids = vec![target_user_id];
                    if let Some(aid) = actor_id {
                        lock_uids.push(aid);
                    }
                    lock_users_sorted_tx(tx, &lock_uids).await?;

                    // Authorize acting user BEFORE target existence lookup to avoid leaking 404s.
                    let actor = resolve_actor_context_tx(
                        tx,
                        actor_id,
                        actor_perms_cap.as_ref(),
                        actor_is_scoped_key,
                    )
                    .await?;
                    if let Some(ref actor_ctx) = actor
                        && !actor_ctx.permissions.contains("system.users")
                    {
                        return Err(CoreError::Forbidden(
                            "Missing required permission 'system.users'".to_string(),
                        ));
                    }

                    let target_user = users::Entity::find_by_id(&uid_str)
                        .one(tx)
                        .await?
                        .ok_or_else(|| {
                            CoreError::NotFound(format!("User {target_user_id} not found"))
                        })?;

                    if let Some(ref actor_ctx) = actor {
                        let target_principal = load_principal_conn(tx, &target_user).await?;
                        if principal_is_system_admin(&target_principal)
                            && !actor_ctx.is_effective_admin
                        {
                            return Err(CoreError::Forbidden(
                                "Only Admins can revoke identities for a system Admin user".into(),
                            ));
                        }
                        ensure_perms_subset(
                            &actor_ctx.permissions,
                            &target_principal.permissions,
                            "Cannot revoke an identity for a user who holds permissions you do not hold",
                        )?;
                        if actor_id != Some(target_user_id)
                            && !actor_ctx.is_effective_admin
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

                    let ident = user_identities::Entity::find()
                        .filter(user_identities::Column::Id.eq(identity_id.as_i64()))
                        .filter(user_identities::Column::UserId.eq(&uid_str))
                        .one(tx)
                        .await?
                        .ok_or_else(|| {
                            CoreError::NotFound(format!(
                                "Identity {} not found for user {target_user_id}",
                                identity_id.as_i64()
                            ))
                        })?;

                    if !is_login_identity_provider(&ident.provider) {
                        return Err(CoreError::NotFound(format!(
                            "Login identity {} not found for user {target_user_id}",
                            identity_id.as_i64()
                        )));
                    }

                    let policy = load_auth_login_policy_tx(tx, env_proxy).await?;
                    let has_remaining_login =
                        user_has_usable_login_tx(tx, &target_user, &policy, Some(ident.id)).await?;
                    if !has_remaining_login {
                        if actor_id == Some(target_user_id) {
                            return Err(CoreError::Conflict(
                                "Cannot unlink your only usable login method".to_string(),
                            ));
                        }
                        ensure_not_last_admin_with_proxy(tx, target_user_id, env_proxy).await?;
                    }

                    let provider = ident.provider.clone();
                    let subject = ident.provider_subject.clone();
                    user_identities::Entity::delete_by_id(ident.id)
                        .exec(tx)
                        .await?;

                    // Prune orphaned IdP-synced roles when the user has no remaining identity
                    // for this provider (protecting last Admin even if another login remains).
                    let remaining_for_provider = user_identities::Entity::find()
                        .filter(user_identities::Column::UserId.eq(&uid_str))
                        .filter(user_identities::Column::Provider.eq(&provider))
                        .count(tx)
                        .await?;
                    let mut pruned_role_ids: Vec<i64> = Vec::new();
                    if remaining_for_provider == 0 {
                        let all_user_roles = user_roles::Entity::find()
                            .filter(user_roles::Column::UserId.eq(&uid_str))
                            .all(tx)
                            .await?;
                        let orphaned: Vec<i64> = all_user_roles
                            .iter()
                            .filter(|ur| ur.source == provider)
                            .map(|ur| ur.role_id)
                            .collect();
                        if !orphaned.is_empty() {
                            if let Some(ref ar) = admin_role
                                && orphaned.contains(&ar.id)
                                && !all_user_roles
                                    .iter()
                                    .any(|ur| ur.role_id == ar.id && ur.source != provider)
                            {
                                ensure_not_last_admin_with_proxy(tx, target_user_id, env_proxy)
                                    .await?;
                            }
                            if let Some(ref actor_ctx) = actor
                                && !actor_ctx.is_effective_admin
                                && actor_id == Some(target_user_id)
                            {
                                return Err(CoreError::Forbidden(
                                    "Non-Admins cannot unlink an identity that removes synced roles from their own account".into(),
                                ));
                            }
                            user_roles::Entity::delete_many()
                                .filter(user_roles::Column::UserId.eq(&uid_str))
                                .filter(user_roles::Column::Source.eq(&provider))
                                .exec(tx)
                                .await?;
                            pruned_role_ids = orphaned;

                            // Re-verify post-pruning `UserPrivilegeGuard` (prevents removing a
                            // restrictive IdP role to escalate effective quotas to higher defaults).
                            if let Some(ref actor_ctx) = actor
                                && !actor_ctx.is_effective_admin
                                && let Some(ref live_principal) = actor_ctx.principal
                            {
                                let post_target_principal =
                                    load_principal_conn(tx, &target_user).await?;
                                for guard in &privilege_guards {
                                    guard
                                        .ensure_actor_can_manage_target_user_tx(
                                            tx,
                                            live_principal,
                                            &post_target_principal,
                                        )
                                        .await?;
                                }
                            }
                            for hook in &iam_hooks {
                                hook.after_user_updated_tx(
                                    tx,
                                    target_user_id,
                                    target_user.disabled,
                                )
                                .await?;
                            }
                        }
                    }

                    sessions::Entity::delete_many()
                        .filter(sessions::Column::UserId.eq(&uid_str))
                        .exec(tx)
                        .await?;

                    for hook in &hooks {
                        hook.on_identity_unlinked_tx(tx, target_user_id, &provider)
                            .await?;
                    }

                    record_audit_tx(
                        tx,
                        actor_str.as_deref(),
                        "iam.user_identity_revoked",
                        Some(&provider),
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({
                            "target_user_id": uid_str,
                            "username": target_user.username,
                            "identity_id": identity_id.as_i64(),
                            "provider": provider,
                            "provider_subject": subject,
                            "pruned_role_ids": pruned_role_ids,
                        })),
                    )
                    .await?;

                    Ok::<String, CoreError>(provider)
                })
            })
            .await?;

        self.auth.sessions().invalidate_user(target_user_id).await;
        for hook in &self.identity_hooks {
            hook.after_identity_changed(&[target_user_id], &provider)
                .await;
        }
        Ok(())
    }
}
