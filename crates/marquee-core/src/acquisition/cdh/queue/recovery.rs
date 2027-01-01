//! Stalled `submitting` and `importing` tracked-download recovery reconciliation.
//!
//! Owns `AcquisitionService::recover_stuck_downloads` and `recover_stale_submitting`.
//! Does *not* own live queue listing or user removals (`queue::mod`).
//! Invariants: preserves `Submitting` claims while clients are unreachable (up to a 24h cap),
//! catches unique-constraint collisions on `external_id` reconciliation via `is_unique_violation`,
//! and chunks DB `IN` queries using `SQL_IN_CHUNK_SIZE`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Duration as StdDuration;

use chrono::{Duration, Utc};
use futures::stream::{self, StreamExt};
use marquee_db::PgLockExt;
use marquee_db::entities::{
    active_download_claims, activity_history, download_clients, media_items, tracked_downloads,
    version_targets,
};
use marquee_domain::{
    ActivityEventType, DownloadClientType, DownloadProtocol, DownloadState, MediaItemId,
    TrackedDownloadId, VersionTargetId,
};
use marquee_integrations::downloads::{QueueItem, client_capabilities, client_external_ids_match};
use marquee_integrations::http::redact_secrets_in_text;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use serde_json::json;

use super::super::polling::vanish_grace_seconds;
use super::super::{category_matches, external_ids_match, normalize_match_title};
use crate::acquisition::grab::{
    GrabbedHistoryRecord, normalize_external_id, record_grabbed_history_and_supersede_tx,
};
use crate::acquisition::{AcquisitionService, SQL_IN_CHUNK_SIZE};
use crate::error::{CoreError, is_unique_violation};
use crate::events::DomainEvent;
use crate::media_fs::OUTBOX_TOPIC_NOTIFICATION_DISPATCH;
use crate::outbox::{OutboxDispatcher, OutboxEventInput};

impl AcquisitionService {
    pub async fn recover_stuck_downloads(
        &self,
        submitting_max_age: Duration,
        importing_max_age: Duration,
    ) -> Result<usize, CoreError> {
        let now_utc = Utc::now();
        let stuck_rows = tracked_downloads::Entity::find()
            .filter(tracked_downloads::Column::State.is_in(["submitting", "importing"]))
            .order_by_asc(tracked_downloads::Column::Id)
            .all(self.db.read().conn())
            .await?;
        if stuck_rows.is_empty() {
            return Ok(0);
        }

        let stale_importing: Vec<tracked_downloads::Model> = stuck_rows
            .iter()
            .filter(|r| {
                r.state == DownloadState::Importing.as_str()
                    && r.updated_at.with_timezone(&Utc) <= now_utc - importing_max_age
            })
            .cloned()
            .collect();
        let stale_submitting: Vec<tracked_downloads::Model> = stuck_rows
            .iter()
            .filter(|r| {
                r.state == DownloadState::Submitting.as_str()
                    && r.updated_at.with_timezone(&Utc) <= now_utc - submitting_max_age
            })
            .cloned()
            .collect();

        let mut recovered = 0usize;
        for td in stale_importing {
            if self
                .transition_simple(
                    td.id,
                    DownloadState::Importing,
                    DownloadState::NeedsManualImport,
                    Some("Recovered stalled importing download after timeout; manual import required"),
                    None,
                )
                .await?
            {
                recovered += 1;
            }
        }

        if !stale_submitting.is_empty() {
            recovered += self
                .recover_stale_submitting(stale_submitting, now_utc.fixed_offset())
                .await?;
        }

        if recovered > 0 {
            self.events.publish(DomainEvent::QueueUpdated);
        }
        Ok(recovered)
    }

    async fn recover_stale_submitting(
        &self,
        stale_submitting: Vec<tracked_downloads::Model>,
        now_fixed: chrono::DateTime<chrono::FixedOffset>,
    ) -> Result<usize, CoreError> {
        let client_ids: Vec<i64> = stale_submitting
            .iter()
            .filter_map(|r| r.client_id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut clients: HashMap<i64, download_clients::Model> = HashMap::new();
        for chunk in client_ids.chunks(SQL_IN_CHUNK_SIZE) {
            let rows = download_clients::Entity::find()
                .filter(download_clients::Column::Id.is_in(chunk.to_vec()))
                .filter(download_clients::Column::Enabled.eq(true))
                .all(self.db.read().conn())
                .await?;
            for c in rows {
                clients.insert(c.id, c);
            }
        }

        let mut poll_futs = Vec::with_capacity(clients.len());
        for (cid, client_row) in &clients {
            let adapter = match self.build_client_adapter(client_row) {
                Ok(a) => a,
                Err(err) => {
                    tracing::warn!(
                        client_id = cid,
                        client_name = %client_row.name,
                        error = %redact_secrets_in_text(&err.to_string()),
                        "recover_stale_submitting failed to initialize download client adapter"
                    );
                    continue;
                }
            };
            let cid_val = *cid;
            let cname = client_row.name.clone();
            poll_futs.push(async move {
                match tokio::time::timeout(StdDuration::from_secs(15), adapter.list_queue()).await {
                    Ok(Ok(items)) => Some((cid_val, items)),
                    Ok(Err(err)) => {
                        tracing::warn!(
                            client_id = cid_val,
                            client_name = %cname,
                            error = %redact_secrets_in_text(&err.to_string()),
                            "recover_stale_submitting failed to poll enabled download client"
                        );
                        None
                    }
                    Err(_) => {
                        tracing::warn!(
                            client_id = cid_val,
                            client_name = %cname,
                            "recover_stale_submitting timed out polling download client"
                        );
                        None
                    }
                }
            });
        }
        let polled_queues: Vec<(i64, Vec<QueueItem>)> = stream::iter(poll_futs)
            .buffer_unordered(4)
            .filter_map(|opt| async move { opt })
            .collect()
            .await;
        let queues_by_client: HashMap<i64, Vec<QueueItem>> = polled_queues.into_iter().collect();

        let mut claimed_ext: HashSet<(i64, String)> = tracked_downloads::Entity::find()
            .filter(
                tracked_downloads::Column::State
                    .is_not_in(["imported", "imported_seeding", "failed", "removed"]),
            )
            .all(self.db.read().conn())
            .await?
            .into_iter()
            .filter_map(|r| {
                let cid = r.client_id?;
                r.external_id
                    .filter(|e| !e.trim().is_empty())
                    .map(|e| (cid, e.trim().to_ascii_lowercase()))
            })
            .collect();

        const SUBMITTING_UNREACHABLE_HARD_CAP_HOURS: i64 = 24;
        let now_utc = now_fixed.with_timezone(&Utc);
        let mut recovered = 0usize;
        for td in stale_submitting {
            let client_type = td
                .client_id
                .and_then(|cid| clients.get(&cid))
                .and_then(|c| c.client_type.parse::<DownloadClientType>().ok());
            let matched_ext = td.client_id.and_then(|cid| {
                queues_by_client.get(&cid).and_then(|items| {
                    if let Some(ext) = td.external_id.as_deref().filter(|s| !s.trim().is_empty()) {
                        let ext_trimmed = ext.trim();
                        return items
                            .iter()
                            .find(|i| {
                                client_external_ids_match(
                                    i.client_type,
                                    &i.external_id,
                                    ext_trimmed,
                                )
                            })
                            .map(|i| i.external_id.clone());
                    }
                    let want_title = normalize_match_title(&td.release_title);
                    let mut matches = items.iter().filter(|i| {
                        !claimed_ext.iter().any(|(claim_cid, claim_ext)| {
                            *claim_cid == cid
                                && external_ids_match(client_type, &i.external_id, claim_ext)
                        }) && normalize_match_title(&i.title) == want_title
                            && category_matches(
                                td.category.as_deref(),
                                i.category.as_deref(),
                                &i.labels,
                            )
                    });
                    let first = matches.next()?;
                    if matches.next().is_some() {
                        return None;
                    }
                    Some(first.external_id.clone())
                })
            });

            if let Some(ext_id) = matched_ext {
                let td_id = td.id;
                let peek_target_id = td.version_target_id;
                let proto = td
                    .protocol
                    .parse::<DownloadProtocol>()
                    .unwrap_or(DownloadProtocol::Torrent);
                let ext_norm = normalize_external_id(Some(ext_id.clone()), proto)
                    .unwrap_or_else(|| ext_id.trim().to_string());
                let ext_clone = ext_norm.clone();
                let client_name = td
                    .client_id
                    .and_then(|cid| clients.get(&cid).map(|c| c.name.clone()));
                let updated = self
                    .db
                    .write_tx_retry(|tx| {
                        let ext_clone = ext_clone.clone();
                        let client_name = client_name.clone();
                        Box::pin(async move {
                            // Canonical PG lock order: version_targets (UPDATE) -> tracked_downloads (UPDATE)
                            // -> pending_delayed_grabs (UPDATE inside helper).
                            if let Some(vt_id) = peek_target_id {
                                let _ = version_targets::Entity::find_by_id(vt_id)
                                    .lock_exclusive_pg(tx)
                                    .one(tx)
                                    .await?;
                            }
                            let Some(live_td) = tracked_downloads::Entity::find_by_id(td_id)
                                .lock_exclusive_pg(tx)
                                .one(tx)
                                .await?
                            else {
                                return Ok::<_, CoreError>(false);
                            };
                            if live_td.state != DownloadState::Submitting.as_str() {
                                return Ok::<_, CoreError>(false);
                            }
                            let mut active: tracked_downloads::ActiveModel = live_td.into();
                            active.state = Set(DownloadState::Queued.as_str().to_string());
                            active.external_id = Set(Some(ext_clone.clone()));
                            active.status_message = Set(Some(
                                "Reconciled in download client after interrupted submit"
                                    .to_string(),
                            ));
                            active.updated_at = Set(now_fixed);
                            let saved = active.update(tx).await.map_err(|e| {
                                if is_unique_violation(&e) {
                                    CoreError::Conflict("external_id collided".to_string())
                                } else {
                                    CoreError::from(e)
                                }
                            })?;
                            let live_ep_ids =
                                crate::acquisition::history::episodes::load_tracked_download_episode_ids_tx(
                                    tx, saved.id,
                                )
                                .await?;
                            let item_title = if let Some(mid) = saved.media_item_id {
                                media_items::Entity::find_by_id(mid)
                                    .one(tx)
                                    .await?
                                    .map(|m| m.title)
                                    .unwrap_or_else(|| saved.release_title.clone())
                            } else {
                                saved.release_title.clone()
                            };
                            record_grabbed_history_and_supersede_tx(
                                tx,
                                GrabbedHistoryRecord {
                                    tracked_id: saved.id,
                                    live_media_item_id: saved.media_item_id,
                                    live_target_id: saved.version_target_id,
                                    live_ep_ids: &live_ep_ids,
                                    item_title: &item_title,
                                    release_title: &saved.release_title,
                                    quality: saved.quality.as_deref(),
                                    custom_format_score: saved.custom_format_score,
                                    protocol: &saved.protocol,
                                    indexer_name: saved.indexer_name.as_deref(),
                                    client_name: client_name.as_deref(),
                                    details: json!({
                                        "category": saved.category,
                                        "external_id": ext_clone,
                                        "size_bytes": saved.size_bytes,
                                        "reconciled": true,
                                    }),
                                    source_pending_grab_id: None,
                                    now: now_fixed,
                                },
                            )
                            .await?;
                            Ok::<_, CoreError>(true)
                        })
                    })
                    .await;
                let updated = match updated {
                    Ok(v) => v,
                    Err(CoreError::Conflict(_)) => {
                        tracing::warn!(
                            tracked_download_id = td_id,
                            "Skipping stale submitting reconciliation because external_id collided concurrently"
                        );
                        false
                    }
                    Err(e) => return Err(e),
                };
                if updated {
                    if let Some(cid) = td.client_id {
                        claimed_ext.insert((cid, ext_norm.trim().to_ascii_lowercase()));
                    }
                    recovered += 1;
                }
            } else {
                if client_type.is_some_and(|ct| client_capabilities(ct).uses_local_filesystem) {
                    let grace_secs = vanish_grace_seconds(client_type);
                    if td.grabbed_at.with_timezone(&Utc) > now_utc - Duration::seconds(grace_secs) {
                        continue;
                    }
                }
                if let Some(cid) = td.client_id
                    && clients.contains_key(&cid)
                    && !queues_by_client.contains_key(&cid)
                    && td.updated_at.with_timezone(&Utc)
                        > now_utc - Duration::hours(SUBMITTING_UNREACHABLE_HARD_CAP_HOURS)
                {
                    tracing::warn!(
                        tracked_download_id = td.id,
                        client_id = cid,
                        "Skipping stale submitting failure because download client was unreachable during poll"
                    );
                    continue;
                }

                let td_id = td.id;
                let peek_target_id = td.version_target_id;
                let client_name = td
                    .client_id
                    .and_then(|cid| clients.get(&cid).map(|c| c.name.clone()));
                let reason = "Download submission stalled before confirmation in client";
                let updated = self
                    .db
                    .write_tx_retry(|tx| {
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
                                return Ok::<_, CoreError>((false, None, Vec::new()));
                            };
                            if live_td.state != DownloadState::Submitting.as_str() {
                                return Ok::<_, CoreError>((false, None, Vec::new()));
                            }
                            let live_media_item_id = live_td.media_item_id;
                            let live_target_id = live_td.version_target_id;
                            let release_title = live_td.release_title.clone();
                            let quality = live_td.quality.clone();
                            let custom_format_score = live_td.custom_format_score;
                            let protocol = live_td.protocol.clone();
                            let indexer_name = live_td.indexer_name.clone();

                            let mut active: tracked_downloads::ActiveModel = live_td.into();
                            active.state = Set(DownloadState::Failed.as_str().to_string());
                            active.status_message = Set(Some(reason.to_string()));
                            active.updated_at = Set(now_fixed);
                            active.update(tx).await?;

                            active_download_claims::Entity::delete_many()
                                .filter(
                                    active_download_claims::Column::TrackedDownloadId.eq(td_id),
                                )
                                .exec(tx)
                                .await?;
                            let ep_ids =
                                crate::acquisition::history::episodes::load_tracked_download_episode_ids_tx(
                                    tx, td_id,
                                )
                                .await?;
                            let hist = activity_history::ActiveModel {
                                event_type: Set(ActivityEventType::Failed.as_str().to_string()),
                                media_item_id: Set(live_media_item_id),
                                version_target_id: Set(live_target_id),
                                episode_id: Set(ep_ids.first().copied()),
                                tracked_download_id: Set(Some(td_id)),
                                source_title: Set(release_title.clone()),
                                quality: Set(quality.clone()),
                                custom_format_score: Set(custom_format_score),
                                protocol: Set(Some(protocol.clone())),
                                indexer_name: Set(indexer_name.clone()),
                                download_client_name: Set(client_name.clone()),
                                details_json: Set(json!({ "reason": reason }).to_string()),
                                created_at: Set(now_fixed),
                                ..Default::default()
                            }
                            .insert(tx)
                            .await?;
                            crate::acquisition::history::episodes::record_activity_history_episodes_tx(
                                tx, hist.id, &ep_ids,
                            )
                            .await?;
                            OutboxDispatcher::enqueue_in_tx(
                                tx,
                                OutboxEventInput {
                                    topic: OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string(),
                                    dedup_key: Some(format!("download_failed:{td_id}")),
                                    payload: json!({
                                        "event": "download_failed",
                                        "media_item_id": live_media_item_id.map(MediaItemId::new),
                                        "version_target_id": live_target_id.map(VersionTargetId::new),
                                        "tracked_download_id": TrackedDownloadId::new(td_id),
                                        "title": release_title,
                                        "release_title": release_title,
                                        "quality": quality,
                                        "protocol": protocol,
                                        "indexer": indexer_name,
                                        "client": client_name,
                                        "message": format!("Download failed ({}): {}", release_title, reason),
                                        "reason": reason,
                                    }),
                                },
                            )
                            .await?;
                            let _ = crate::mobile_push::enqueue_mobile_notification_for_permission_tx(
                                tx,
                                "queue.view",
                                &crate::mobile_push::MobileNotificationInput {
                                    category: "download_failed".to_string(),
                                    title: format!("Download Failed: {release_title}"),
                                    body: reason.to_string(),
                                    deep_link: Some("marquee://queue".to_string()),
                                    metadata: crate::mobile_push::MobileNotificationMetadata {
                                        media_item_id: live_media_item_id.map(|id| id.to_string()),
                                        version_target_id: live_target_id.map(|id| id.to_string()),
                                        actions: vec!["open_queue".to_string()],
                                        ..Default::default()
                                    },
                                },
                            )
                            .await?;
                            Ok::<_, CoreError>((true, live_target_id, ep_ids))
                        })
                    })
                    .await?;
                if updated.0 {
                    recovered += 1;
                    if let Some(vt_id) = updated.1
                        && let Some(ref mp) = self.mobile_push
                    {
                        let la_eps: Vec<marquee_domain::EpisodeId> = updated
                            .2
                            .into_iter()
                            .map(marquee_domain::EpisodeId::new)
                            .collect();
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
            }
        }

        Ok(recovered)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::{Duration, Utc};
    use marquee_db::entities::{
        active_download_claims, download_clients, outbox_events, tracked_downloads,
    };
    use marquee_domain::DownloadState;
    use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};

    use crate::media_fs::OUTBOX_TOPIC_NOTIFICATION_DISPATCH;
    use crate::{AppRuntime, SecretKey};

    #[tokio::test]
    async fn recover_stale_submitting_preserves_claims_when_client_unreachable_until_24h_cap() {
        let dir = tempfile::TempDir::new().unwrap();
        let db_url = format!(
            "sqlite://{}?mode=rwc",
            dir.path().join("queue_unreachable.db").display()
        );
        let db = crate::connect_migrate_and_bootstrap(&db_url).await.unwrap();
        let rt = AppRuntime::new(db.clone(), Arc::new(SecretKey::ephemeral_for_tests()));
        let now = Utc::now();
        let recent_stale = (now - Duration::minutes(15)).fixed_offset();
        let over_cap = (now - Duration::hours(25)).fixed_offset();

        let (td_recent_id, td_old_id) = db
            .write_tx(|tx| {
                Box::pin(async move {
                    let client = download_clients::ActiveModel {
                        name: Set("Offline qBit".to_string()),
                        client_type: Set("qbittorrent".to_string()),
                        protocol: Set("torrent".to_string()),
                        base_url: Set("http://127.0.0.1:1".to_string()),
                        priority: Set(1),
                        enabled: Set(true),
                        remove_completed: Set(true),
                        remove_failed: Set(true),
                        add_paused: Set(false),
                        ignore_tls_errors: Set(false),
                        created_at: Set(recent_stale),
                        updated_at: Set(recent_stale),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

                    let td_recent = tracked_downloads::ActiveModel {
                        client_id: Set(Some(client.id)),
                        protocol: Set("torrent".to_string()),
                        release_title: Set("Movie.Recent.2025".to_string()),
                        state: Set(DownloadState::Submitting.as_str().to_string()),
                        grabbed_at: Set(recent_stale),
                        updated_at: Set(recent_stale),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    active_download_claims::ActiveModel {
                        claim_key: Set("target:1:movie".to_string()),
                        tracked_download_id: Set(td_recent.id),
                        created_at: Set(recent_stale),
                    }
                    .insert(tx)
                    .await?;

                    let td_old = tracked_downloads::ActiveModel {
                        client_id: Set(Some(client.id)),
                        protocol: Set("torrent".to_string()),
                        release_title: Set("Movie.Old.2025".to_string()),
                        state: Set(DownloadState::Submitting.as_str().to_string()),
                        grabbed_at: Set(over_cap),
                        updated_at: Set(over_cap),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    active_download_claims::ActiveModel {
                        claim_key: Set("target:2:movie".to_string()),
                        tracked_download_id: Set(td_old.id),
                        created_at: Set(over_cap),
                    }
                    .insert(tx)
                    .await?;

                    Ok::<_, crate::error::CoreError>((td_recent.id, td_old.id))
                })
            })
            .await
            .unwrap();

        let recovered = rt
            .acquisition
            .recover_stuck_downloads(Duration::minutes(5), Duration::minutes(15))
            .await
            .unwrap();
        assert_eq!(recovered, 1);

        let recent_row = tracked_downloads::Entity::find_by_id(td_recent_id)
            .one(db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(recent_row.state, DownloadState::Submitting.as_str());
        let recent_claims = active_download_claims::Entity::find()
            .filter(active_download_claims::Column::TrackedDownloadId.eq(td_recent_id))
            .all(db.read().conn())
            .await
            .unwrap();
        assert_eq!(recent_claims.len(), 1);

        let old_row = tracked_downloads::Entity::find_by_id(td_old_id)
            .one(db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(old_row.state, DownloadState::Failed.as_str());
        let old_claims = active_download_claims::Entity::find()
            .filter(active_download_claims::Column::TrackedDownloadId.eq(td_old_id))
            .all(db.read().conn())
            .await
            .unwrap();
        assert!(old_claims.is_empty());

        let notifs = outbox_events::Entity::find()
            .filter(outbox_events::Column::Topic.eq(OUTBOX_TOPIC_NOTIFICATION_DISPATCH))
            .all(db.read().conn())
            .await
            .unwrap();
        assert_eq!(notifs.len(), 1);
        let payload: serde_json::Value = serde_json::from_str(&notifs[0].payload_json).unwrap();
        assert_eq!(payload["event"], "download_failed");
        assert_eq!(payload["tracked_download_id"], td_old_id.to_string());
    }
}
