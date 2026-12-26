//! Live download-client queue listing, removal, blocklisting, and grab-retry actions.
//!
//! Owns `list_queue`, `remove_queue_item*`, and queue reconciliation helpers on `AcquisitionService`.
//! Does *not* own automated CDH poll cycles (`acquisition::cdh::cycle`) or blocklist queries
//! (`acquisition::history`).
//! Invariants: blocks file deletion in `read_only_mode` and performs download-client HTTP calls outside DB write TXs.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Duration as StdDuration;

use chrono::{Duration, Utc};
use futures::stream::{self, StreamExt};
use marquee_db::entities::{
    active_download_claims, activity_history, download_blocklist, download_clients,
    tracked_downloads,
};
use marquee_db::PgLockExt;
use marquee_domain::{
    ActivityEventType, DownloadClientId, DownloadClientType, DownloadEvent, DownloadState,
    MediaItemId, TrackedDownloadId, VersionTargetId,
};
use marquee_integrations::downloads::{QueueItem, client_capabilities, client_external_ids_match};
use marquee_integrations::http::redact_secrets_in_text;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use serde_json::json;

use crate::acquisition::AcquisitionService;
use crate::acquisition::grab::{TrackedDownloadView, model_to_tracked_view};
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::media_fs::OUTBOX_TOPIC_NOTIFICATION_DISPATCH;
use crate::outbox::{OutboxDispatcher, OutboxEventInput};

use super::polling::vanish_grace_seconds;
use super::{
    QueueEntryView, apply_mapped_path, category_matches, external_ids_match,
    load_tracked_episodes_map, normalize_match_title,
};

impl AcquisitionService {
    pub async fn list_queue(&self) -> Result<Vec<QueueEntryView>, CoreError> {
        let (clients, active_rows, ep_map) = {
            let conn = self.db.read().conn();
            let clients = download_clients::Entity::find()
                .filter(download_clients::Column::Enabled.eq(true))
                .order_by_asc(download_clients::Column::Priority)
                .all(conn)
                .await?;
            let active_rows = tracked_downloads::Entity::find()
                .filter(
                    tracked_downloads::Column::State.is_not_in(["imported", "failed", "removed"]),
                )
                .all(conn)
                .await?;
            let ep_map = load_tracked_episodes_map(conn, &active_rows).await?;
            (clients, active_rows, ep_map)
        };
        let mappings = self.load_remote_path_rules().await?;

        let mut tracked_by_client: HashMap<i64, Vec<(String, TrackedDownloadView)>> =
            HashMap::new();
        let mut tracked_exact: HashMap<(i64, String), TrackedDownloadView> = HashMap::new();
        for r in active_rows {
            if let (Some(cid), Some(ext_id)) = (r.client_id, r.external_id.clone()) {
                let norm = ext_id.trim().to_ascii_lowercase();
                if norm.is_empty() {
                    continue;
                }
                let eps = ep_map.get(&r.id).cloned().unwrap_or_default();
                let view = model_to_tracked_view(r, eps);
                tracked_exact
                    .entry((cid, norm.clone()))
                    .or_insert_with(|| view.clone());
                tracked_by_client.entry(cid).or_default().push((norm, view));
            }
        }

        let mut list_futs = Vec::with_capacity(clients.len());
        for c in &clients {
            let Ok(adapter) = self.build_client_adapter(c) else {
                continue;
            };
            let cid = c.id;
            let base_url = c.base_url.clone();
            list_futs.push(async move {
                let items = tokio::time::timeout(StdDuration::from_secs(8), adapter.list_queue())
                    .await
                    .ok()?
                    .ok()?;
                Some((cid, base_url, items))
            });
        }
        let fetched: Vec<(i64, String, Vec<QueueItem>)> = stream::iter(list_futs)
            .buffer_unordered(4)
            .filter_map(|opt| async move { opt })
            .collect()
            .await;

        let mut entries = Vec::new();
        for (cid, base_url, mut items) in fetched {
            let cid_str = cid.to_string();
            let client_tracked = tracked_by_client.get(&cid);
            for item in &mut items {
                apply_mapped_path(&base_url, &cid_str, item, &mappings);
                let item_norm = item.external_id.trim().to_ascii_lowercase();
                let tracked = tracked_exact
                    .get(&(cid, item_norm))
                    .or_else(|| {
                        client_tracked.and_then(|rows| {
                            rows.iter().find_map(|(ext, view)| {
                                client_external_ids_match(
                                    item.client_type,
                                    &item.external_id,
                                    ext,
                                )
                                .then_some(view)
                            })
                        })
                    })
                    .cloned();
                entries.push(QueueEntryView {
                    item: item.clone(),
                    tracked_download: tracked,
                });
            }
        }

        Ok(entries)
    }

    pub async fn remove_queue_item(
        &self,
        client_id: DownloadClientId,
        external_id: &str,
        delete_files: bool,
        blocklist: bool,
    ) -> Result<(), CoreError> {
        self.remove_queue_item_with_client_control(
            client_id,
            external_id,
            true,
            delete_files,
            blocklist,
        )
        .await
    }

    pub async fn remove_queue_item_with_client_control(
        &self,
        client_id: DownloadClientId,
        external_id: &str,
        remove_from_client: bool,
        delete_files: bool,
        blocklist: bool,
    ) -> Result<(), CoreError> {
        if remove_from_client && delete_files {
            let media_cfg = crate::media_fs::load_media_management_config(&self.config_store).await?;
            if media_cfg.read_only_mode {
                return Err(CoreError::Forbidden(
                    "Read-Only Safe Mode is enabled; deleting download files from the client is blocked"
                        .to_string(),
                ));
            }
        }

        let client_row = download_clients::Entity::find_by_id(client_id.as_i64())
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!("Download client {} not found", client_id.as_i64()))
            })?;

        if remove_from_client {
            let adapter = self.build_client_adapter(&client_row)?;
            adapter
                .remove(external_id, delete_files)
                .await
                .map_err(|e| {
                    CoreError::BadRequest(format!(
                        "Failed removing download '{}' from '{}': {}",
                        external_id,
                        client_row.name,
                        redact_secrets_in_text(&e.to_string())
                    ))
                })?;
        }

        let now = Utc::now().fixed_offset();
        let client_type = client_row.client_type.parse::<DownloadClientType>().ok();
        let client_id_raw = client_row.id;
        let client_name = client_row.name.clone();
        let ext_id_owned = external_id.to_string();
        self.db
            .write_tx(|tx| {
                let client_name = client_name.clone();
                let ext_id_owned = ext_id_owned.clone();
                Box::pin(async move {
                    let matched_rows: Vec<_> = tracked_downloads::Entity::find()
                        .filter(tracked_downloads::Column::ClientId.eq(client_id_raw))
                        .filter(
                            tracked_downloads::Column::State
                                .is_not_in(["imported", "failed", "removed"]),
                        )
                        .lock_exclusive_pg(tx)
                        .all(tx)
                        .await?
                        .into_iter()
                        .filter(|t| {
                            t.external_id.as_deref().is_some_and(|e| {
                                external_ids_match(client_type, &ext_id_owned, e)
                            })
                        })
                        .collect();

                    for td in matched_rows {
                        let td_id = td.id;
                        let cur_state = td
                            .state
                            .parse::<DownloadState>()
                            .unwrap_or(DownloadState::Queued);
                        let event = if blocklist {
                            match cur_state {
                                DownloadState::Submitting => DownloadEvent::SubmitFailed,
                                DownloadState::ImportedSeeding => DownloadEvent::SeedingFailed,
                                _ => DownloadEvent::DownloadFailed,
                            }
                        } else {
                            DownloadEvent::RemovedFromClient
                        };
                        let Ok(next_state) = cur_state.transition(event) else {
                            continue;
                        };

                        let res = tracked_downloads::Entity::update_many()
                            .col_expr(
                                tracked_downloads::Column::State,
                                sea_orm::sea_query::Expr::value(next_state.as_str()),
                            )
                            .col_expr(
                                tracked_downloads::Column::StatusMessage,
                                sea_orm::sea_query::Expr::value(if blocklist {
                                    "Removed and blocklisted by user"
                                } else {
                                    "Removed from download client"
                                }),
                            )
                            .col_expr(
                                tracked_downloads::Column::UpdatedAt,
                                sea_orm::sea_query::Expr::value(now),
                            )
                            .filter(tracked_downloads::Column::Id.eq(td_id))
                            .filter(tracked_downloads::Column::State.eq(cur_state.as_str()))
                            .exec(tx)
                            .await?;
                        if res.rows_affected == 0 {
                            continue;
                        }

                        active_download_claims::Entity::delete_many()
                            .filter(active_download_claims::Column::TrackedDownloadId.eq(td_id))
                            .exec(tx)
                            .await?;

                        if blocklist {
                            download_blocklist::ActiveModel {
                                media_item_id: Set(td.media_item_id),
                                indexer_name: Set(td.indexer_name.clone()),
                                protocol: Set(td.protocol.clone()),
                                release_title: Set(td.release_title.clone()),
                                download_id: Set(td.external_id.clone()),
                                reason: Set("Removed and blocklisted from queue".to_string()),
                                created_at: Set(now),
                                ..Default::default()
                            }
                            .insert(tx)
                            .await?;

                            activity_history::ActiveModel {
                                event_type: Set(ActivityEventType::Blocklisted.as_str().to_string()),
                                media_item_id: Set(td.media_item_id),
                                version_target_id: Set(td.version_target_id),
                                episode_id: Set(None),
                                tracked_download_id: Set(Some(td_id)),
                                source_title: Set(td.release_title),
                                quality: Set(td.quality),
                                custom_format_score: Set(td.custom_format_score),
                                protocol: Set(Some(td.protocol)),
                                indexer_name: Set(td.indexer_name),
                                download_client_name: Set(Some(client_name.clone())),
                                details_json: Set(
                                    json!({ "external_id": td.external_id }).to_string()
                                ),
                                created_at: Set(now),
                                ..Default::default()
                            }
                            .insert(tx)
                            .await?;
                        }
                    }
                    Ok::<_, CoreError>(())
                })
            })
            .await?;

        self.events.publish(DomainEvent::QueueUpdated);
        Ok(())
    }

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
        for chunk in client_ids.chunks(500) {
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
            .filter(tracked_downloads::Column::State.is_not_in(["imported", "failed", "removed"]))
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
                        // Ambiguous duplicate release title in client queue; do not guess.
                        return None;
                    }
                    Some(first.external_id.clone())
                })
            });

            if let Some(ext_id) = matched_ext {
                let td_id = td.id;
                let ext_clone = ext_id.clone();
                let updated = self
                    .db
                    .write_tx(|tx| {
                        let ext_clone = ext_clone.clone();
                        Box::pin(async move {
                            let res = tracked_downloads::Entity::update_many()
                                .col_expr(
                                    tracked_downloads::Column::State,
                                    sea_orm::sea_query::Expr::value(DownloadState::Queued.as_str()),
                                )
                                .col_expr(
                                    tracked_downloads::Column::ExternalId,
                                    sea_orm::sea_query::Expr::value(Some(ext_clone)),
                                )
                                .col_expr(
                                    tracked_downloads::Column::StatusMessage,
                                    sea_orm::sea_query::Expr::value(
                                        "Reconciled in download client after interrupted submit",
                                    ),
                                )
                                .col_expr(
                                    tracked_downloads::Column::UpdatedAt,
                                    sea_orm::sea_query::Expr::value(now_fixed),
                                )
                                .filter(tracked_downloads::Column::Id.eq(td_id))
                                .filter(
                                    tracked_downloads::Column::State
                                        .eq(DownloadState::Submitting.as_str()),
                                )
                                .exec(tx)
                                .await?;
                            Ok::<_, CoreError>(res.rows_affected == 1)
                        })
                    })
                    .await?;
                if updated {
                    if let Some(cid) = td.client_id {
                        claimed_ext.insert((cid, ext_id.trim().to_ascii_lowercase()));
                    }
                    recovered += 1;
                }
            } else {
                // Filesystem-only clients (e.g. Blackhole) only expose completed files, so do not
                // fail Submitting rows until their vanish grace period (7 days) elapses.
                if client_type.is_some_and(|ct| client_capabilities(ct).uses_local_filesystem) {
                    let grace_secs = vanish_grace_seconds(client_type);
                    if td.grabbed_at.with_timezone(&Utc) > now_utc - Duration::seconds(grace_secs) {
                        continue;
                    }
                }
                // If the enabled download client failed to poll this cycle, do NOT falsely fail
                // the Submitting download or drop its active_download_claims unless the 24h hard cap
                // has elapsed.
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
                let release_title = td.release_title.clone();
                let quality = td.quality.clone();
                let protocol = td.protocol.clone();
                let indexer_name = td.indexer_name.clone();
                let client_name = td
                    .client_id
                    .and_then(|cid| clients.get(&cid).map(|c| c.name.clone()));
                let reason = "Download submission stalled before confirmation in client";
                let updated = self
                    .db
                    .write_tx(|tx| {
                        let release_title = release_title.clone();
                        let quality = quality.clone();
                        let protocol = protocol.clone();
                        let indexer_name = indexer_name.clone();
                        let client_name = client_name.clone();
                        Box::pin(async move {
                            let res = tracked_downloads::Entity::update_many()
                                .col_expr(
                                    tracked_downloads::Column::State,
                                    sea_orm::sea_query::Expr::value(DownloadState::Failed.as_str()),
                                )
                                .col_expr(
                                    tracked_downloads::Column::StatusMessage,
                                    sea_orm::sea_query::Expr::value(reason),
                                )
                                .col_expr(
                                    tracked_downloads::Column::UpdatedAt,
                                    sea_orm::sea_query::Expr::value(now_fixed),
                                )
                                .filter(tracked_downloads::Column::Id.eq(td_id))
                                .filter(
                                    tracked_downloads::Column::State
                                        .eq(DownloadState::Submitting.as_str()),
                                )
                                .exec(tx)
                                .await?;
                            if res.rows_affected == 0 {
                                return Ok::<_, CoreError>(false);
                            }
                            active_download_claims::Entity::delete_many()
                                .filter(
                                    active_download_claims::Column::TrackedDownloadId.eq(td_id),
                                )
                                .exec(tx)
                                .await?;
                            activity_history::ActiveModel {
                                event_type: Set(ActivityEventType::Failed.as_str().to_string()),
                                media_item_id: Set(td.media_item_id),
                                version_target_id: Set(td.version_target_id),
                                episode_id: Set(None),
                                tracked_download_id: Set(Some(td_id)),
                                source_title: Set(release_title.clone()),
                                quality: Set(quality.clone()),
                                custom_format_score: Set(td.custom_format_score),
                                protocol: Set(Some(protocol.clone())),
                                indexer_name: Set(indexer_name.clone()),
                                download_client_name: Set(client_name.clone()),
                                details_json: Set(json!({ "reason": reason }).to_string()),
                                created_at: Set(now_fixed),
                                ..Default::default()
                            }
                            .insert(tx)
                            .await?;
                            OutboxDispatcher::enqueue_in_tx(
                                tx,
                                OutboxEventInput {
                                    topic: OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string(),
                                    dedup_key: Some(format!("download_failed:{td_id}")),
                                    payload: json!({
                                        "event": "download_failed",
                                        "media_item_id": td.media_item_id.map(MediaItemId::new),
                                        "version_target_id": td.version_target_id.map(VersionTargetId::new),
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
                            Ok::<_, CoreError>(true)
                        })
                    })
                    .await?;
                if updated {
                    recovered += 1;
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

        // Point an enabled qBittorrent client at a dead local port so polling fails.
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
        // Only the >24h row should be failed; the 15-minute-old row must remain Submitting.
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
