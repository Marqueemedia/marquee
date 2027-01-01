//! Tracked-download state transitions, failure blocklisting, and client cleanup helpers.
//!
//! Owns `transition_simple`, `fail_and_blocklist_tracked`, `try_remove_failed_from_client`,
//! `has_non_terminal_sibling_for_external_id`, and `heartbeat_and_release_claims`.
//! Does *not* own poll orchestration (`cycle`) or file import logic (`import_exec`).
//! Invariants: state updates use optimistic compare-and-swap on `tracked_downloads.state`;
//! failed-download client removal respects `read_only_mode`, `remove_failed`, and sibling downloads.

use std::collections::HashSet;

use chrono::{Duration, Utc};
use marquee_db::PgLockExt;
use marquee_db::entities::{
    active_download_claims, activity_history, download_blocklist, download_clients, episodes,
    tracked_downloads, version_targets,
};
use marquee_domain::{
    ActivityEventType, DownloadClientType, DownloadEvent, DownloadState, EpisodeId, MediaItemId,
    TrackedDownloadId, VersionTargetId,
};
use marquee_integrations::downloads::DownloadClient;
use marquee_integrations::http::redact_secrets_in_text;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QuerySelect, Set};
use serde_json::json;

use crate::acquisition::AcquisitionService;
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::media_fs::OUTBOX_TOPIC_NOTIFICATION_DISPATCH;
use crate::outbox::{OutboxDispatcher, OutboxEventInput};

use super::{CdhCycleSummary, CdhFallbackSearchSpec, external_ids_match, load_tracked_episodes_map};

const UNPACK_WAIT_WINDOW_MINS: i64 = 45;
const MAX_FALLBACK_RETRIES_PER_WINDOW: usize = 3;
const FALLBACK_RETRY_WINDOW_HOURS: i64 = 2;
pub(super) const UNPACK_WAIT_STATUS_PREFIX: &str =
    "Download still unpacking or writing partial files (.part / .!qB / _UNPACK_ / .tmp / .!ut)";

/// Resolves `(season_number, episode_number)` scope for follow-up searches over a set of episode IDs.
/// Single episode -> `(Some(s), Some(e))`; multiple episodes in one season -> `(Some(s), None)`; else `(None, None)`.
pub(in crate::acquisition) async fn resolve_search_scope_for_episodes(
    conn: &sea_orm::DatabaseConnection,
    ep_ids: &[EpisodeId],
) -> (Option<i32>, Option<i32>) {
    if ep_ids.len() == 1 {
        match episodes::Entity::find_by_id(ep_ids[0].as_i64())
            .one(conn)
            .await
        {
            Ok(Some(ep)) => (Some(ep.season_number), Some(ep.episode_number)),
            _ => (None, None),
        }
    } else if ep_ids.len() > 1 {
        let raw_ids: Vec<i64> = ep_ids.iter().map(|e| e.as_i64()).collect();
        let mut seasons: HashSet<i32> = HashSet::new();
        let mut query_ok = true;
        for chunk in raw_ids.chunks(500) {
            match episodes::Entity::find()
                .filter(episodes::Column::Id.is_in(chunk.to_vec()))
                .all(conn)
                .await
            {
                Ok(rows) => {
                    for ep in rows {
                        seasons.insert(ep.season_number);
                    }
                }
                Err(_) => {
                    query_ok = false;
                    break;
                }
            }
        }
        if query_ok && seasons.len() == 1 {
            (seasons.into_iter().next(), None)
        } else {
            (None, None)
        }
    } else {
        (None, None)
    }
}

impl AcquisitionService {
    /// Checks whether any other non-terminal tracked download on `client_id` shares `ext_id`,
    /// using client-aware matching (BitTorrent v2 64/40-char hashes and Blackhole stems).
    pub(super) async fn has_non_terminal_sibling_for_external_id(
        &self,
        td_id: i64,
        client_id: i64,
        client_type: Option<DownloadClientType>,
        ext_id: &str,
    ) -> Result<bool, CoreError> {
        let ext_trimmed = ext_id.trim();
        if ext_trimmed.is_empty() {
            return Ok(false);
        }
        let conn = self.db.read().conn();
        let sibling_ext_ids: Vec<Option<String>> = tracked_downloads::Entity::find()
            .select_only()
            .column(tracked_downloads::Column::ExternalId)
            .filter(tracked_downloads::Column::ClientId.eq(client_id))
            .filter(tracked_downloads::Column::Id.ne(td_id))
            .filter(tracked_downloads::Column::State.is_not_in([
                "imported",
                "failed",
                "removed",
                "cancelled",
            ]))
            .filter(tracked_downloads::Column::ExternalId.is_not_null())
            .into_tuple()
            .all(conn)
            .await?;
        Ok(sibling_ext_ids.iter().any(|opt| {
            opt.as_deref()
                .is_some_and(|e| external_ids_match(client_type, ext_trimmed, e))
        }))
    }

    /// Removes a failed download from the download client when `remove_failed` is enabled,
    /// Read-Only Safe Mode is off, and no other non-terminal tracked download shares `ext_id`.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::acquisition) async fn try_remove_failed_from_client(
        &self,
        td_id: i64,
        client_row: &download_clients::Model,
        ext_id: &str,
        live_ext_id: &str,
        delete_files: bool,
        read_only_mode: bool,
        existing_adapter: Option<&dyn DownloadClient>,
    ) {
        if read_only_mode || !client_row.remove_failed {
            return;
        }
        let client_type = client_row.client_type.parse::<DownloadClientType>().ok();
        if self
            .has_non_terminal_sibling_for_external_id(td_id, client_row.id, client_type, ext_id)
            .await
            .unwrap_or(true)
        {
            return;
        }
        if let Some(adapter) = existing_adapter {
            let _ = adapter.remove(live_ext_id, delete_files).await;
        } else if let Ok(adapter) = self.build_client_adapter(client_row) {
            let _ = adapter.remove(live_ext_id, delete_files).await;
        }
    }

    /// Releases per-episode download claims for an imported file and refreshes
    /// `tracked_downloads.updated_at` so long multi-file imports are never reaped as stuck.
    pub(super) async fn heartbeat_and_release_claims(
        &self,
        td_id: i64,
        importing_state: DownloadState,
        claim_keys: Vec<String>,
    ) {
        let heartbeat_now = Utc::now().fixed_offset();
        let _ = self
            .db
            .write_tx_retry(|tx| {
                let claim_keys = claim_keys.clone();
                Box::pin(async move {
                    // Canonical PG lock order: update `tracked_downloads` BEFORE deleting
                    // `active_download_claims` (matches `catalog::merge` to avoid AB/BA deadlocks).
                    tracked_downloads::Entity::update_many()
                        .col_expr(
                            tracked_downloads::Column::UpdatedAt,
                            sea_orm::sea_query::Expr::value(heartbeat_now),
                        )
                        .filter(tracked_downloads::Column::Id.eq(td_id))
                        .filter(tracked_downloads::Column::State.eq(importing_state.as_str()))
                        .exec(tx)
                        .await?;
                    for chunk in claim_keys.chunks(500) {
                        active_download_claims::Entity::delete_many()
                            .filter(active_download_claims::Column::TrackedDownloadId.eq(td_id))
                            .filter(active_download_claims::Column::ClaimKey.is_in(chunk.to_vec()))
                            .exec(tx)
                            .await?;
                    }
                    Ok::<_, CoreError>(())
                })
            })
            .await;
    }

    pub(super) async fn mark_needs_manual(
        &self,
        td_id: i64,
        importing_state: DownloadState,
        reason: &str,
        summary: &mut CdhCycleSummary,
    ) -> Result<(), CoreError> {
        let manual = importing_state
            .transition(DownloadEvent::ImportNeedsManual)
            .unwrap_or(DownloadState::NeedsManualImport);
        let _ = self
            .transition_simple(td_id, importing_state, manual, Some(reason), None)
            .await?;
        summary.needs_manual += 1;
        Ok(())
    }

    pub(super) async fn transition_simple(
        &self,
        td_id: i64,
        expected_state: DownloadState,
        next_state: DownloadState,
        status_message: Option<&str>,
        imported_at: Option<chrono::DateTime<Utc>>,
    ) -> Result<bool, CoreError> {
        self.transition_simple_with_outbox(
            td_id,
            expected_state,
            next_state,
            status_message,
            imported_at,
            None,
        )
        .await
    }

    pub(super) async fn transition_simple_with_outbox(
        &self,
        td_id: i64,
        expected_state: DownloadState,
        next_state: DownloadState,
        status_message: Option<&str>,
        imported_at: Option<chrono::DateTime<Utc>>,
        outbox_event: Option<OutboxEventInput>,
    ) -> Result<bool, CoreError> {
        let now = Utc::now().fixed_offset();
        let release_claim = !next_state.holds_active_claim();
        let msg = status_message.map(str::to_string);
        self.db
            .write_tx(|tx| {
                let msg = msg.clone();
                let outbox_event = outbox_event.clone();
                Box::pin(async move {
                    let mut upd = tracked_downloads::Entity::update_many()
                        .col_expr(
                            tracked_downloads::Column::State,
                            sea_orm::sea_query::Expr::value(next_state.as_str()),
                        )
                        .col_expr(
                            tracked_downloads::Column::UpdatedAt,
                            sea_orm::sea_query::Expr::value(now),
                        );
                    if let Some(m) = msg {
                        upd = upd.col_expr(
                            tracked_downloads::Column::StatusMessage,
                            sea_orm::sea_query::Expr::value(m),
                        );
                    }
                    if let Some(imp) = imported_at {
                        upd = upd.col_expr(
                            tracked_downloads::Column::ImportedAt,
                            sea_orm::sea_query::Expr::value(Some(imp.fixed_offset())),
                        );
                    }
                    if release_claim && next_state != DownloadState::ImportedSeeding {
                        upd = upd.col_expr(
                            tracked_downloads::Column::FatalTrackerErrorSince,
                            sea_orm::sea_query::Expr::value(
                                Option::<chrono::DateTime<chrono::FixedOffset>>::None,
                            ),
                        );
                    }
                    let res = upd
                        .filter(tracked_downloads::Column::Id.eq(td_id))
                        .filter(tracked_downloads::Column::State.eq(expected_state.as_str()))
                        .exec(tx)
                        .await?;
                    if res.rows_affected == 0 {
                        return Ok::<_, CoreError>(false);
                    }
                    if release_claim {
                        active_download_claims::Entity::delete_many()
                            .filter(active_download_claims::Column::TrackedDownloadId.eq(td_id))
                            .exec(tx)
                            .await?;
                    }
                    if let Some(ev) = outbox_event {
                        OutboxDispatcher::enqueue_in_tx(tx, ev).await?;
                    }
                    Ok::<_, CoreError>(true)
                })
            })
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn fail_and_blocklist_tracked(
        &self,
        td: &tracked_downloads::Model,
        expected_state: DownloadState,
        client_row: &download_clients::Model,
        next_state: DownloadState,
        reason: &str,
        history_event: ActivityEventType,
        auto_blocklist: bool,
    ) -> Result<bool, CoreError> {
        let td_id = td.id;
        let peek_target_id = td.version_target_id;
        let now = Utc::now().fixed_offset();
        let reason_owned = redact_secrets_in_text(reason);
        let client_name = client_row.name.clone();
        let (updated, ep_ids) = self
            .db
            .write_tx_retry(|tx| {
                let reason_owned = reason_owned.clone();
                let client_name = client_name.clone();
                Box::pin(async move {
                    // Canonical PG lock order: version_targets (SHARE) -> tracked_downloads (UPDATE).
                    if let Some(vt_id) = peek_target_id {
                        let _ = version_targets::Entity::find_by_id(vt_id)
                            .lock_shared_pg(tx)
                            .one(tx)
                            .await?;
                    }
                    let Some(live_td) = tracked_downloads::Entity::find_by_id(td_id)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Ok::<_, CoreError>((false, Vec::new()));
                    };
                    if live_td.state != expected_state.as_str() {
                        return Ok::<_, CoreError>((false, Vec::new()));
                    }
                    let mut active: tracked_downloads::ActiveModel = live_td.into();
                    active.state = Set(next_state.as_str().to_string());
                    active.status_message = Set(Some(reason_owned.clone()));
                    active.updated_at = Set(now);
                    let row = active.update(tx).await?;
                    active_download_claims::Entity::delete_many()
                        .filter(active_download_claims::Column::TrackedDownloadId.eq(td_id))
                        .exec(tx)
                        .await?;

                    let ep_ids =
                        crate::acquisition::history::episodes::load_tracked_download_episode_ids_tx(
                            tx, td_id,
                        )
                        .await?;
                    if auto_blocklist {
                        if let Some(existing_id) =
                            crate::acquisition::history::find_existing_blocklist_id_tx(
                                tx,
                                row.media_item_id,
                                &row.release_title,
                                row.external_id.as_deref(),
                            )
                            .await?
                        {
                            crate::acquisition::history::episodes::record_blocklist_episodes_tx(
                                tx,
                                existing_id.as_i64(),
                                &ep_ids,
                            )
                            .await?;
                        } else {
                            let bl = download_blocklist::ActiveModel {
                                media_item_id: Set(row.media_item_id),
                                indexer_name: Set(row.indexer_name.clone()),
                                protocol: Set(row.protocol.clone()),
                                release_title: Set(row.release_title.clone()),
                                download_id: Set(row.external_id.clone()),
                                reason: Set(reason_owned.clone()),
                                created_at: Set(now),
                                ..Default::default()
                            }
                            .insert(tx)
                            .await?;
                            crate::acquisition::history::episodes::record_blocklist_episodes_tx(
                                tx, bl.id, &ep_ids,
                            )
                            .await?;
                        }
                    }

                    let hist = activity_history::ActiveModel {
                        event_type: Set(history_event.as_str().to_string()),
                        media_item_id: Set(row.media_item_id),
                        version_target_id: Set(row.version_target_id),
                        episode_id: Set(ep_ids.first().copied()),
                        tracked_download_id: Set(Some(td_id)),
                        source_title: Set(row.release_title.clone()),
                        quality: Set(row.quality.clone()),
                        custom_format_score: Set(row.custom_format_score),
                        protocol: Set(Some(row.protocol.clone())),
                        indexer_name: Set(row.indexer_name.clone()),
                        download_client_name: Set(Some(client_name.clone())),
                        details_json: Set(json!({ "reason": reason_owned }).to_string()),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    crate::acquisition::history::episodes::record_activity_history_episodes_tx(
                        tx, hist.id, &ep_ids,
                    )
                    .await?;

                    if next_state == DownloadState::Failed {
                        OutboxDispatcher::enqueue_in_tx(
                            tx,
                            OutboxEventInput {
                                topic: OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string(),
                                dedup_key: Some(format!("download_failed:{td_id}")),
                                payload: json!({
                                    "event": "download_failed",
                                    "media_item_id": row.media_item_id.map(MediaItemId::new),
                                    "version_target_id": row.version_target_id.map(VersionTargetId::new),
                                    "tracked_download_id": TrackedDownloadId::new(td_id),
                                    "title": row.release_title,
                                    "release_title": row.release_title,
                                    "quality": row.quality,
                                    "protocol": row.protocol,
                                    "indexer": row.indexer_name,
                                    "client": client_name,
                                    "message": format!("Download failed ({}): {}", row.release_title, reason_owned),
                                    "reason": reason_owned,
                                }),
                            },
                        )
                        .await?;
                        let _ = crate::mobile_push::enqueue_mobile_notification_for_permission_tx(
                            tx,
                            "queue.view",
                            &crate::mobile_push::MobileNotificationInput {
                                category: "download_failed".to_string(),
                                title: format!("Download Failed: {}", row.release_title),
                                body: reason_owned.clone(),
                                deep_link: Some("marquee://queue".to_string()),
                                metadata: crate::mobile_push::MobileNotificationMetadata {
                                    media_item_id: row.media_item_id.map(|id| id.to_string()),
                                    version_target_id: row.version_target_id.map(|id| id.to_string()),
                                    actions: vec!["open_queue".to_string()],
                                    ..Default::default()
                                },
                            },
                        )
                        .await?;
                    }
                    Ok::<_, CoreError>((true, ep_ids))
                })
            })
            .await?;

        if updated {
            self.events.publish(DomainEvent::DownloadFailed {
                tracked_download_id: TrackedDownloadId::new(td_id),
                media_item_id: td.media_item_id.map(MediaItemId::new),
                title: td.release_title.clone(),
                reason: reason_owned,
            });
            if next_state == DownloadState::Failed
                && let Some(vt_id) = td.version_target_id
                && let Some(ref mp) = self.mobile_push
            {
                let la_eps: Vec<EpisodeId> = ep_ids.iter().copied().map(EpisodeId::new).collect();
                let _ = mp
                    .enqueue_progress_updates(
                        VersionTargetId::new(vt_id),
                        &la_eps,
                        marquee_integrations::mobile_push::LiveActivityStage::Failed,
                        0,
                        None,
                    )
                    .await;
            }
        }
        Ok(updated)
    }

    /// Waits up to `UNPACK_WAIT_WINDOW_MINS` (45m) while active unpack markers exist without
    /// incrementing `retry_count`. On first detection, stamps `status_message` and `updated_at`
    /// once; on subsequent cycles, preserves `updated_at` so elapsed time measures from the
    /// first-seen unpack timestamp, escalating to `NeedsManualImport` only once 45m elapse.
    pub(super) async fn record_unpack_wait(
        &self,
        td: &tracked_downloads::Model,
        cur_state: DownloadState,
        summary: &mut CdhCycleSummary,
    ) -> Result<bool, CoreError> {
        let already_waiting = td
            .status_message
            .as_deref()
            .is_some_and(|m| m.starts_with(UNPACK_WAIT_STATUS_PREFIX));

        if !already_waiting {
            let td_id = td.id;
            let now = Utc::now().fixed_offset();
            let updated = self
                .db
                .write_tx(|tx| {
                    Box::pin(async move {
                        let res = tracked_downloads::Entity::update_many()
                            .col_expr(
                                tracked_downloads::Column::StatusMessage,
                                sea_orm::sea_query::Expr::value(UNPACK_WAIT_STATUS_PREFIX),
                            )
                            .col_expr(
                                tracked_downloads::Column::UpdatedAt,
                                sea_orm::sea_query::Expr::value(now),
                            )
                            .filter(tracked_downloads::Column::Id.eq(td_id))
                            .filter(tracked_downloads::Column::State.eq(cur_state.as_str()))
                            .exec(tx)
                            .await?;
                        Ok::<_, CoreError>(res.rows_affected > 0)
                    })
                })
                .await?;
            return Ok(updated);
        }

        let elapsed = Utc::now() - td.updated_at.with_timezone(&Utc);
        if elapsed < Duration::minutes(UNPACK_WAIT_WINDOW_MINS) {
            return Ok(false);
        }

        let Ok(next_state) = cur_state.transition(DownloadEvent::ImportNeedsManual) else {
            return Ok(false);
        };
        let timeout_msg = format!(
            "Download remained unpacking or writing partial files for over {UNPACK_WAIT_WINDOW_MINS} minutes"
        );
        let transitioned = self
            .transition_simple(td.id, cur_state, next_state, Some(&timeout_msg), None)
            .await?;
        if transitioned {
            summary.needs_manual += 1;
        }
        Ok(transitioned)
    }

    pub(super) async fn record_import_retry(
        &self,
        td: &tracked_downloads::Model,
        cur_state: DownloadState,
        msg: &str,
    ) -> Result<bool, CoreError> {
        const MAX_IMPORT_RETRIES: i32 = 3;
        let next_retry = td.retry_count.saturating_add(1);
        let reached_max = next_retry >= MAX_IMPORT_RETRIES;
        let now = Utc::now().fixed_offset();
        let td_id = td.id;
        let msg_owned = msg.to_string();

        if reached_max {
            let Ok(next_state) = cur_state.transition(DownloadEvent::ImportNeedsManual) else {
                return Ok(false);
            };
            self.db
                .write_tx(|tx| {
                    let msg_owned = msg_owned.clone();
                    Box::pin(async move {
                        let res = tracked_downloads::Entity::update_many()
                            .col_expr(
                                tracked_downloads::Column::RetryCount,
                                sea_orm::sea_query::Expr::value(next_retry),
                            )
                            .col_expr(
                                tracked_downloads::Column::State,
                                sea_orm::sea_query::Expr::value(next_state.as_str()),
                            )
                            .col_expr(
                                tracked_downloads::Column::StatusMessage,
                                sea_orm::sea_query::Expr::value(msg_owned),
                            )
                            .col_expr(
                                tracked_downloads::Column::UpdatedAt,
                                sea_orm::sea_query::Expr::value(now),
                            )
                            .filter(tracked_downloads::Column::Id.eq(td_id))
                            .filter(tracked_downloads::Column::State.eq(cur_state.as_str()))
                            .exec(tx)
                            .await?;
                        Ok::<_, CoreError>(res.rows_affected > 0)
                    })
                })
                .await
        } else {
            self.db
                .write_tx(|tx| {
                    let msg_owned = msg_owned.clone();
                    Box::pin(async move {
                        tracked_downloads::Entity::update_many()
                            .col_expr(
                                tracked_downloads::Column::RetryCount,
                                sea_orm::sea_query::Expr::value(next_retry),
                            )
                            .col_expr(
                                tracked_downloads::Column::StatusMessage,
                                sea_orm::sea_query::Expr::value(msg_owned),
                            )
                            .col_expr(
                                tracked_downloads::Column::UpdatedAt,
                                sea_orm::sea_query::Expr::value(now),
                            )
                            .filter(tracked_downloads::Column::Id.eq(td_id))
                            .filter(tracked_downloads::Column::State.eq(cur_state.as_str()))
                            .exec(tx)
                            .await?;
                        Ok::<_, CoreError>(())
                    })
                })
                .await?;
            Ok(false)
        }
    }

    pub(super) async fn set_fatal_tracker_error_since(
        &self,
        td_id: i64,
        fatal_tracker_error_since: Option<chrono::DateTime<Utc>>,
    ) -> Result<(), CoreError> {
        let now = Utc::now().fixed_offset();
        let val = fatal_tracker_error_since.map(|dt| dt.fixed_offset());
        let require_imported_seeding = val.is_some();
        self.db
            .write_tx_retry(|tx| {
                Box::pin(async move {
                    let mut query = tracked_downloads::Entity::update_many()
                        .col_expr(
                            tracked_downloads::Column::FatalTrackerErrorSince,
                            sea_orm::sea_query::Expr::value(val),
                        )
                        .col_expr(
                            tracked_downloads::Column::UpdatedAt,
                            sea_orm::sea_query::Expr::value(now),
                        )
                        .filter(tracked_downloads::Column::Id.eq(td_id));
                    if require_imported_seeding {
                        query = query.filter(
                            tracked_downloads::Column::State
                                .eq(DownloadState::ImportedSeeding.as_str()),
                        );
                    }
                    query.exec(tx).await?;
                    Ok::<_, CoreError>(())
                })
            })
            .await
    }

    pub(super) async fn set_stalled_since(
        &self,
        td_id: i64,
        stalled_since: Option<chrono::DateTime<Utc>>,
    ) -> Result<(), CoreError> {
        let now = Utc::now().fixed_offset();
        let val = stalled_since.map(|dt| dt.fixed_offset());
        self.db
            .write_tx(|tx| {
                Box::pin(async move {
                    tracked_downloads::Entity::update_many()
                        .col_expr(
                            tracked_downloads::Column::StalledSince,
                            sea_orm::sea_query::Expr::value(val),
                        )
                        .col_expr(
                            tracked_downloads::Column::UpdatedAt,
                            sea_orm::sea_query::Expr::value(now),
                        )
                        .filter(tracked_downloads::Column::Id.eq(td_id))
                        .exec(tx)
                        .await?;
                    Ok::<_, CoreError>(())
                })
            })
            .await
    }

    /// Atomically claims `fallback_triggered` on `td`, enforces a rolling cap of 3 automatic
    /// fallback retries per `(version_target_id, episode_set)` within 2 hours, and appends a
    /// scoped search spec to `summary.fallback_searches` for `CdhJobHandler` to enqueue on
    /// `QueueClass::ExternalApi`.
    pub(super) async fn queue_fallback_search_if_eligible(
        &self,
        td: &tracked_downloads::Model,
        td_eps: &[EpisodeId],
        summary: &mut CdhCycleSummary,
    ) -> bool {
        if td.fallback_triggered {
            return false;
        }
        let Some(target_id) = td.version_target_id else {
            return false;
        };
        let td_id = td.id;
        let now_utc = Utc::now();
        let now = now_utc.fixed_offset();
        let cutoff = (now_utc - Duration::hours(FALLBACK_RETRY_WINDOW_HOURS)).fixed_offset();

        let prior_failed_rows = tracked_downloads::Entity::find()
            .filter(tracked_downloads::Column::VersionTargetId.eq(target_id))
            .filter(tracked_downloads::Column::Id.ne(td_id))
            .filter(tracked_downloads::Column::State.eq(DownloadState::Failed.as_str()))
            .filter(tracked_downloads::Column::FallbackTriggered.eq(true))
            .filter(tracked_downloads::Column::UpdatedAt.gte(cutoff))
            .all(self.db.read().conn())
            .await
            .unwrap_or_default();

        let recent_count = if td_eps.is_empty() {
            prior_failed_rows.len()
        } else {
            let want_eps: HashSet<i64> = td_eps.iter().map(|e| e.as_i64()).collect();
            let ep_map = load_tracked_episodes_map(self.db.read().conn(), &prior_failed_rows)
                .await
                .unwrap_or_default();
            prior_failed_rows
                .iter()
                .filter(|row| match ep_map.get(&row.id) {
                    Some(eps) if !eps.is_empty() => {
                        eps.iter().any(|e| want_eps.contains(&e.as_i64()))
                    }
                    _ => true,
                })
                .count()
        };

        if recent_count >= MAX_FALLBACK_RETRIES_PER_WINDOW {
            tracing::warn!(
                tracked_download_id = td_id,
                target_id,
                recent_count,
                window_hours = FALLBACK_RETRY_WINDOW_HOURS,
                "CDH suppressing automatic fallback search after reaching rolling retry cap"
            );
            return false;
        }

        let (season, episode) =
            resolve_search_scope_for_episodes(self.db.read().conn(), td_eps).await;
        let spec = CdhFallbackSearchSpec {
            version_target_id: VersionTargetId::new(target_id),
            season,
            episode,
        };
        if summary.fallback_searches.contains(&spec) {
            return false;
        }

        let claimed = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let res = tracked_downloads::Entity::update_many()
                        .col_expr(
                            tracked_downloads::Column::FallbackTriggered,
                            sea_orm::sea_query::Expr::value(true),
                        )
                        .col_expr(
                            tracked_downloads::Column::UpdatedAt,
                            sea_orm::sea_query::Expr::value(now),
                        )
                        .filter(tracked_downloads::Column::Id.eq(td_id))
                        .filter(tracked_downloads::Column::FallbackTriggered.eq(false))
                        .exec(tx)
                        .await?;
                    Ok::<_, CoreError>(res.rows_affected == 1)
                })
            })
            .await
            .unwrap_or(false);
        if !claimed {
            return false;
        }

        summary.fallback_searches.push(spec);
        true
    }
}
