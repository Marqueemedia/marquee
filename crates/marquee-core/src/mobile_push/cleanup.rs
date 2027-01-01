//! Scheduled housekeeping job (`mobile_cleanup`) purging expired mobile push/pairing records.
//!
//! Owns [`MobileCleanupJobHandler`] and `MobilePushService::run_cleanup_with_cancel`.
//! Does *not* own session pruning (`iam::audit_jobs`) or job scheduling (`jobs::spec`).
//! Invariants: purges in 500-row batches honoring `CancellationToken`; scans stale push devices
//! via monotonic `id > cursor_id` pagination so active-session devices never cause infinite loops.

use std::collections::HashMap;

use async_trait::async_trait;
use chrono::{Duration, Utc};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use marquee_db::entities::{
    device_pairing_codes, sessions, user_live_activities, user_notifications, user_push_devices,
};

use crate::error::CoreError;
use crate::jobs::{JobContext, JobHandler};

use super::{MobileCleanupSummary, MobilePushService};

const CLEANUP_BATCH_SIZE: u64 = 500;
const PAIRING_CODE_GRACE_HOURS: i64 = 1;
const NOTIFICATION_RETENTION_DAYS: i64 = 30;
const STALE_DEVICE_DAYS: i64 = 90;

pub struct MobileCleanupJobHandler;

#[async_trait]
impl JobHandler for MobileCleanupJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        let summary = ctx
            .runtime
            .mobile_push
            .run_cleanup_with_cancel(&ctx.cancel)
            .await?;
        Ok(Some(json!({
            "deleted_pairing_codes": summary.deleted_pairing_codes,
            "deleted_live_activities": summary.deleted_live_activities,
            "deleted_notifications": summary.deleted_notifications,
            "deleted_stale_devices": summary.deleted_stale_devices,
            "message": format!(
                "Cleaned up {} pairing code(s), {} live activit(y/ies), {} notification(s), and {} stale push device(s)",
                summary.deleted_pairing_codes,
                summary.deleted_live_activities,
                summary.deleted_notifications,
                summary.deleted_stale_devices,
            ),
        })))
    }
}

impl MobilePushService {
    /// Purges expired pairing codes (>1h), expired live activities, notifications (>30d), and
    /// stale push devices (>90d idle with inactive linked sessions) in bounded 500-row batches.
    pub async fn run_cleanup_with_cancel(
        &self,
        cancel: &CancellationToken,
    ) -> Result<MobileCleanupSummary, CoreError> {
        let now = Utc::now();
        let pairing_cutoff = (now - Duration::hours(PAIRING_CODE_GRACE_HOURS)).fixed_offset();
        let activity_cutoff = now.fixed_offset();
        let notif_cutoff = (now - Duration::days(NOTIFICATION_RETENTION_DAYS)).fixed_offset();
        let device_cutoff = (now - Duration::days(STALE_DEVICE_DAYS)).fixed_offset();
        let mut summary = MobileCleanupSummary::default();

        // 1. Expired device_pairing_codes (>1h past expiry)
        loop {
            if cancel.is_cancelled() {
                return Ok(summary);
            }
            let (deleted, raw_len) = self
                .inner
                .db
                .write_tx_retry(|tx| {
                    Box::pin(async move {
                        let rows = device_pairing_codes::Entity::find()
                            .filter(device_pairing_codes::Column::ExpiresAt.lte(pairing_cutoff))
                            .order_by_asc(device_pairing_codes::Column::Id)
                            .limit(CLEANUP_BATCH_SIZE)
                            .all(tx)
                            .await?;
                        if rows.is_empty() {
                            return Ok::<(u64, usize), CoreError>((0, 0));
                        }
                        let raw_len = rows.len();
                        let ids: Vec<i64> = rows.into_iter().map(|r| r.id).collect();
                        let res = device_pairing_codes::Entity::delete_many()
                            .filter(device_pairing_codes::Column::Id.is_in(ids))
                            .exec(tx)
                            .await?;
                        Ok((res.rows_affected, raw_len))
                    })
                })
                .await?;
            summary.deleted_pairing_codes += deleted;
            if raw_len < CLEANUP_BATCH_SIZE as usize {
                break;
            }
        }

        // 2. Expired user_live_activities
        loop {
            if cancel.is_cancelled() {
                return Ok(summary);
            }
            let (deleted, raw_len) = self
                .inner
                .db
                .write_tx_retry(|tx| {
                    Box::pin(async move {
                        let rows = user_live_activities::Entity::find()
                            .filter(user_live_activities::Column::ExpiresAt.lte(activity_cutoff))
                            .order_by_asc(user_live_activities::Column::Id)
                            .limit(CLEANUP_BATCH_SIZE)
                            .all(tx)
                            .await?;
                        if rows.is_empty() {
                            return Ok::<(u64, usize), CoreError>((0, 0));
                        }
                        let raw_len = rows.len();
                        let ids: Vec<i64> = rows.into_iter().map(|r| r.id).collect();
                        let res = user_live_activities::Entity::delete_many()
                            .filter(user_live_activities::Column::Id.is_in(ids))
                            .exec(tx)
                            .await?;
                        Ok((res.rows_affected, raw_len))
                    })
                })
                .await?;
            summary.deleted_live_activities += deleted;
            if raw_len < CLEANUP_BATCH_SIZE as usize {
                break;
            }
        }

        // 3. Old user_notifications (>30d)
        loop {
            if cancel.is_cancelled() {
                return Ok(summary);
            }
            let (deleted, raw_len) = self
                .inner
                .db
                .write_tx_retry(|tx| {
                    Box::pin(async move {
                        let rows = user_notifications::Entity::find()
                            .filter(user_notifications::Column::CreatedAt.lte(notif_cutoff))
                            .order_by_asc(user_notifications::Column::Id)
                            .limit(CLEANUP_BATCH_SIZE)
                            .all(tx)
                            .await?;
                        if rows.is_empty() {
                            return Ok::<(u64, usize), CoreError>((0, 0));
                        }
                        let raw_len = rows.len();
                        let ids: Vec<i64> = rows.into_iter().map(|r| r.id).collect();
                        let res = user_notifications::Entity::delete_many()
                            .filter(user_notifications::Column::Id.is_in(ids))
                            .exec(tx)
                            .await?;
                        Ok((res.rows_affected, raw_len))
                    })
                })
                .await?;
            summary.deleted_notifications += deleted;
            if raw_len < CLEANUP_BATCH_SIZE as usize {
                break;
            }
        }

        // 4. Stale user_push_devices (>90d idle AND linked session inactive >90d), cursor-paged
        let mut cursor_id: i64 = 0;
        loop {
            if cancel.is_cancelled() {
                return Ok(summary);
            }
            let (deleted, next_cursor, raw_len) = self
                .inner
                .db
                .write_tx_retry(|tx| {
                    Box::pin(async move {
                        let rows = user_push_devices::Entity::find()
                            .filter(user_push_devices::Column::Id.gt(cursor_id))
                            .order_by_asc(user_push_devices::Column::Id)
                            .limit(CLEANUP_BATCH_SIZE)
                            .all(tx)
                            .await?;
                        if rows.is_empty() {
                            return Ok::<(u64, i64, usize), CoreError>((0, cursor_id, 0));
                        }
                        let raw_len = rows.len();
                        let next_cursor = rows.last().map(|r| r.id).unwrap_or(cursor_id);
                        let sids: Vec<String> =
                            rows.iter().map(|r| r.session_id.clone()).collect();
                        let sess_rows = sessions::Entity::find()
                            .filter(sessions::Column::Id.is_in(sids))
                            .all(tx)
                            .await?;
                        let sess_activity: HashMap<String, chrono::DateTime<chrono::FixedOffset>> =
                            sess_rows
                                .into_iter()
                                .map(|s| (s.id, s.last_seen_at.unwrap_or(s.created_at)))
                                .collect();
                        let stale_ids: Vec<i64> = rows
                            .into_iter()
                            .filter(|d| {
                                let dev_activity = d
                                    .last_delivered_at
                                    .map_or(d.updated_at, |ts| ts.max(d.updated_at));
                                let dev_idle = dev_activity <= device_cutoff;
                                let sess_idle = sess_activity
                                    .get(&d.session_id)
                                    .is_none_or(|ts| *ts <= device_cutoff);
                                dev_idle && sess_idle
                            })
                            .map(|d| d.id)
                            .collect();
                        if stale_ids.is_empty() {
                            return Ok((0, next_cursor, raw_len));
                        }
                        let res = user_push_devices::Entity::delete_many()
                            .filter(user_push_devices::Column::Id.is_in(stale_ids))
                            .exec(tx)
                            .await?;
                        Ok((res.rows_affected, next_cursor, raw_len))
                    })
                })
                .await?;
            summary.deleted_stale_devices += deleted;
            cursor_id = next_cursor;
            if raw_len < CLEANUP_BATCH_SIZE as usize {
                break;
            }
        }

        Ok(summary)
    }
}
