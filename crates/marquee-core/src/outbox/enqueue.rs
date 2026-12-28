//! Transactional outbox enqueue helpers with dedup-key normalization and advisory locking.
//!
//! Owns `enqueue_in_tx`, `enqueue_in_tx_debounced`, and `enqueue_retry_in_tx` on
//! [`OutboxDispatcher`]. Does *not* own dispatching or dead-letter management.
//! Invariants: `dedup_key` values > 255 bytes are deterministically SHA-256 hashed so PostgreSQL
//! `VARCHAR(255)` never overflows; coalescing acquires a PG tx advisory lock per
//! `(topic, dedup_key)` and filters `attempts = 0` so retrying rows are never clobbered.

use chrono::{Duration, Utc};
use marquee_db::{acquire_tx_advisory_locks, entities::outbox_events};
use marquee_domain::{OutboxEventId, OutboxState};
use sea_orm::sea_query::Expr;
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder, Set};
use sha2::{Digest, Sha256};

use super::types::OutboxEventInput;
use super::{
    MAX_OUTBOX_ATTEMPTS, MAX_OUTBOX_BACKOFF_SECS, MAX_OUTBOX_DEDUP_KEY_BYTES,
    OUTBOX_TOPIC_MEDIA_SERVER_REFRESH, OutboxDispatcher,
};

/// Trims an optional `dedup_key` and deterministically hashes keys longer than 255 bytes so
/// PostgreSQL `VARCHAR(255)` inserts never fail with SQLSTATE 22001.
pub(super) fn normalize_dedup_key(raw: Option<&str>) -> Option<String> {
    let trimmed = raw.map(str::trim).filter(|s| !s.is_empty())?;
    if trimmed.len() <= MAX_OUTBOX_DEDUP_KEY_BYTES {
        return Some(trimmed.to_string());
    }
    let digest = hex::encode(Sha256::digest(trimmed.as_bytes()));
    let mut prefix_len = 64.min(trimmed.len());
    while prefix_len > 0 && !trimmed.is_char_boundary(prefix_len) {
        prefix_len -= 1;
    }
    Some(format!("{}:sha256:{digest}", &trimmed[..prefix_len]))
}

impl OutboxDispatcher {
    /// Returns the canonical PostgreSQL transaction advisory lock key for coalescing an outbox
    /// event with `(topic, dedup_key)`. Callers that enqueue multiple debounced refresh events
    /// inside one `write_tx` should collect these keys, acquire them once up front via
    /// `acquire_tx_advisory_locks`, and call [`Self::enqueue_in_tx_debounced_unlocked`].
    pub fn dedup_lock_key(topic: &str, dedup_key: Option<&str>) -> Option<String> {
        let dk = normalize_dedup_key(dedup_key)?;
        Some(format!("outbox_dedup:{topic}:{dk}"))
    }

    pub async fn enqueue_in_tx(
        tx: &DatabaseTransaction,
        event: OutboxEventInput,
    ) -> Result<OutboxEventId, sea_orm::DbErr> {
        let now = Utc::now().fixed_offset();
        let payload_json = serde_json::to_string(&event.payload).unwrap_or_else(|_| "{}".to_string());
        let dedup_key = normalize_dedup_key(event.dedup_key.as_deref());

        // Only media-server refresh events coalesce on `(topic, dedup_key)`; non-refresh topics
        // always insert a fresh row so they must not acquire chained advisory locks mid-TX.
        if event.topic == OUTBOX_TOPIC_MEDIA_SERVER_REFRESH
            && let Some(ref dk) = dedup_key
        {
            let lock_key = format!("outbox_dedup:{}:{dk}", event.topic);
            acquire_tx_advisory_locks(tx, &[&lock_key]).await?;
        }

        // Coalesce pending media-server refreshes with the same dedup_key in-place and slide
        // `created_at` so rapid multi-episode season imports trigger a single refresh.
        if event.topic == OUTBOX_TOPIC_MEDIA_SERVER_REFRESH
            && let Some(ref dk) = dedup_key
            && let Some(existing) = outbox_events::Entity::find()
                .filter(outbox_events::Column::Topic.eq(&event.topic))
                .filter(outbox_events::Column::DedupKey.eq(dk.as_str()))
                .filter(outbox_events::Column::State.eq(OutboxState::Pending.as_str()))
                .filter(outbox_events::Column::Attempts.eq(0))
                .order_by_desc(outbox_events::Column::Id)
                .one(tx)
                .await?
        {
            let existing_id = existing.id;
            let res = outbox_events::Entity::update_many()
                .col_expr(
                    outbox_events::Column::PayloadJson,
                    Expr::value(payload_json.clone()),
                )
                .col_expr(outbox_events::Column::CreatedAt, Expr::value(now))
                .filter(outbox_events::Column::Id.eq(existing_id))
                .filter(outbox_events::Column::State.eq(OutboxState::Pending.as_str()))
                .filter(outbox_events::Column::Attempts.eq(0))
                .exec(tx)
                .await?;
            if res.rows_affected > 0 {
                return Ok(OutboxEventId::new(existing_id));
            }
        }

        let row = outbox_events::ActiveModel {
            topic: Set(event.topic),
            dedup_key: Set(dedup_key),
            payload_json: Set(payload_json),
            state: Set(OutboxState::Pending.as_str().to_string()),
            attempts: Set(0),
            next_attempt_at: Set(now),
            leased_until: Set(None),
            last_error: Set(None),
            created_at: Set(now),
            ..Default::default()
        }
        .insert(tx)
        .await?;
        Ok(OutboxEventId::new(row.id))
    }

    /// Enqueue an outbox event with a sliding debounce window (`debounce_secs`).
    /// Only coalesces fresh `pending` rows (`attempts = 0`) so backed-off retrying rows are
    /// never clobbered or prematurely dead-lettered.
    pub async fn enqueue_in_tx_debounced(
        tx: &DatabaseTransaction,
        event: OutboxEventInput,
        debounce_secs: i64,
    ) -> Result<OutboxEventId, sea_orm::DbErr> {
        if let Some(lock_key) = Self::dedup_lock_key(&event.topic, event.dedup_key.as_deref()) {
            acquire_tx_advisory_locks(tx, &[&lock_key]).await?;
        }
        Self::enqueue_in_tx_debounced_unlocked(tx, event, debounce_secs).await
    }

    /// Variant of [`Self::enqueue_in_tx_debounced`] for callers that already acquired the sorted
    /// batch of [`Self::dedup_lock_key`] advisory locks up front inside the same transaction.
    pub async fn enqueue_in_tx_debounced_unlocked(
        tx: &DatabaseTransaction,
        event: OutboxEventInput,
        debounce_secs: i64,
    ) -> Result<OutboxEventId, sea_orm::DbErr> {
        let now_utc = Utc::now();
        let now = now_utc.fixed_offset();
        let next_attempt_at = (now_utc + Duration::seconds(debounce_secs.max(0))).fixed_offset();
        let payload_json = serde_json::to_string(&event.payload).unwrap_or_else(|_| "{}".to_string());
        let dedup_key = normalize_dedup_key(event.dedup_key.as_deref());

        if let Some(ref dk) = dedup_key
            && let Some(existing) = outbox_events::Entity::find()
                .filter(outbox_events::Column::Topic.eq(&event.topic))
                .filter(outbox_events::Column::DedupKey.eq(dk.as_str()))
                .filter(outbox_events::Column::State.eq(OutboxState::Pending.as_str()))
                .filter(outbox_events::Column::Attempts.eq(0))
                .order_by_desc(outbox_events::Column::Id)
                .one(tx)
                .await?
        {
            let existing_id = existing.id;
            let res = outbox_events::Entity::update_many()
                .col_expr(
                    outbox_events::Column::PayloadJson,
                    Expr::value(payload_json.clone()),
                )
                .col_expr(
                    outbox_events::Column::NextAttemptAt,
                    Expr::value(next_attempt_at),
                )
                .col_expr(outbox_events::Column::CreatedAt, Expr::value(now))
                .filter(outbox_events::Column::Id.eq(existing_id))
                .filter(outbox_events::Column::State.eq(OutboxState::Pending.as_str()))
                .filter(outbox_events::Column::Attempts.eq(0))
                .exec(tx)
                .await?;
            if res.rows_affected > 0 {
                return Ok(OutboxEventId::new(existing_id));
            }
        }

        let row = outbox_events::ActiveModel {
            topic: Set(event.topic),
            dedup_key: Set(dedup_key),
            payload_json: Set(payload_json),
            state: Set(OutboxState::Pending.as_str().to_string()),
            attempts: Set(0),
            next_attempt_at: Set(next_attempt_at),
            leased_until: Set(None),
            last_error: Set(None),
            created_at: Set(now),
            ..Default::default()
        }
        .insert(tx)
        .await?;
        Ok(OutboxEventId::new(row.id))
    }

    /// Enqueue a targeted retry row for partial fan-out failures, honoring `Retry-After` delay
    /// and preserving `initial_attempts` so retries do not reset backoff to zero.
    pub async fn enqueue_retry_in_tx(
        tx: &DatabaseTransaction,
        event: OutboxEventInput,
        delay_secs: u64,
        initial_attempts: i32,
    ) -> Result<OutboxEventId, sea_orm::DbErr> {
        let now_utc = Utc::now();
        let now = now_utc.fixed_offset();
        let clamped_delay = i64::try_from(delay_secs)
            .unwrap_or(MAX_OUTBOX_BACKOFF_SECS)
            .clamp(1, MAX_OUTBOX_BACKOFF_SECS);
        let next_attempt_at = (now_utc + Duration::seconds(clamped_delay)).fixed_offset();
        let payload_json = serde_json::to_string(&event.payload).unwrap_or_else(|_| "{}".to_string());
        let dedup_key = normalize_dedup_key(event.dedup_key.as_deref());
        let attempts = initial_attempts.clamp(1, MAX_OUTBOX_ATTEMPTS - 1);

        let row = outbox_events::ActiveModel {
            topic: Set(event.topic),
            dedup_key: Set(dedup_key),
            payload_json: Set(payload_json),
            state: Set(OutboxState::Pending.as_str().to_string()),
            attempts: Set(attempts),
            next_attempt_at: Set(next_attempt_at),
            leased_until: Set(None),
            last_error: Set(None),
            created_at: Set(now),
            ..Default::default()
        }
        .insert(tx)
        .await?;
        Ok(OutboxEventId::new(row.id))
    }
}
