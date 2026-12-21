//! Admin session inspection/revocation, login-identity unlinking, audit querying, and maintenance jobs.
//!
//! Owns `list_user_sessions`, `revoke_session`, `revoke_other_sessions`, `revoke_user_identity`,
//! `list_audit_logs`, `SessionCleanupJobHandler`, and `AuditLogPruningJobHandler`.
//! Does *not* own interactive cookie issuance (`auth/sessions.rs`) or external IdP login flows
//! (`external_auth/`).
//! Invariants: admin cross-user session/identity revocations enforce live-DB anti-escalation;
//! identity unlinking enforces usable last-Admin & self-lockout protection and invokes
//! `IdentityLifecycleHook`s inside the transaction; audit prefix filtering uses collation-safe
//! escaped `LIKE` expressions that behave identically on SQLite and PostgreSQL.

use std::collections::BTreeSet;

use async_trait::async_trait;
use chrono::Utc;
use sea_orm::sea_query::{Expr, ExprTrait, LikeExpr};
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseBackend, EntityTrait, PaginatorTrait, QueryFilter,
    QueryOrder, QuerySelect,
};
use serde_json::{Value, json};

use marquee_db::entities::{audit_logs, sessions, user_identities, users};
use marquee_domain::{
    AuditLogId, SessionId, UserId, UserIdentityId, permissions::is_login_identity_provider,
};

use crate::auth::{
    AuditContext, ensure_not_last_admin, load_auth_login_policy_tx, load_principal_conn,
    record_audit_tx, user_has_usable_login_tx,
};
use crate::error::CoreError;
use crate::jobs::{JobContext, JobHandler};

use super::users::{ensure_perms_subset, principal_is_system_admin, resolve_actor_context_tx};
use super::{AuditLogFilter, AuditLogPageResponse, AuditLogView, IamService, SessionView};

/// Escapes SQL `LIKE` wildcards (`\`, `%`, `_`) so prefix filtering works identically across
/// SQLite and PostgreSQL regardless of database locale/ICU collation (unlike `< 'prefix/'`).
fn escape_like_prefix(prefix: &str) -> String {
    let mut out = String::with_capacity(prefix.len() + 4);
    for ch in prefix.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out.push('%');
    out
}

impl IamService {
    pub async fn session_id_for_token(
        &self,
        raw_token: &str,
    ) -> Result<Option<SessionId>, CoreError> {
        if raw_token.trim().is_empty() {
            return Ok(None);
        }
        let token_hash = crate::crypto::sha256_hex(raw_token);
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

    pub async fn list_user_sessions(&self, user_id: UserId) -> Result<Vec<SessionView>, CoreError> {
        let now = Utc::now().fixed_offset();
        let rows = sessions::Entity::find()
            .filter(sessions::Column::UserId.eq(user_id.to_string()))
            .filter(sessions::Column::ExpiresAt.gt(now))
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
                expires_at: s.expires_at.with_timezone(&Utc),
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
        let sid_str = session_id.to_string();
        let actor_str = actor_id.map(|u| u.to_string());
        let actor_perms_cap = actor_permissions.cloned();
        let token_hash = self
            .db
            .write_tx(|tx| {
                let sid_str = sid_str.clone();
                let actor_str = actor_str.clone();
                let actor_perms_cap = actor_perms_cap.clone();
                let audit = audit.clone();
                Box::pin(async move {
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
                        && let Some(actor) =
                            resolve_actor_context_tx(tx, actor_id, actor_perms_cap.as_ref()).await?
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
        let hashes = self
            .db
            .write_tx(|tx| {
                let uid_str = uid_str.clone();
                let keep_str = keep_str.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    let mut q =
                        sessions::Entity::find().filter(sessions::Column::UserId.eq(&uid_str));
                    if let Some(ref k) = keep_str {
                        q = q.filter(sessions::Column::Id.ne(k));
                    }
                    let rows = q.all(tx).await?;
                    let hashes: Vec<String> = rows.iter().map(|r| r.token_hash.clone()).collect();
                    let ids: Vec<String> = rows.into_iter().map(|r| r.id).collect();
                    let revoked_count = ids.len() as u64;
                    if !ids.is_empty() {
                        sessions::Entity::delete_many()
                            .filter(sessions::Column::Id.is_in(ids))
                            .exec(tx)
                            .await?;
                    }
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
                    Ok::<Vec<String>, CoreError>(hashes)
                })
            })
            .await?;
        let count = hashes.len() as u64;
        for h in &hashes {
            self.auth.sessions().invalidate(h).await;
        }
        Ok(count)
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
        let uid_str = target_user_id.to_string();
        let actor_str = actor_id.map(|u| u.to_string());
        let actor_perms_cap = actor_permissions.cloned();
        let hooks = self.identity_hooks.clone();

        let provider = self
            .db
            .write_tx(|tx| {
                let uid_str = uid_str.clone();
                let actor_str = actor_str.clone();
                let actor_perms_cap = actor_perms_cap.clone();
                let hooks = hooks.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    let mut target_query = users::Entity::find_by_id(&uid_str);
                    if tx.get_database_backend() == DatabaseBackend::Postgres {
                        target_query = target_query.lock_exclusive();
                    }
                    let target_user = target_query
                        .one(tx)
                        .await?
                        .ok_or_else(|| {
                            CoreError::NotFound(format!("User {target_user_id} not found"))
                        })?;

                    if let Some(actor) =
                        resolve_actor_context_tx(tx, actor_id, actor_perms_cap.as_ref()).await?
                    {
                        if !actor.permissions.contains("system.users") {
                            return Err(CoreError::Forbidden(
                                "Missing required permission 'system.users'".to_string(),
                            ));
                        }
                        let target_principal = load_principal_conn(tx, &target_user).await?;
                        if principal_is_system_admin(&target_principal) && !actor.is_effective_admin
                        {
                            return Err(CoreError::Forbidden(
                                "Only Admins can revoke identities for a system Admin user".into(),
                            ));
                        }
                        ensure_perms_subset(
                            &actor.permissions,
                            &target_principal.permissions,
                            "Cannot revoke an identity for a user who holds permissions you do not hold",
                        )?;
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

                    let policy = load_auth_login_policy_tx(tx).await?;
                    let has_remaining_login =
                        user_has_usable_login_tx(tx, &target_user, &policy, Some(ident.id)).await?;
                    if !has_remaining_login {
                        if actor_id == Some(target_user_id) {
                            return Err(CoreError::Conflict(
                                "Cannot unlink your only usable login method".to_string(),
                            ));
                        }
                        ensure_not_last_admin(tx, target_user_id).await?;
                    }

                    let provider = ident.provider.clone();
                    let subject = ident.provider_subject.clone();
                    user_identities::Entity::delete_by_id(ident.id)
                        .exec(tx)
                        .await?;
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

    pub async fn list_audit_logs(
        &self,
        filter: AuditLogFilter,
    ) -> Result<AuditLogPageResponse, CoreError> {
        let conn = self.db.read().conn();
        let mut q = audit_logs::Entity::find();
        if let Some(uid) = filter.user_id {
            q = q.filter(audit_logs::Column::UserId.eq(uid.to_string()));
        }
        if let Some(ref et) = filter.event_type
            && !et.trim().is_empty()
        {
            let trimmed = et.trim().to_ascii_lowercase();
            if trimmed.ends_with('.') {
                // Collation-safe escaped LIKE prefix match (works on SQLite & Postgres ICU/UTF-8).
                let pattern = escape_like_prefix(&trimmed);
                q = q.filter(
                    Expr::col(audit_logs::Column::EventType).like(LikeExpr::new(pattern).escape('\\')),
                );
            } else {
                q = q.filter(audit_logs::Column::EventType.eq(trimmed));
            }
        }
        let total = q.clone().count(conn).await?;
        let page = filter.page.unwrap_or(1).clamp(1, 1_000_000);
        let page_size = filter.page_size.unwrap_or(50).clamp(1, 200);
        let offset = (page - 1).saturating_mul(page_size);
        let rows = q
            .order_by_desc(audit_logs::Column::CreatedAt)
            .order_by_desc(audit_logs::Column::Id)
            .offset(offset)
            .limit(page_size)
            .all(conn)
            .await?;

        let items: Vec<AuditLogView> = rows
            .into_iter()
            .map(|r| AuditLogView {
                id: AuditLogId::new(r.id),
                user_id: r.user_id,
                event_type: r.event_type,
                provider: r.provider,
                ip_address: r.ip_address,
                user_agent: r.user_agent,
                details: r
                    .details_json
                    .as_deref()
                    .and_then(|s| serde_json::from_str(s).ok()),
                created_at: r.created_at.with_timezone(&Utc),
            })
            .collect();
        let has_more = offset.saturating_add(items.len() as u64) < total;

        Ok(AuditLogPageResponse {
            items,
            total,
            page,
            page_size,
            has_more,
        })
    }
}

pub struct SessionCleanupJobHandler;

#[async_trait]
impl JobHandler for SessionCleanupJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        let deleted = ctx.runtime.auth.cleanup_expired_sessions().await?;
        Ok(Some(json!({
            "deleted_sessions": deleted,
            "message": format!("Cleaned up {deleted} expired session/API key record(s)"),
        })))
    }
}

pub struct AuditLogPruningJobHandler;

#[async_trait]
impl JobHandler for AuditLogPruningJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        let days = ctx
            .payload
            .get("older_than_days")
            .and_then(Value::as_i64)
            .unwrap_or(90)
            .clamp(7, 3650);
        let deleted = ctx.runtime.auth.prune_audit_logs(days).await?;
        Ok(Some(json!({
            "older_than_days": days,
            "deleted_audit_logs": deleted,
            "message": format!("Pruned {deleted} audit log entr(y/ies) older than {days} days"),
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_like_prefix_escapes_wildcards_and_appends_percent() {
        assert_eq!(escape_like_prefix("api_key."), "api\\_key.%");
        assert_eq!(escape_like_prefix("security."), "security.%");
        assert_eq!(escape_like_prefix("a%b_c\\d."), "a\\%b\\_c\\\\d.%");
    }

    #[tokio::test]
    async fn list_audit_logs_normalizes_uppercase_prefix_filter() {
        use crate::auth::AuthService;
        use marquee_db::DbPools;

        let db = DbPools::connect_and_migrate("sqlite::memory:").await.unwrap();
        let auth = AuthService::new(db.clone());
        let iam = IamService::new(db, auth.clone());

        auth.record_audit(
            None,
            "security.rate_limited",
            None,
            AuditContext::default(),
            None,
        )
        .await
        .unwrap();
        auth.record_audit(
            None,
            "auth.login_success",
            None,
            AuditContext::default(),
            None,
        )
        .await
        .unwrap();

        let upper_prefix = iam
            .list_audit_logs(AuditLogFilter {
                event_type: Some("SECURITY.".to_string()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(upper_prefix.total, 1);
        assert_eq!(upper_prefix.items[0].event_type, "security.rate_limited");

        let upper_exact = iam
            .list_audit_logs(AuditLogFilter {
                event_type: Some("AUTH.LOGIN_SUCCESS".to_string()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(upper_exact.total, 1);
        assert_eq!(upper_exact.items[0].event_type, "auth.login_success");
    }
}
