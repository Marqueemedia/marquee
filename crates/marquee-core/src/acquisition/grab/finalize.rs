//! Post-submission database finalization for release grabs.
//!
//! Owns `finalize_grab_success` (transitioning `submitting -> queued`, recording `Grabbed`
//! history, enqueueing notifications, and superseding overlapping delayed grabs) and
//! `finalize_grab_failure` (marking `failed`, releasing `active_download_claims`, publishing
//! failure events). Does *not* call download clients (`grab::submit`).
//! Invariants: uses `write_tx_retry`, enforces canonical PG lock order
//! (`download_clients -> version_targets -> tracked_downloads -> sorted pending_delayed_grabs`),
//! CAS-guards both transitions on `state == 'submitting'`, reads live FKs for history inserts,
//! and preserves `submitting` + claims on non-conflict DB errors after client acceptance.

use std::collections::HashMap;

use chrono::Utc;
use marquee_db::PgLockExt;
use marquee_db::entities::{
    active_download_claims, activity_history, download_clients, pending_delayed_grab_episodes,
    pending_delayed_grabs, tracked_downloads, version_targets,
};
use marquee_domain::{
    ActivityEventType, DelayedGrabState, DownloadEvent, DownloadProtocol, DownloadState, EpisodeId,
    MediaItemId, TrackedDownloadId, VersionTargetId,
};
use marquee_integrations::http::redact_secrets_in_text;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use serde_json::json;

use crate::acquisition::history::episodes::{
    load_tracked_download_episode_ids_tx, record_activity_history_episodes_tx,
};
use crate::error::{CoreError, is_unique_violation};
use crate::events::DomainEvent;
use crate::media_fs::OUTBOX_TOPIC_NOTIFICATION_DISPATCH;
use crate::outbox::{OutboxDispatcher, OutboxEventInput};

use super::super::{AcquisitionService, SQL_IN_CHUNK_SIZE};
use super::types::{TrackedDownloadView, model_to_tracked_view};
use super::validation::episodes_overlap;

#[derive(Debug)]
enum FinalizeSuccessErr {
    DuplicateExternalId(CoreError),
    StateChanged(CoreError),
    Other(CoreError),
}

impl From<sea_orm::DbErr> for FinalizeSuccessErr {
    fn from(err: sea_orm::DbErr) -> Self {
        Self::Other(CoreError::from(err))
    }
}

impl From<CoreError> for FinalizeSuccessErr {
    fn from(err: CoreError) -> Self {
        Self::Other(err)
    }
}

pub(super) struct GrabFinalizeContext {
    pub tracked_id: i64,
    pub client_id: i64,
    pub client_name: String,
    pub category: String,
    pub item_id: i64,
    pub item_title: String,
    pub target_id: i64,
    pub release_title: String,
    pub effective_quality: String,
    pub custom_format_score: Option<i32>,
    pub size_bytes: Option<i64>,
    pub protocol: DownloadProtocol,
    pub indexer_name: Option<String>,
    pub source_pending_grab_id: Option<i64>,
}

impl AcquisitionService {
    pub(super) async fn finalize_grab_success(
        &self,
        ctx: &GrabFinalizeContext,
        ext_id: Option<String>,
    ) -> Result<TrackedDownloadView, CoreError> {
        let finalize_now = Utc::now().fixed_offset();
        let next_state = DownloadState::Submitting
            .transition(DownloadEvent::Submitted)
            .map_err(|e| CoreError::Internal(e.into()))?;

        let update_res = self
            .db
            .write_tx_retry(|tx| {
                let ext_id = ext_id.clone();
                let client_id = ctx.client_id;
                let client_name = ctx.client_name.clone();
                let category = ctx.category.clone();
                let release_title = ctx.release_title.clone();
                let effective_quality = ctx.effective_quality.clone();
                let indexer_name = ctx.indexer_name.clone();
                let item_title = ctx.item_title.clone();
                let tracked_id = ctx.tracked_id;
                let target_id = ctx.target_id;
                let custom_format_score = ctx.custom_format_score;
                let size_bytes = ctx.size_bytes;
                let protocol = ctx.protocol;
                let source_pending_grab_id = ctx.source_pending_grab_id;
                Box::pin(async move {
                    // Canonical lock order: download_clients (SHARE) -> version_targets (UPDATE)
                    // -> tracked_downloads (UPDATE) -> sorted pending_delayed_grabs (UPDATE).
                    let _ = download_clients::Entity::find_by_id(client_id)
                        .lock_shared_pg(tx)
                        .one(tx)
                        .await?;
                    let _ = version_targets::Entity::find_by_id(target_id)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?;
                    let Some(row) = tracked_downloads::Entity::find_by_id(tracked_id)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(FinalizeSuccessErr::StateChanged(CoreError::NotFound(
                            "Tracked download vanished during submission".into(),
                        )));
                    };
                    if row.state != DownloadState::Submitting.as_str() {
                        return Err(FinalizeSuccessErr::StateChanged(CoreError::Conflict(
                            format!(
                                "Tracked download {tracked_id} state changed concurrently to '{}'",
                                row.state
                            ),
                        )));
                    }
                    let mut active: tracked_downloads::ActiveModel = row.into();
                    active.client_id = Set(Some(client_id));
                    active.category = Set(Some(category.clone()));
                    active.external_id = Set(ext_id.clone());
                    active.state = Set(next_state.as_str().to_string());
                    active.updated_at = Set(finalize_now);
                    let saved = active.update(tx).await.map_err(|e| {
                        if is_unique_violation(&e) {
                            FinalizeSuccessErr::DuplicateExternalId(CoreError::Conflict(
                                "Download is already actively tracked on this client".to_string(),
                            ))
                        } else {
                            FinalizeSuccessErr::Other(CoreError::from(e))
                        }
                    })?;

                    let live_media_item_id = saved.media_item_id;
                    let live_target_id = saved.version_target_id;
                    let live_ep_ids = load_tracked_download_episode_ids_tx(tx, saved.id).await?;
                    let live_primary_ep_id = live_ep_ids.first().copied();

                    let hist = activity_history::ActiveModel {
                        event_type: Set(ActivityEventType::Grabbed.as_str().to_string()),
                        media_item_id: Set(live_media_item_id),
                        version_target_id: Set(live_target_id),
                        episode_id: Set(live_primary_ep_id),
                        tracked_download_id: Set(Some(saved.id)),
                        source_title: Set(release_title.clone()),
                        quality: Set(Some(effective_quality.clone())),
                        custom_format_score: Set(custom_format_score),
                        protocol: Set(Some(protocol.as_str().to_string())),
                        indexer_name: Set(indexer_name.clone()),
                        download_client_name: Set(Some(client_name.clone())),
                        details_json: Set(json!({
                            "category": category,
                            "external_id": ext_id,
                            "size_bytes": size_bytes,
                        })
                        .to_string()),
                        created_at: Set(finalize_now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    record_activity_history_episodes_tx(tx, hist.id, &live_ep_ids).await?;

                    OutboxDispatcher::enqueue_in_tx(
                        tx,
                        OutboxEventInput {
                            topic: OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string(),
                            dedup_key: None,
                            payload: json!({
                                "event": "on_grab",
                                "media_item_id": live_media_item_id.map(MediaItemId::new),
                                "version_target_id": live_target_id.map(VersionTargetId::new),
                                "tracked_download_id": TrackedDownloadId::new(saved.id),
                                "title": item_title,
                                "release_title": release_title,
                                "quality": effective_quality,
                                "protocol": protocol,
                                "indexer": indexer_name,
                                "client": client_name,
                            }),
                        },
                    )
                    .await?;

                    // Atomically mark the source delayed grab as Grabbed in the same tx.
                    if let Some(src_id) = source_pending_grab_id {
                        let res = pending_delayed_grabs::Entity::update_many()
                            .col_expr(
                                pending_delayed_grabs::Column::State,
                                sea_orm::sea_query::Expr::value(DelayedGrabState::Grabbed.as_str()),
                            )
                            .col_expr(
                                pending_delayed_grabs::Column::UpdatedAt,
                                sea_orm::sea_query::Expr::value(finalize_now),
                            )
                            .filter(pending_delayed_grabs::Column::Id.eq(src_id))
                            .filter(
                                pending_delayed_grabs::Column::State
                                    .eq(DelayedGrabState::Pending.as_str()),
                            )
                            .exec(tx)
                            .await?;
                        if res.rows_affected == 0 {
                            tracing::debug!(
                                pending_grab_id = src_id,
                                "Delayed grab state changed concurrently"
                            );
                        }
                    }

                    // Supersede any overlapping pending delayed grabs for this target in ascending ID order.
                    if let Some(vt_id) = live_target_id {
                        let pending_rows = pending_delayed_grabs::Entity::find()
                            .filter(pending_delayed_grabs::Column::VersionTargetId.eq(vt_id))
                            .filter(
                                pending_delayed_grabs::Column::State
                                    .eq(DelayedGrabState::Pending.as_str()),
                            )
                            .order_by_asc(pending_delayed_grabs::Column::Id)
                            .all(tx)
                            .await?;
                        let pending_ids: Vec<i64> = pending_rows
                            .iter()
                            .map(|p| p.id)
                            .filter(|id| Some(*id) != source_pending_grab_id)
                            .collect();
                        if !pending_ids.is_empty() {
                            let mut pend_ep_map: HashMap<i64, Vec<i64>> = HashMap::new();
                            for chunk in pending_ids.chunks(SQL_IN_CHUNK_SIZE) {
                                for j in pending_delayed_grab_episodes::Entity::find()
                                    .filter(
                                        pending_delayed_grab_episodes::Column::PendingGrabId
                                            .is_in(chunk.iter().copied()),
                                    )
                                    .all(tx)
                                    .await?
                                {
                                    pend_ep_map
                                        .entry(j.pending_grab_id)
                                        .or_default()
                                        .push(j.episode_id);
                                }
                            }
                            let mut supersede_ids = Vec::new();
                            for pid in pending_ids {
                                let p_eps = pend_ep_map.get(&pid).map(Vec::as_slice).unwrap_or(&[]);
                                if episodes_overlap(p_eps, &live_ep_ids) {
                                    supersede_ids.push(pid);
                                }
                            }
                            supersede_ids.sort_unstable();
                            supersede_ids.dedup();
                            for chunk in supersede_ids.chunks(SQL_IN_CHUNK_SIZE) {
                                pending_delayed_grabs::Entity::update_many()
                                    .col_expr(
                                        pending_delayed_grabs::Column::State,
                                        sea_orm::sea_query::Expr::value(
                                            DelayedGrabState::Superseded.as_str(),
                                        ),
                                    )
                                    .col_expr(
                                        pending_delayed_grabs::Column::UpdatedAt,
                                        sea_orm::sea_query::Expr::value(finalize_now),
                                    )
                                    .filter(
                                        pending_delayed_grabs::Column::Id
                                            .is_in(chunk.iter().copied()),
                                    )
                                    .filter(
                                        pending_delayed_grabs::Column::State
                                            .eq(DelayedGrabState::Pending.as_str()),
                                    )
                                    .exec(tx)
                                    .await?;
                            }
                        }
                    }

                    Ok::<_, FinalizeSuccessErr>((saved, live_ep_ids))
                })
            })
            .await;

        match update_res {
            Ok((updated, live_ep_ids)) => {
                self.events.publish(DomainEvent::QueueUpdated);
                Ok(model_to_tracked_view(
                    updated,
                    live_ep_ids.into_iter().map(EpisodeId::new).collect(),
                ))
            }
            Err(FinalizeSuccessErr::DuplicateExternalId(err)) => {
                self.finalize_grab_failure(ctx, &err).await;
                Err(err)
            }
            Err(FinalizeSuccessErr::StateChanged(err)) => Err(err),
            Err(FinalizeSuccessErr::Other(err)) => {
                tracing::error!(
                    tracked_download_id = ctx.tracked_id,
                    client_id = ctx.client_id,
                    error = %err,
                    "Post-submit DB finalization failed; preserving submitting state and claims for recovery"
                );
                if let Some(eid) = ext_id {
                    let tracked_id = ctx.tracked_id;
                    let best_effort_now = Utc::now().fixed_offset();
                    let _ = self
                        .db
                        .write_tx_retry(|tx| {
                            let eid = eid.clone();
                            Box::pin(async move {
                                tracked_downloads::Entity::update_many()
                                    .col_expr(
                                        tracked_downloads::Column::ExternalId,
                                        sea_orm::sea_query::Expr::value(eid),
                                    )
                                    .col_expr(
                                        tracked_downloads::Column::UpdatedAt,
                                        sea_orm::sea_query::Expr::value(best_effort_now),
                                    )
                                    .filter(tracked_downloads::Column::Id.eq(tracked_id))
                                    .filter(
                                        tracked_downloads::Column::State
                                            .eq(DownloadState::Submitting.as_str()),
                                    )
                                    .exec(tx)
                                    .await
                                    .map(|_| ())
                                    .map_err(CoreError::from)
                            })
                        })
                        .await;
                }
                self.events.publish(DomainEvent::QueueUpdated);
                Err(err)
            }
        }
    }

    pub(super) async fn finalize_grab_failure(&self, ctx: &GrabFinalizeContext, err: &CoreError) {
        let finalize_now = Utc::now().fixed_offset();
        let err_msg = redact_secrets_in_text(&err.to_string());
        let Ok(fail_state) = DownloadState::Submitting.transition(DownloadEvent::SubmitFailed)
        else {
            return;
        };
        match self
            .db
            .write_tx_retry(|tx| {
                let err_msg = err_msg.clone();
                let release_title = ctx.release_title.clone();
                let effective_quality = ctx.effective_quality.clone();
                let indexer_name = ctx.indexer_name.clone();
                let client_name = ctx.client_name.clone();
                let tracked_id = ctx.tracked_id;
                let target_id = ctx.target_id;
                let custom_format_score = ctx.custom_format_score;
                let protocol = ctx.protocol;
                Box::pin(async move {
                    // Canonical lock order: version_targets (SHARE) -> tracked_downloads (UPDATE).
                    let _ = version_targets::Entity::find_by_id(target_id)
                        .lock_shared_pg(tx)
                        .one(tx)
                        .await?;
                    let Some(row) = tracked_downloads::Entity::find_by_id(tracked_id)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Ok::<_, CoreError>(false);
                    };
                    if row.state != DownloadState::Submitting.as_str() {
                        return Ok::<_, CoreError>(false);
                    }
                    let live_media_item_id = row.media_item_id;
                    let live_target_id = row.version_target_id;
                    let live_ep_ids = load_tracked_download_episode_ids_tx(tx, tracked_id).await?;
                    let live_primary_ep_id = live_ep_ids.first().copied();

                    let mut active: tracked_downloads::ActiveModel = row.into();
                    active.state = Set(fail_state.as_str().to_string());
                    active.status_message = Set(Some(err_msg.clone()));
                    active.updated_at = Set(finalize_now);
                    active.update(tx).await?;

                    active_download_claims::Entity::delete_many()
                        .filter(active_download_claims::Column::TrackedDownloadId.eq(tracked_id))
                        .exec(tx)
                        .await?;
                    let hist = activity_history::ActiveModel {
                        event_type: Set(ActivityEventType::Failed.as_str().to_string()),
                        media_item_id: Set(live_media_item_id),
                        version_target_id: Set(live_target_id),
                        episode_id: Set(live_primary_ep_id),
                        tracked_download_id: Set(Some(tracked_id)),
                        source_title: Set(release_title),
                        quality: Set(Some(effective_quality)),
                        custom_format_score: Set(custom_format_score),
                        protocol: Set(Some(protocol.as_str().to_string())),
                        indexer_name: Set(indexer_name),
                        download_client_name: Set(Some(client_name)),
                        details_json: Set(json!({ "reason": err_msg }).to_string()),
                        created_at: Set(finalize_now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    record_activity_history_episodes_tx(tx, hist.id, &live_ep_ids).await?;
                    Ok::<_, CoreError>(true)
                })
            })
            .await
        {
            Ok(true) => {
                self.events.publish(DomainEvent::DownloadFailed {
                    tracked_download_id: TrackedDownloadId::new(ctx.tracked_id),
                    media_item_id: Some(MediaItemId::new(ctx.item_id)),
                    title: ctx.release_title.clone(),
                    reason: err_msg,
                });
                self.events.publish(DomainEvent::QueueUpdated);
            }
            Ok(false) => {}
            Err(cleanup_err) => {
                tracing::warn!(
                    tracked_download_id = ctx.tracked_id,
                    error = %cleanup_err,
                    "Failed to release claim and record grab submission failure"
                );
            }
        }
    }
}
