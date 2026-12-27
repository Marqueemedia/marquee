//! Post-submission database finalization for release grabs.
//!
//! Owns `finalize_grab_success` (transitioning `submitting -> queued`, recording `Grabbed`
//! history, enqueueing notifications, and superseding overlapping delayed grabs) and
//! `finalize_grab_failure` (marking `failed`, releasing `active_download_claims`, publishing
//! failure events). Does *not* call download clients (`grab::submit`).
//! Invariants: maps `uq_td_active_client_ext` unique violations to `CoreError::Conflict` while
//! running full claim cleanup.

use std::collections::HashMap;

use chrono::Utc;
use marquee_db::entities::{
    active_download_claims, activity_history, pending_delayed_grab_episodes, pending_delayed_grabs,
    tracked_downloads,
};
use marquee_domain::{
    ActivityEventType, DelayedGrabState, DownloadEvent, DownloadProtocol, DownloadState, EpisodeId,
    MediaItemId, TrackedDownloadId, VersionTargetId,
};
use marquee_integrations::http::redact_secrets_in_text;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use serde_json::json;

use crate::error::{CoreError, is_unique_violation};
use crate::events::DomainEvent;
use crate::media_fs::OUTBOX_TOPIC_NOTIFICATION_DISPATCH;
use crate::outbox::{OutboxDispatcher, OutboxEventInput};

use super::super::{AcquisitionService, SQL_IN_CHUNK_SIZE};
use super::types::{TrackedDownloadView, model_to_tracked_view};
use super::validation::episodes_overlap;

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
    pub ep_ids_raw: Vec<i64>,
    pub source_pending_grab_id: Option<i64>,
}

impl AcquisitionService {
    pub(super) async fn finalize_grab_success(
        &self,
        ctx: &GrabFinalizeContext,
        ext_id: Option<String>,
    ) -> Result<TrackedDownloadView, CoreError> {
        let finalize_now = Utc::now().fixed_offset();
        let primary_ep_id = ctx.ep_ids_raw.first().copied();
        let next_state = DownloadState::Submitting
            .transition(DownloadEvent::Submitted)
            .map_err(|e| CoreError::Internal(e.into()))?;

        let update_res = self
            .db
            .write_tx(|tx| {
                let ext_id = ext_id.clone();
                let client_id = ctx.client_id;
                let client_name = ctx.client_name.clone();
                let category = ctx.category.clone();
                let release_title = ctx.release_title.clone();
                let effective_quality = ctx.effective_quality.clone();
                let indexer_name = ctx.indexer_name.clone();
                let item_title = ctx.item_title.clone();
                let ep_ids_tx = ctx.ep_ids_raw.clone();
                let tracked_id = ctx.tracked_id;
                let item_id = ctx.item_id;
                let target_id = ctx.target_id;
                let custom_format_score = ctx.custom_format_score;
                let size_bytes = ctx.size_bytes;
                let protocol = ctx.protocol;
                let source_pending_grab_id = ctx.source_pending_grab_id;
                Box::pin(async move {
                    let Some(row) = tracked_downloads::Entity::find_by_id(tracked_id)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(
                            "Tracked download vanished during submission".into(),
                        ));
                    };
                    let mut active: tracked_downloads::ActiveModel = row.into();
                    active.client_id = Set(Some(client_id));
                    active.category = Set(Some(category.clone()));
                    active.external_id = Set(ext_id.clone());
                    active.state = Set(next_state.as_str().to_string());
                    active.updated_at = Set(finalize_now);
                    let saved = active.update(tx).await.map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict(
                                "Download is already actively tracked on this client".to_string(),
                            )
                        } else {
                            CoreError::from(e)
                        }
                    })?;

                    let hist = activity_history::ActiveModel {
                        event_type: Set(ActivityEventType::Grabbed.as_str().to_string()),
                        media_item_id: Set(Some(item_id)),
                        version_target_id: Set(Some(target_id)),
                        episode_id: Set(primary_ep_id),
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
                    crate::acquisition::history::episodes::record_activity_history_episodes_tx(
                        tx, hist.id, &ep_ids_tx,
                    )
                    .await?;

                    OutboxDispatcher::enqueue_in_tx(
                        tx,
                        OutboxEventInput {
                            topic: OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string(),
                            dedup_key: None,
                            payload: json!({
                                "event": "on_grab",
                                "media_item_id": MediaItemId::new(item_id),
                                "version_target_id": VersionTargetId::new(target_id),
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

                    // Supersede any overlapping pending delayed grabs for this target.
                    let pending_rows = pending_delayed_grabs::Entity::find()
                        .filter(pending_delayed_grabs::Column::VersionTargetId.eq(target_id))
                        .filter(
                            pending_delayed_grabs::Column::State
                                .eq(DelayedGrabState::Pending.as_str()),
                        )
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
                            if episodes_overlap(p_eps, &ep_ids_tx) {
                                supersede_ids.push(pid);
                            }
                        }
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

                    Ok::<_, CoreError>(saved)
                })
            })
            .await;

        match update_res {
            Ok(updated) => {
                self.events.publish(DomainEvent::QueueUpdated);
                Ok(model_to_tracked_view(
                    updated,
                    ctx.ep_ids_raw.iter().copied().map(EpisodeId::new).collect(),
                ))
            }
            Err(err) => {
                self.finalize_grab_failure(ctx, &err).await;
                Err(err)
            }
        }
    }

    pub(super) async fn finalize_grab_failure(&self, ctx: &GrabFinalizeContext, err: &CoreError) {
        let finalize_now = Utc::now().fixed_offset();
        let err_msg = redact_secrets_in_text(&err.to_string());
        let primary_ep_id = ctx.ep_ids_raw.first().copied();
        let Ok(fail_state) = DownloadState::Submitting.transition(DownloadEvent::SubmitFailed)
        else {
            return;
        };
        if let Err(cleanup_err) = self
            .db
            .write_tx(|tx| {
                let err_msg = err_msg.clone();
                let release_title = ctx.release_title.clone();
                let effective_quality = ctx.effective_quality.clone();
                let indexer_name = ctx.indexer_name.clone();
                let client_name = ctx.client_name.clone();
                let ep_ids_tx = ctx.ep_ids_raw.clone();
                let tracked_id = ctx.tracked_id;
                let item_id = ctx.item_id;
                let target_id = ctx.target_id;
                let custom_format_score = ctx.custom_format_score;
                let protocol = ctx.protocol;
                Box::pin(async move {
                    if let Some(row) = tracked_downloads::Entity::find_by_id(tracked_id)
                        .one(tx)
                        .await?
                    {
                        let mut active: tracked_downloads::ActiveModel = row.into();
                        active.state = Set(fail_state.as_str().to_string());
                        active.status_message = Set(Some(err_msg.clone()));
                        active.updated_at = Set(finalize_now);
                        active.update(tx).await?;
                    }
                    active_download_claims::Entity::delete_many()
                        .filter(active_download_claims::Column::TrackedDownloadId.eq(tracked_id))
                        .exec(tx)
                        .await?;
                    let hist = activity_history::ActiveModel {
                        event_type: Set(ActivityEventType::Failed.as_str().to_string()),
                        media_item_id: Set(Some(item_id)),
                        version_target_id: Set(Some(target_id)),
                        episode_id: Set(primary_ep_id),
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
                    crate::acquisition::history::episodes::record_activity_history_episodes_tx(
                        tx, hist.id, &ep_ids_tx,
                    )
                    .await?;
                    Ok::<_, CoreError>(())
                })
            })
            .await
        {
            tracing::warn!(
                tracked_download_id = ctx.tracked_id,
                error = %cleanup_err,
                "Failed to release claim and record grab submission failure"
            );
        }

        self.events.publish(DomainEvent::DownloadFailed {
            tracked_download_id: TrackedDownloadId::new(ctx.tracked_id),
            media_item_id: Some(MediaItemId::new(ctx.item_id)),
            title: ctx.release_title.clone(),
            reason: err_msg,
        });
        self.events.publish(DomainEvent::QueueUpdated);
    }
}
