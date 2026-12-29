//! Indexer health telemetry, backoff calculation, and manual health reset mutations.
//!
//! Owns `reset_indexer_health` and `record_indexer_outcome` on `AcquisitionService`.
//! Does *not* own indexer CRUD (`indexers::mod`) or live capability probing (`indexers::probe`).
//! Invariants: locks the `indexers` row with `lock_exclusive_pg(tx)` to prevent lost counter
//! updates under PostgreSQL `READ COMMITTED`, redacts secrets, and caps `last_error` to 1000 chars.

use chrono::{Duration, Utc};
use marquee_db::PgLockExt;
use marquee_db::entities::indexers;
use marquee_domain::IndexerId;
use marquee_integrations::http::redact_secrets_in_text;
use sea_orm::{ActiveModelTrait, EntityTrait, Set};

use crate::error::CoreError;

use super::super::AcquisitionService;
use super::super::types::IndexerView;

const MAX_LAST_ERROR_CHARS: usize = 1000;

fn sanitize_last_error(raw: String) -> String {
    let redacted = redact_secrets_in_text(&raw);
    if redacted.chars().count() > MAX_LAST_ERROR_CHARS {
        redacted.chars().take(MAX_LAST_ERROR_CHARS).collect()
    } else {
        redacted
    }
}

impl AcquisitionService {
    pub async fn reset_indexer_health(&self, id: IndexerId) -> Result<IndexerView, CoreError> {
        self.db
            .write_tx(|tx| {
                Box::pin(async move {
                    let Some(existing) = indexers::Entity::find_by_id(id.as_i64())
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Indexer {} not found",
                            id.as_i64()
                        )));
                    };
                    let mut active: indexers::ActiveModel = existing.into();
                    active.consecutive_failures = Set(0);
                    active.last_error = Set(None);
                    active.backoff_until = Set(None);
                    active.update(tx).await?;
                    Ok::<_, CoreError>(())
                })
            })
            .await?;
        self.get_indexer(id).await
    }

    pub(crate) async fn record_indexer_outcome(
        &self,
        indexer_id: i64,
        ok: bool,
        latency_ms: i32,
        err: Option<String>,
        retry_after_secs: Option<u64>,
        is_local_throttle: bool,
    ) {
        let now = Utc::now();
        let now_fixed = now.fixed_offset();
        let err = err.map(sanitize_last_error);
        if let Err(db_err) = self
            .db
            .write_tx(|tx| {
                let err = err.clone();
                Box::pin(async move {
                    let Some(row) = indexers::Entity::find_by_id(indexer_id)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Ok::<_, CoreError>(());
                    };
                    let prev_q = row.total_queries.max(0);
                    let new_q = prev_q.saturating_add(1);
                    let prev_avg = i64::from(row.avg_response_ms.max(0));
                    let new_avg = ((prev_avg * prev_q + i64::from(latency_ms.max(0))) / new_q)
                        .clamp(0, i64::from(i32::MAX)) as i32;

                    let mut active: indexers::ActiveModel = row.clone().into();
                    active.total_queries = Set(new_q);
                    active.avg_response_ms = Set(new_avg);
                    active.last_checked_at = Set(Some(now_fixed));
                    if ok {
                        active.consecutive_failures = Set(0);
                        active.last_error = Set(None);
                        active.backoff_until = Set(None);
                    } else if is_local_throttle {
                        active.last_error = Set(err);
                    } else {
                        let new_cf = row.consecutive_failures.saturating_add(1);
                        active.total_failures = Set(row.total_failures.saturating_add(1));
                        active.consecutive_failures = Set(new_cf);
                        active.last_error = Set(err);
                        if let Some(ra) = retry_after_secs {
                            let secs = i64::try_from(ra.clamp(1, 3600)).unwrap_or(60);
                            active.backoff_until =
                                Set(Some((now + Duration::seconds(secs)).fixed_offset()));
                        } else if new_cf >= 2 {
                            let shift = u32::try_from(new_cf - 2).unwrap_or(10).min(6);
                            let backoff_secs = (60i64.saturating_mul(1i64 << shift)).min(3600);
                            active.backoff_until =
                                Set(Some((now + Duration::seconds(backoff_secs)).fixed_offset()));
                        }
                    }
                    active.update(tx).await?;
                    Ok::<_, CoreError>(())
                })
            })
            .await
        {
            tracing::warn!(
                indexer_id,
                error = %db_err,
                "Failed to persist indexer outcome telemetry"
            );
        }
    }
}
