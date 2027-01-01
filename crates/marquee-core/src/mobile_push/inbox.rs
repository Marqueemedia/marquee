//! Owner-scoped server-side notification inbox (`user_notifications`) for `direct_poll`.
//!
//! Owns `MobilePushService::{list_inbox, unread_count, mark_read}`.
//! Does *not* own push delivery (`outbox.rs`) or notification creation (`dispatch.rs`).
//! Invariants: `list_inbox` and `unread_count` use `ReadDb` exclusively; `mark_read` rejects
//! ambiguous (`all` + `ids`) or empty payloads with `400`, deduplicates IDs, and returns `404`
//! if any requested ID is missing or belongs to another user.

use chrono::Utc;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect,
};

use marquee_db::entities::{user_notifications, users};
use marquee_domain::UserId;

use crate::auth::AuthPrincipal;
use crate::error::CoreError;

use super::{
    MarkInboxReadInput, MobileInboxPage, MobileInboxQuery, MobileNotificationView,
    MobilePushService,
};

const MAX_INBOX_PAGE_LIMIT: u64 = 100;
const DEFAULT_INBOX_PAGE_LIMIT: u64 = 50;
const MAX_MARK_READ_IDS: usize = 200;

fn model_to_view(row: user_notifications::Model) -> MobileNotificationView {
    let metadata = row
        .metadata_json
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok());
    MobileNotificationView {
        id: row.id,
        category: row.category,
        title: row.title,
        body: row.body,
        deep_link: row.deep_link,
        metadata,
        read_at: row.read_at.map(|dt| dt.with_timezone(&Utc)),
        created_at: row.created_at.with_timezone(&Utc),
    }
}

impl MobilePushService {
    /// Returns the total unread notification count for `user_id` (`ReadDb`-only).
    pub async fn unread_count(&self, user_id: UserId) -> Result<u64, CoreError> {
        let count = user_notifications::Entity::find()
            .filter(user_notifications::Column::UserId.eq(user_id.to_string()))
            .filter(user_notifications::Column::ReadAt.is_null())
            .count(self.inner.db.read().conn())
            .await?;
        Ok(count)
    }

    /// Lists paginated notifications for `user_id` newest-first (`ReadDb`-only).
    pub async fn list_inbox(
        &self,
        user_id: UserId,
        query: MobileInboxQuery,
    ) -> Result<MobileInboxPage, CoreError> {
        let conn = self.inner.db.read().conn();
        let uid = user_id.to_string();
        let limit = if query.limit == 0 {
            DEFAULT_INBOX_PAGE_LIMIT
        } else {
            query.limit.clamp(1, MAX_INBOX_PAGE_LIMIT)
        };

        let mut q = user_notifications::Entity::find()
            .filter(user_notifications::Column::UserId.eq(&uid));
        if let Some(since) = query.since {
            q = q.filter(user_notifications::Column::CreatedAt.gt(since.fixed_offset()));
        }
        if query.unread_only {
            q = q.filter(user_notifications::Column::ReadAt.is_null());
        }
        if let Some(before_id) = query.before_id {
            q = q.filter(user_notifications::Column::Id.lt(before_id));
        }

        let mut rows = q
            .order_by_desc(user_notifications::Column::Id)
            .limit(limit + 1)
            .all(conn)
            .await?;
        let has_more = (rows.len() as u64) > limit;
        if has_more {
            rows.truncate(limit as usize);
        }
        let unread_count = user_notifications::Entity::find()
            .filter(user_notifications::Column::UserId.eq(&uid))
            .filter(user_notifications::Column::ReadAt.is_null())
            .count(conn)
            .await?;

        Ok(MobileInboxPage {
            items: rows.into_iter().map(model_to_view).collect(),
            unread_count,
            has_more,
        })
    }

    /// Marks either all unread notifications or an explicit set of owner-scoped IDs as read.
    pub async fn mark_read(
        &self,
        principal: &AuthPrincipal,
        input: MarkInboxReadInput,
    ) -> Result<u64, CoreError> {
        principal.require_session()?;

        if input.all && !input.ids.is_empty() {
            return Err(CoreError::validation(
                "Provide either all=true or ids, not both",
                Some("ids"),
            ));
        }
        if !input.all && input.ids.is_empty() {
            return Err(CoreError::validation(
                "Provide all=true or at least one notification id",
                Some("ids"),
            ));
        }
        if input.ids.len() > MAX_MARK_READ_IDS {
            return Err(CoreError::validation(
                format!("Cannot mark more than {MAX_MARK_READ_IDS} notifications at once"),
                Some("ids"),
            ));
        }
        if input.ids.iter().any(|&id| id <= 0) {
            return Err(CoreError::validation(
                "Notification IDs must be positive integers",
                Some("ids"),
            ));
        }

        let mut deduped = input.ids;
        deduped.sort_unstable();
        deduped.dedup();
        let uid = principal.user_id.to_string();
        let mark_all = input.all;
        let now = Utc::now().fixed_offset();

        self.inner
            .db
            .write_tx_retry(|tx| {
                let uid = uid.clone();
                let deduped = deduped.clone();
                Box::pin(async move {
                    let Some(user) = users::Entity::find_by_id(&uid).one(tx).await? else {
                        return Err(CoreError::Unauthorized("User not found".to_string()));
                    };
                    if user.disabled {
                        return Err(CoreError::Forbidden("Account is disabled".to_string()));
                    }

                    if mark_all {
                        let res = user_notifications::Entity::update_many()
                            .col_expr(user_notifications::Column::ReadAt, Expr::value(Some(now)))
                            .filter(user_notifications::Column::UserId.eq(&uid))
                            .filter(user_notifications::Column::ReadAt.is_null())
                            .exec(tx)
                            .await?;
                        return Ok::<u64, CoreError>(res.rows_affected);
                    }

                    let owned_count = user_notifications::Entity::find()
                        .filter(user_notifications::Column::UserId.eq(&uid))
                        .filter(user_notifications::Column::Id.is_in(deduped.clone()))
                        .count(tx)
                        .await?;
                    if owned_count != deduped.len() as u64 {
                        return Err(CoreError::NotFound(
                            "One or more notification IDs were not found".to_string(),
                        ));
                    }

                    let res = user_notifications::Entity::update_many()
                        .col_expr(user_notifications::Column::ReadAt, Expr::value(Some(now)))
                        .filter(user_notifications::Column::UserId.eq(&uid))
                        .filter(user_notifications::Column::Id.is_in(deduped))
                        .filter(user_notifications::Column::ReadAt.is_null())
                        .exec(tx)
                        .await?;
                    Ok(res.rows_affected)
                })
            })
            .await
    }
}
