//! Audit log querying and periodic session/audit maintenance job handlers.
//!
//! Owns `IamService::list_audit_logs`, collation-safe `escape_like_prefix`,
//! `SessionCleanupJobHandler`, and `AuditLogPruningJobHandler`.
//! Does *not* own interactive session/identity revocation (`iam/sessions_audit.rs`) or audit
//! event insertion (`auth/audit.rs`).
//! Invariants: audit prefix filtering uses escaped `LIKE` expressions that behave identically on
//! SQLite and PostgreSQL regardless of locale/ICU collation; cleanup jobs honor cancellation.

use async_trait::async_trait;
use chrono::Utc;
use sea_orm::sea_query::{Expr, ExprTrait, LikeExpr};
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect};
use serde_json::{Value, json};

use marquee_db::entities::audit_logs;
use marquee_domain::AuditLogId;

use crate::error::CoreError;
use crate::jobs::{JobContext, JobHandler};

use super::{AuditLogFilter, AuditLogPageResponse, AuditLogView, IamService};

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
                    Expr::col(audit_logs::Column::EventType)
                        .like(LikeExpr::new(pattern).escape('\\')),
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
        let deleted = ctx
            .runtime
            .auth
            .cleanup_expired_sessions_with_cancel(&ctx.cancel)
            .await?;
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
        let deleted = ctx
            .runtime
            .auth
            .prune_audit_logs_with_cancel(days, &ctx.cancel)
            .await?;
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
    use crate::auth::AuditContext;

    #[test]
    fn escape_like_prefix_escapes_wildcards_and_appends_percent() {
        assert_eq!(escape_like_prefix("api_key."), "api\\_key.%");
        assert_eq!(escape_like_prefix("security."), "security.%");
        assert_eq!(escape_like_prefix("a%b_c\\d."), "a\\%b\\_c\\\\d.%");
    }

    #[tokio::test]
    async fn list_audit_logs_normalizes_uppercase_prefix_filter() {
        use crate::auth::AuthService;

        let db = crate::connect_migrate_and_bootstrap("sqlite::memory:")
            .await
            .unwrap();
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
