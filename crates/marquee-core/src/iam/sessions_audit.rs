use async_trait::async_trait;
use chrono::Utc;
use sea_orm::sea_query::{Expr, LikeExpr};
use sea_orm::{
    ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect,
};
use serde_json::{Value, json};

use marquee_db::entities::{audit_logs, sessions};
use marquee_domain::{AuditLogId, SessionId, UserId};

use crate::auth::{AuditContext, record_audit_tx};
use crate::error::CoreError;
use crate::jobs::{JobContext, JobHandler};

use super::{AuditLogFilter, AuditLogPageResponse, AuditLogView, IamService, SessionView};

fn escape_like_prefix(prefix: &str) -> String {
    let mut out = String::with_capacity(prefix.len() + 1);
    for ch in prefix.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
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
        let sid_str = session_id.to_string();
        let actor_str = actor_id.map(|u| u.to_string());
        let token_hash = self
            .db
            .write_tx(|tx| {
                let sid_str = sid_str.clone();
                let actor_str = actor_str.clone();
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
                    let hash = row.token_hash.clone();
                    sessions::Entity::delete_by_id(&sid_str).exec(tx).await?;
                    record_audit_tx(
                        tx,
                        actor_str.as_deref(),
                        "auth.session_revoked",
                        None,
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
                use sea_orm::sea_query::ExprTrait;
                let escaped = escape_like_prefix(&trimmed);
                q = q.filter(
                    Expr::col(audit_logs::Column::EventType)
                        .like(LikeExpr::new(escaped).escape('\\')),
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
        Ok(Some(json!({ "deleted_sessions": deleted })))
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
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_like_prefix_escapes_sql_wildcards() {
        assert_eq!(escape_like_prefix("api_key."), r"api\_key.%");
        assert_eq!(escape_like_prefix("100%_test."), r"100\%\_test.%");
        assert_eq!(escape_like_prefix(r"a\b."), r"a\\b.%");
    }

    #[tokio::test]
    async fn list_audit_logs_normalizes_uppercase_prefix_filter() {
        use marquee_db::DbPools;
        use crate::auth::AuthService;

        let db = DbPools::connect_and_migrate("sqlite::memory:").await.unwrap();
        let auth = AuthService::new(db.clone());
        let iam = IamService::new(db, auth.clone());

        auth.record_audit(None, "security.rate_limited", None, AuditContext::default(), None)
            .await
            .unwrap();
        auth.record_audit(None, "auth.login_success", None, AuditContext::default(), None)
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
