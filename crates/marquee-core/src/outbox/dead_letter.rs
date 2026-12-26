//! Dead-letter outbox inspection, replay, and dismissal with PII masking and PG locking.
//!
//! Owns `list_dead_events`, `replay_dead_event`, and `dismiss_dead_event` on [`OutboxDispatcher`].
//! Does *not* own normal enqueueing or dispatch loops.
//! Invariants: user/invite email topics require `allow_user_topics` (`system.users`); payloads
//! mask email addresses and redact secret keys/strings; replay/dismiss lock rows with
//! `FOR UPDATE` on PG and assert `state = 'dead'` on conditional `UPDATE`/`DELETE`.

use chrono::Utc;
use marquee_db::PgLockExt;
use marquee_db::entities::outbox_events;
use marquee_domain::{OutboxEventId, OutboxState};
use marquee_integrations::http::redact_secrets_in_text;
use sea_orm::sea_query::Expr;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect};
use serde_json::Value;

use super::types::DeadOutboxEventView;
use super::{OUTBOX_TOPIC_EMAIL_SEND, OUTBOX_TOPIC_INVITE_EMAIL, OutboxDispatcher, is_user_pii_topic};
use crate::error::CoreError;
use crate::jobs::redact_json_value;

fn mask_email(raw: &str) -> String {
    let trimmed = raw.trim();
    let Some((local, domain)) = trimmed.split_once('@') else {
        return "[REDACTED]".to_string();
    };
    let first = local.chars().next().unwrap_or('*');
    format!("{first}***@{domain}")
}

fn sanitize_dead_payload(value: Value) -> Value {
    match redact_json_value(value) {
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(k, v)| {
                    let lower = k.to_ascii_lowercase();
                    if matches!(lower.as_str(), "recipient_email" | "email" | "to")
                        && let Value::String(s) = v
                    {
                        (k, Value::String(mask_email(&s)))
                    } else if matches!(lower.as_str(), "recipient_email" | "email" | "to")
                        && let Value::Array(arr) = v
                    {
                        let masked = arr
                            .into_iter()
                            .map(|item| match item {
                                Value::String(s) => Value::String(mask_email(&s)),
                                other => other,
                            })
                            .collect();
                        (k, Value::Array(masked))
                    } else {
                        (k, sanitize_dead_payload_nested(v))
                    }
                })
                .collect(),
        ),
        other => other,
    }
}

fn sanitize_dead_payload_nested(value: Value) -> Value {
    match value {
        Value::Object(_) => sanitize_dead_payload(value),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(sanitize_dead_payload_nested)
                .collect(),
        ),
        other => other,
    }
}

fn model_to_dead_view(row: outbox_events::Model) -> DeadOutboxEventView {
    let raw_payload = serde_json::from_str(&row.payload_json).unwrap_or(Value::Null);
    DeadOutboxEventView {
        id: OutboxEventId::new(row.id),
        topic: row.topic,
        dedup_key: row.dedup_key,
        payload: sanitize_dead_payload(raw_payload),
        attempts: row.attempts,
        last_error: row.last_error.map(|e| redact_secrets_in_text(&e)),
        created_at: row.created_at.with_timezone(&Utc),
        next_attempt_at: row.next_attempt_at.with_timezone(&Utc),
    }
}

impl OutboxDispatcher {
    /// List dead-lettered outbox events (read-only; newest first), hiding invite/email PII
    /// topics unless `allow_user_topics` is `true` (`system.users`).
    pub async fn list_dead_events(
        &self,
        limit: u64,
        allow_user_topics: bool,
    ) -> Result<Vec<DeadOutboxEventView>, CoreError> {
        let bounded = limit.clamp(1, 500);
        let mut q = outbox_events::Entity::find()
            .filter(outbox_events::Column::State.eq(OutboxState::Dead.as_str()));
        if !allow_user_topics {
            q = q.filter(
                outbox_events::Column::Topic
                    .is_not_in([OUTBOX_TOPIC_INVITE_EMAIL, OUTBOX_TOPIC_EMAIL_SEND]),
            );
        }
        let rows = q
            .order_by_desc(outbox_events::Column::Id)
            .limit(bounded)
            .all(self.db.read().conn())
            .await?;
        Ok(rows.into_iter().map(model_to_dead_view).collect())
    }

    /// Replay a dead-lettered outbox event by resetting it to `pending` with `attempts = 0`.
    pub async fn replay_dead_event(
        &self,
        id: OutboxEventId,
        allow_user_topics: bool,
    ) -> Result<DeadOutboxEventView, CoreError> {
        let now = Utc::now().fixed_offset();
        let row = self
            .db
            .write_tx_retry(|tx| {
                Box::pin(async move {
                    let Some(existing) = outbox_events::Entity::find_by_id(id.as_i64())
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Outbox event {} not found",
                            id.as_i64()
                        )));
                    };
                    if is_user_pii_topic(&existing.topic) && !allow_user_topics {
                        return Err(CoreError::Forbidden(
                            "Replaying email/invite outbox events requires system.users permission"
                                .to_string(),
                        ));
                    }
                    if existing.state != OutboxState::Dead.as_str() {
                        return Err(CoreError::validation(
                            "Only dead-lettered outbox events can be replayed",
                            Some("id"),
                        ));
                    }
                    let res = outbox_events::Entity::update_many()
                        .col_expr(
                            outbox_events::Column::State,
                            Expr::value(OutboxState::Pending.as_str()),
                        )
                        .col_expr(outbox_events::Column::Attempts, Expr::value(0))
                        .col_expr(outbox_events::Column::NextAttemptAt, Expr::value(now))
                        .col_expr(
                            outbox_events::Column::LeasedUntil,
                            Expr::value(Option::<chrono::DateTime<chrono::FixedOffset>>::None),
                        )
                        .col_expr(
                            outbox_events::Column::LastError,
                            Expr::value(Option::<String>::None),
                        )
                        .filter(outbox_events::Column::Id.eq(id.as_i64()))
                        .filter(outbox_events::Column::State.eq(OutboxState::Dead.as_str()))
                        .exec(tx)
                        .await?;
                    if res.rows_affected != 1 {
                        return Err(CoreError::Conflict(
                            "Outbox event state changed concurrently".to_string(),
                        ));
                    }
                    let updated = outbox_events::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                        .ok_or_else(|| {
                            CoreError::NotFound(format!("Outbox event {} not found", id.as_i64()))
                        })?;
                    Ok::<_, CoreError>(updated)
                })
            })
            .await?;
        Ok(model_to_dead_view(row))
    }

    /// Permanently dismiss (delete) a dead-lettered outbox event.
    pub async fn dismiss_dead_event(
        &self,
        id: OutboxEventId,
        allow_user_topics: bool,
    ) -> Result<(), CoreError> {
        self.db
            .write_tx_retry(|tx| {
                Box::pin(async move {
                    let Some(existing) = outbox_events::Entity::find_by_id(id.as_i64())
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Outbox event {} not found",
                            id.as_i64()
                        )));
                    };
                    if is_user_pii_topic(&existing.topic) && !allow_user_topics {
                        return Err(CoreError::Forbidden(
                            "Dismissing email/invite outbox events requires system.users permission"
                                .to_string(),
                        ));
                    }
                    if existing.state != OutboxState::Dead.as_str() {
                        return Err(CoreError::validation(
                            "Only dead-lettered outbox events can be dismissed",
                            Some("id"),
                        ));
                    }
                    let res = outbox_events::Entity::delete_many()
                        .filter(outbox_events::Column::Id.eq(id.as_i64()))
                        .filter(outbox_events::Column::State.eq(OutboxState::Dead.as_str()))
                        .exec(tx)
                        .await?;
                    if res.rows_affected != 1 {
                        return Err(CoreError::Conflict(
                            "Outbox event state changed concurrently".to_string(),
                        ));
                    }
                    Ok::<(), CoreError>(())
                })
            })
            .await
    }
}
