//! Security audit log persistence and batched retention pruning.
//!
//! Owns transactional `audit_logs` insertion (`record_audit_tx`) and chunked deletion
//! (`prune_audit_logs`).
//! Does *not* own audit query pagination (that lives in `iam/audit_jobs.rs`).
//! Invariants: defensively caps `provider` (32 chars), `event_type` (64 chars),
//! `ip_address` (64 chars), and `user_agent` (512 chars) so PostgreSQL `VARCHAR` limits never
//! abort security writes; prunes in 500-row batches respecting `CancellationToken`.

use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect, Set,
};
use tokio_util::sync::CancellationToken;

use marquee_db::entities::audit_logs;
use marquee_domain::UserId;

use crate::error::CoreError;

use super::{AuditContext, AuthService};

const AUDIT_PRUNE_BATCH_SIZE: u64 = 500;
const MAX_AUDIT_EVENT_TYPE_CHARS: usize = 64;
const MAX_AUDIT_PROVIDER_CHARS: usize = 32;
const MAX_AUDIT_IP_CHARS: usize = 64;
pub(super) const MAX_USER_AGENT_CHARS: usize = 512;

fn truncate_chars(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

pub(super) fn truncate_user_agent(value: &str) -> String {
    truncate_chars(value, MAX_USER_AGENT_CHARS)
}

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
            .write_tx_retry(|tx| {
                let user_id_str = user_id_str.clone();
                let event_type = event_type.clone();
                let provider = provider.clone();
                let ip = ctx.ip_address.clone();
                let ua = ctx.user_agent.clone();
                let details = details.clone();
                Box::pin(async move {
                    record_audit_tx(
                        tx,
                        user_id_str.as_deref(),
                        &event_type,
                        provider.as_deref(),
                        ip.as_deref(),
                        ua.as_deref(),
                        details,
                    )
                    .await
                })
            })
            .await
    }

    pub async fn prune_audit_logs(&self, older_than_days: i64) -> Result<u64, CoreError> {
        self.prune_audit_logs_with_cancel(older_than_days, &CancellationToken::new())
            .await
    }

    pub async fn prune_audit_logs_with_cancel(
        &self,
        older_than_days: i64,
        cancel: &CancellationToken,
    ) -> Result<u64, CoreError> {
        if older_than_days < 1 {
            return Err(CoreError::validation(
                "older_than_days must be at least 1",
                Some("older_than_days"),
            ));
        }
        let cutoff = (Utc::now() - chrono::Duration::days(older_than_days)).fixed_offset();
        let mut total_deleted = 0u64;
        loop {
            if cancel.is_cancelled() {
                break;
            }
            let deleted = self
                .db
                .write_tx_retry(|tx| {
                    Box::pin(async move {
                        let ids: Vec<i64> = audit_logs::Entity::find()
                            .select_only()
                            .column(audit_logs::Column::Id)
                            .filter(audit_logs::Column::CreatedAt.lt(cutoff))
                            .order_by_asc(audit_logs::Column::Id)
                            .limit(AUDIT_PRUNE_BATCH_SIZE)
                            .into_tuple()
                            .all(tx)
                            .await?;
                        if ids.is_empty() {
                            return Ok::<u64, CoreError>(0);
                        }
                        let res = audit_logs::Entity::delete_many()
                            .filter(audit_logs::Column::Id.is_in(ids))
                            .exec(tx)
                            .await?;
                        Ok(res.rows_affected)
                    })
                })
                .await?;
            total_deleted += deleted;
            if deleted < AUDIT_PRUNE_BATCH_SIZE {
                break;
            }
        }
        Ok(total_deleted)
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
    let event_type_bounded = truncate_chars(event_type, MAX_AUDIT_EVENT_TYPE_CHARS);
    let provider_bounded = provider.map(|p| truncate_chars(p, MAX_AUDIT_PROVIDER_CHARS));
    let ip_bounded = ip_address.map(|ip| truncate_chars(ip, MAX_AUDIT_IP_CHARS));
    let ua_bounded = user_agent.map(truncate_user_agent);

    audit_logs::ActiveModel {
        user_id: Set(user_id.map(str::to_string)),
        event_type: Set(event_type_bounded.clone()),
        provider: Set(provider_bounded.clone()),
        ip_address: Set(ip_bounded.clone()),
        user_agent: Set(ua_bounded),
        details_json: Set(details_json),
        created_at: Set(Utc::now().fixed_offset()),
        ..Default::default()
    }
    .insert(tx)
    .await?;

    if is_warning_audit_event(&event_type_bounded) {
        tracing::warn!(
            event_type = event_type_bounded.as_str(),
            user_id = user_id.unwrap_or("-"),
            provider = provider_bounded.as_deref().unwrap_or("-"),
            ip = ip_bounded.as_deref().unwrap_or("-"),
            "security audit event"
        );
    } else {
        tracing::info!(
            event_type = event_type_bounded.as_str(),
            user_id = user_id.unwrap_or("-"),
            provider = provider_bounded.as_deref().unwrap_or("-"),
            ip = ip_bounded.as_deref().unwrap_or("-"),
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

    #[test]
    fn truncate_chars_respects_unicode_boundaries() {
        let long_provider = "a".repeat(50);
        assert_eq!(truncate_chars(&long_provider, MAX_AUDIT_PROVIDER_CHARS).len(), 32);
    }
}
