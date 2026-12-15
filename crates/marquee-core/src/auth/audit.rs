use chrono::Utc;
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, Set};

use marquee_db::entities::audit_logs;
use marquee_domain::UserId;

use crate::error::CoreError;

use super::{AuditContext, AuthService};

impl AuthService {
    pub async fn record_audit(
        &self,
        user_id: Option<UserId>,
        event_type: &str,
        provider: Option<&str>,
        ctx: AuditContext,
        details: Option<serde_json::Value>,
    ) -> Result<(), CoreError> {
        let user_id_str = user_id.map(|u| u.to_string());
        let event_type = event_type.to_string();
        let provider = provider.map(str::to_string);
        self.db
            .write_tx(|tx| {
                Box::pin(async move {
                    record_audit_tx(
                        tx,
                        user_id_str.as_deref(),
                        &event_type,
                        provider.as_deref(),
                        ctx.ip_address.as_deref(),
                        ctx.user_agent.as_deref(),
                        details,
                    )
                    .await
                })
            })
            .await
    }

    pub async fn prune_audit_logs(&self, older_than_days: i64) -> Result<u64, CoreError> {
        if older_than_days < 1 {
            return Err(CoreError::validation(
                "older_than_days must be at least 1",
                Some("older_than_days"),
            ));
        }
        let cutoff = (Utc::now() - chrono::Duration::days(older_than_days)).fixed_offset();
        let affected = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let res = audit_logs::Entity::delete_many()
                        .filter(audit_logs::Column::CreatedAt.lt(cutoff))
                        .exec(tx)
                        .await?;
                    Ok::<u64, CoreError>(res.rows_affected)
                })
            })
            .await?;
        Ok(affected)
    }
}

fn is_warning_audit_event(event_type: &str) -> bool {
    event_type.ends_with("_failed")
        || event_type.ends_with("_denied")
        || event_type.ends_with("_rejected")
        || event_type.ends_with("_blocked")
        || event_type.ends_with("rate_limited")
}

pub(crate) async fn record_audit_tx(
    tx: &DatabaseTransaction,
    user_id: Option<&str>,
    event_type: &str,
    provider: Option<&str>,
    ip_address: Option<&str>,
    user_agent: Option<&str>,
    details: Option<serde_json::Value>,
) -> Result<(), CoreError> {
    let details_json = details
        .map(|v| serde_json::to_string(&v))
        .transpose()
        .map_err(|e| CoreError::Internal(e.into()))?;
    audit_logs::ActiveModel {
        user_id: Set(user_id.map(str::to_string)),
        event_type: Set(event_type.to_string()),
        provider: Set(provider.map(str::to_string)),
        ip_address: Set(ip_address.map(str::to_string)),
        user_agent: Set(user_agent.map(str::to_string)),
        details_json: Set(details_json),
        created_at: Set(Utc::now().fixed_offset()),
        ..Default::default()
    }
    .insert(tx)
    .await?;

    if is_warning_audit_event(event_type) {
        tracing::warn!(
            event_type,
            user_id = user_id.unwrap_or("-"),
            provider = provider.unwrap_or("-"),
            ip = ip_address.unwrap_or("-"),
            "security audit event"
        );
    } else {
        tracing::info!(
            event_type,
            user_id = user_id.unwrap_or("-"),
            provider = provider.unwrap_or("-"),
            ip = ip_address.unwrap_or("-"),
            "security audit event"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warning_audit_event_classifier_catches_security_rejections() {
        assert!(is_warning_audit_event("auth.login_failed"));
        assert!(is_warning_audit_event("auth.password_change_failed"));
        assert!(is_warning_audit_event("security.csrf_rejected"));
        assert!(is_warning_audit_event("auth.rate_limited"));
        assert!(is_warning_audit_event("auth.permission_denied"));
        assert!(!is_warning_audit_event("auth.login"));
        assert!(!is_warning_audit_event("iam.user_created"));
    }
}
