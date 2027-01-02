//! Live download-client queue listing and removal/blocklist actions on `AcquisitionService`.
//!
//! Owns `list_queue`, `remove_queue_item`, and `remove_queue_item_with_client_control`.
//! Delegates stalled `submitting`/`importing` recovery to `queue::recovery`. Does *not* own
//! automated CDH poll cycles (`acquisition::cdh::cycle`).
//! Invariants: blocks file deletion in `read_only_mode` and runs client HTTP calls outside write TXs.

mod recovery;

use std::collections::{HashMap, HashSet};
use std::time::Duration as StdDuration;

use chrono::Utc;
use futures::stream::{self, StreamExt};
use marquee_db::PgLockExt;
use marquee_db::entities::{
    active_download_claims, activity_history, download_blocklist, download_clients,
    tracked_downloads, version_targets,
};
use marquee_domain::{
    ActivityEventType, BlocklistId, DownloadClientId, DownloadClientType, DownloadEvent,
    DownloadProtocol, DownloadState, TrackedDownloadId,
};
use marquee_integrations::downloads::{QueueItem, client_external_ids_match};
use marquee_integrations::http::redact_secrets_in_text;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use serde_json::json;

use super::{QueueEntryView, apply_mapped_path, external_ids_match, load_tracked_episodes_map};
use crate::acquisition::AcquisitionService;
use crate::acquisition::grab::{TrackedDownloadView, model_to_tracked_view};
use crate::error::CoreError;
use crate::events::DomainEvent;

impl AcquisitionService {
    pub async fn list_queue(&self) -> Result<Vec<QueueEntryView>, CoreError> {
        let (clients, all_clients_by_id, active_rows, ep_map) = {
            let conn = self.db.read().conn();
            let all_clients = download_clients::Entity::find()
                .order_by_asc(download_clients::Column::Priority)
                .all(conn)
                .await?;
            let enabled_clients: Vec<download_clients::Model> =
                all_clients.iter().filter(|c| c.enabled).cloned().collect();
            let by_id: HashMap<i64, download_clients::Model> =
                all_clients.into_iter().map(|c| (c.id, c)).collect();
            let active_rows = tracked_downloads::Entity::find()
                .filter(
                    tracked_downloads::Column::State.is_not_in(["imported", "failed", "removed"]),
                )
                .order_by_asc(tracked_downloads::Column::Id)
                .all(conn)
                .await?;
            let ep_map = load_tracked_episodes_map(conn, &active_rows).await?;
            (enabled_clients, by_id, active_rows, ep_map)
        };
        let mappings = self.load_remote_path_rules().await?;

        let mut tracked_by_client: HashMap<i64, Vec<(String, TrackedDownloadView)>> =
            HashMap::new();
        let mut tracked_exact: HashMap<(i64, String), TrackedDownloadView> = HashMap::new();
        let mut unmatched_tracked: Vec<(tracked_downloads::Model, TrackedDownloadView)> =
            Vec::with_capacity(active_rows.len());
        for r in active_rows {
            let eps = ep_map.get(&r.id).cloned().unwrap_or_default();
            let view = model_to_tracked_view(r.clone(), eps);
            let is_seeding = r.state == DownloadState::ImportedSeeding.as_str();
            if let (Some(cid), Some(ext_id)) = (r.client_id, r.external_id.clone()) {
                let norm = ext_id.trim().to_ascii_lowercase();
                if !norm.is_empty() {
                    // Prefer active (non-seeding) rows over imported_seeding when multiple
                    // versions share (client_id, external_id) under Migration 0032.
                    tracked_exact
                        .entry((cid, norm.clone()))
                        .and_modify(|existing| {
                            if existing.state == DownloadState::ImportedSeeding && !is_seeding {
                                *existing = view.clone();
                            }
                        })
                        .or_insert_with(|| view.clone());
                    let bucket = tracked_by_client.entry(cid).or_default();
                    if is_seeding {
                        bucket.push((norm, view.clone()));
                    } else {
                        bucket.insert(0, (norm, view.clone()));
                    }
                }
            }
            unmatched_tracked.push((r, view));
        }

        let mut list_futs = Vec::with_capacity(clients.len());
        for c in &clients {
            let Ok(adapter) = self.build_client_adapter(c) else {
                continue;
            };
            let cid = c.id;
            let cname = c.name.clone();
            let base_url = c.base_url.clone();
            list_futs.push(async move {
                let items =
                    match tokio::time::timeout(StdDuration::from_secs(8), adapter.list_queue()).await
                    {
                        Ok(Ok(items)) => items,
                        Ok(Err(err)) => {
                            tracing::warn!(
                                client_id = cid,
                                client_name = %cname,
                                error = %redact_secrets_in_text(&format!("{err:#}")),
                                "list_queue failed to poll download client"
                            );
                            return None;
                        }
                        Err(_) => {
                            tracing::warn!(
                                client_id = cid,
                                client_name = %cname,
                                "list_queue timed out after 8s polling download client"
                            );
                            return None;
                        }
                    };
                Some((cid, base_url, items))
            });
        }
        let fetched: Vec<(i64, String, Vec<QueueItem>)> = stream::iter(list_futs)
            .buffer_unordered(4)
            .filter_map(|opt| async move { opt })
            .collect()
            .await;

        let mut entries = Vec::new();
        let mut matched_td_ids: HashSet<i64> = HashSet::new();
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
                if let Some(ref td_view) = tracked {
                    matched_td_ids.insert(td_view.id.as_i64());
                }
                entries.push(QueueEntryView {
                    item: item.clone(),
                    tracked_download: tracked,
                });
            }
        }

        // Surface non-terminal tracked downloads missing from live client queues (e.g. Blackhole
        // watch-folder jobs awaiting pickup, NeedsManualImport items, or offline clients).
        for (td, view) in unmatched_tracked {
            if matched_td_ids.contains(&td.id) {
                continue;
            }
            let client_row = td.client_id.and_then(|cid| all_clients_by_id.get(&cid));
            let state = td
                .state
                .parse::<DownloadState>()
                .unwrap_or(DownloadState::Queued);
            let (status, progress_pct) = match state {
                DownloadState::NeedsManualImport => ("completed", 100.0),
                DownloadState::Importing => ("importing", 100.0),
                DownloadState::ImportedSeeding => ("seeding", 100.0),
                DownloadState::Relocating => ("moving", 100.0),
                DownloadState::Downloading => ("downloading", 0.0),
                _ => ("queued", 0.0),
            };
            let protocol = td
                .protocol
                .parse::<DownloadProtocol>()
                .unwrap_or(DownloadProtocol::Torrent);
            let client_type = client_row
                .and_then(|c| c.client_type.parse::<DownloadClientType>().ok())
                .unwrap_or(if protocol == DownloadProtocol::Usenet {
                    DownloadClientType::Sabnzbd
                } else {
                    DownloadClientType::Qbittorrent
                });
            let size_bytes = td.size_bytes.and_then(|v| u64::try_from(v).ok()).unwrap_or(0);
            let remaining_bytes = if progress_pct >= 100.0 { 0 } else { size_bytes };
            entries.push(QueueEntryView {
                item: QueueItem {
                    client_id: td.client_id.unwrap_or(0).to_string(),
                    client_name: client_row
                        .map(|c| c.name.clone())
                        .unwrap_or_else(|| "Unknown".to_string()),
                    client_type,
                    protocol,
                    external_id: td
                        .external_id
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| format!("tracked:{}", td.id)),
                    title: td.release_title,
                    category: td.category,
                    labels: Vec::new(),
                    status: status.to_string(),
                    status_detail: Some(state.as_str().to_string()),
                    size_bytes,
                    remaining_bytes,
                    progress_pct,
                    download_speed_bps: 0,
                    eta_seconds: None,
                    seed_ratio: None,
                    seed_time_secs: None,
                    is_metadata_stalled: false,
                    is_stalled: false,
                    seeder_count: None,
                    remote_output_path: None,
                    mapped_output_path: None,
                    output_path_is_shared_root: false,
                    fatal_tracker_error: None,
                    is_actively_uploading: false,
                    error_message: td.status_message,
                },
                tracked_download: Some(view),
            });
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
        self.remove_queue_item_inner(
            None,
            client_id,
            external_id,
            remove_from_client,
            delete_files,
            blocklist,
        )
        .await
    }

    /// Removes a specific tracked download queue item without affecting sibling versions
    /// sharing `(client_id, external_id)` across libraries.
    pub async fn remove_tracked_queue_item_with_client_control(
        &self,
        tracked_download_id: TrackedDownloadId,
        client_id: DownloadClientId,
        external_id: &str,
        remove_from_client: bool,
        delete_files: bool,
        blocklist: bool,
    ) -> Result<(), CoreError> {
        self.remove_queue_item_inner(
            Some(tracked_download_id),
            client_id,
            external_id,
            remove_from_client,
            delete_files,
            blocklist,
        )
        .await
    }

    async fn remove_queue_item_inner(
        &self,
        target_td_id: Option<TrackedDownloadId>,
        client_id: DownloadClientId,
        external_id: &str,
        remove_from_client: bool,
        delete_files: bool,
        blocklist: bool,
    ) -> Result<(), CoreError> {
        let synthetic_td_id = external_id
            .strip_prefix("tracked:")
            .and_then(|s| s.parse::<i64>().ok())
            .filter(|&id| id > 0);
        if let (Some(tid), Some(syn_id)) = (target_td_id, synthetic_td_id)
            && tid.as_i64() != syn_id
        {
            return Err(CoreError::NotFound(format!(
                "Tracked download {} not found",
                tid.as_i64()
            )));
        }

        let is_synthetic = synthetic_td_id.is_some();
        let client_row = if is_synthetic {
            if client_id.as_i64() > 0 {
                download_clients::Entity::find_by_id(client_id.as_i64())
                    .one(self.db.read().conn())
                    .await?
            } else {
                None
            }
        } else {
            if remove_from_client && delete_files {
                let media_cfg =
                    crate::media_fs::load_media_management_config(&self.config_store).await?;
                if media_cfg.read_only_mode {
                    return Err(CoreError::Forbidden(
                        "Read-Only Safe Mode is enabled; deleting download files from the client is blocked"
                            .to_string(),
                    ));
                }
            }
            Some(
                download_clients::Entity::find_by_id(client_id.as_i64())
                    .one(self.db.read().conn())
                    .await?
                    .ok_or_else(|| {
                        CoreError::NotFound(format!(
                            "Download client {} not found",
                            client_id.as_i64()
                        ))
                    })?,
            )
        };

        let client_type = client_row
            .as_ref()
            .and_then(|c| c.client_type.parse::<DownloadClientType>().ok());

        if let Some(tid) = target_td_id {
            let td_opt = tracked_downloads::Entity::find_by_id(tid.as_i64())
                .one(self.db.read().conn())
                .await?;
            let Some(td_row) = td_opt else {
                return Err(CoreError::NotFound(format!(
                    "Tracked download {} not found",
                    tid.as_i64()
                )));
            };
            if !is_synthetic && td_row.client_id != Some(client_id.as_i64()) {
                return Err(CoreError::NotFound(format!(
                    "Tracked download {} not found on client {}",
                    tid.as_i64(),
                    client_id.as_i64()
                )));
            }
            let cur_state = td_row
                .state
                .parse::<DownloadState>()
                .unwrap_or(DownloadState::Queued);
            if matches!(
                cur_state,
                DownloadState::Imported
                    | DownloadState::Importing
                    | DownloadState::Relocating
                    | DownloadState::Removed
            ) || (blocklist && cur_state == DownloadState::ImportedSeeding)
            {
                return Err(CoreError::Conflict(format!(
                    "Cannot remove download in state '{}' (blocklist={blocklist})",
                    cur_state.as_str()
                )));
            }
        }

        let has_sibling = if let (Some(tid), Some(c_row)) = (target_td_id, client_row.as_ref())
            && !is_synthetic
        {
            self.has_non_terminal_sibling_for_external_id(
                tid.as_i64(),
                c_row.id,
                client_type,
                external_id,
            )
            .await?
        } else {
            false
        };

        if remove_from_client
            && !is_synthetic
            && !has_sibling
            && let Some(c_row) = client_row.as_ref()
        {
            let adapter = self.build_client_adapter(c_row)?;
            adapter
                .remove(external_id, delete_files)
                .await
                .map_err(|e| {
                    CoreError::BadRequest(format!(
                        "Failed removing download '{}' from '{}': {}",
                        external_id,
                        c_row.name,
                        redact_secrets_in_text(&format!("{e:#}"))
                    ))
                })?;
        }

        let now = Utc::now().fixed_offset();
        let client_id_raw = client_row.as_ref().map(|c| c.id).unwrap_or(0);
        let client_name = client_row
            .as_ref()
            .map(|c| c.name.clone())
            .unwrap_or_else(|| "Unknown".to_string());
        let ext_id_owned = external_id.to_string();
        let target_td_raw = target_td_id.map(TrackedDownloadId::as_i64);

        // Pre-peek sorted distinct version_target_ids so canonical PG lock order
        // (version_targets SHARE -> sorted tracked_downloads UPDATE) is respected.
        let mut peek_target_ids: Vec<i64> = {
            let conn = self.db.read().conn();
            let q = if let Some(tid) = target_td_raw.or(synthetic_td_id) {
                tracked_downloads::Entity::find()
                    .filter(tracked_downloads::Column::Id.eq(tid))
                    .all(conn)
                    .await?
            } else {
                tracked_downloads::Entity::find()
                    .filter(tracked_downloads::Column::ClientId.eq(client_id_raw))
                    .filter(
                        tracked_downloads::Column::State
                            .is_not_in(["imported", "failed", "removed"]),
                    )
                    .all(conn)
                    .await?
            };
            q.into_iter()
                .filter_map(|t| t.version_target_id)
                .collect()
        };
        peek_target_ids.sort_unstable();
        peek_target_ids.dedup();

        self.db
            .write_tx_retry(|tx| {
                let client_name = client_name.clone();
                let ext_id_owned = ext_id_owned.clone();
                let peek_target_ids = peek_target_ids.clone();
                Box::pin(async move {
                    if !peek_target_ids.is_empty() {
                        let _ = version_targets::Entity::find()
                            .filter(version_targets::Column::Id.is_in(peek_target_ids))
                            .order_by_asc(version_targets::Column::Id)
                            .lock_shared_pg(tx)
                            .all(tx)
                            .await?;
                    }
                    let matched_rows: Vec<_> = if let Some(tid) = target_td_raw.or(synthetic_td_id)
                    {
                        tracked_downloads::Entity::find()
                            .filter(tracked_downloads::Column::Id.eq(tid))
                            .filter(
                                tracked_downloads::Column::State
                                    .is_not_in(["imported", "failed", "removed"]),
                            )
                            .order_by_asc(tracked_downloads::Column::Id)
                            .lock_exclusive_pg(tx)
                            .all(tx)
                            .await?
                    } else {
                        tracked_downloads::Entity::find()
                            .filter(tracked_downloads::Column::ClientId.eq(client_id_raw))
                            .filter(
                                tracked_downloads::Column::State
                                    .is_not_in(["imported", "failed", "removed"]),
                            )
                            .order_by_asc(tracked_downloads::Column::Id)
                            .lock_exclusive_pg(tx)
                            .all(tx)
                            .await?
                            .into_iter()
                            .filter(|t| {
                                t.external_id.as_deref().is_some_and(|e| {
                                    external_ids_match(client_type, &ext_id_owned, e)
                                })
                            })
                            .collect()
                    };

                    for td in matched_rows {
                        let td_id = td.id;
                        let cur_state = td
                            .state
                            .parse::<DownloadState>()
                            .unwrap_or(DownloadState::Queued);
                        if matches!(
                            cur_state,
                            DownloadState::Imported
                                | DownloadState::Importing
                                | DownloadState::Relocating
                                | DownloadState::Removed
                        ) || (blocklist && cur_state == DownloadState::ImportedSeeding)
                        {
                            continue;
                        }
                        let event = if blocklist {
                            match cur_state {
                                DownloadState::Submitting => DownloadEvent::SubmitFailed,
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
                            let ep_ids =
                                crate::acquisition::history::episodes::load_tracked_download_episode_ids_tx(
                                    tx, td_id,
                                )
                                .await?;
                            let bl_id = if let Some(existing_id) =
                                crate::acquisition::history::find_existing_blocklist_id_tx(
                                    tx,
                                    td.media_item_id,
                                    &td.release_title,
                                    td.external_id.as_deref(),
                                )
                                .await?
                            {
                                existing_id
                            } else {
                                let bl = download_blocklist::ActiveModel {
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
                                BlocklistId::new(bl.id)
                            };
                            crate::acquisition::history::episodes::record_blocklist_episodes_tx(
                                tx,
                                bl_id.as_i64(),
                                &ep_ids,
                            )
                            .await?;

                            let hist = activity_history::ActiveModel {
                                event_type: Set(ActivityEventType::Blocklisted.as_str().to_string()),
                                media_item_id: Set(td.media_item_id),
                                version_target_id: Set(td.version_target_id),
                                episode_id: Set(ep_ids.first().copied()),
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
                            crate::acquisition::history::episodes::record_activity_history_episodes_tx(
                                tx, hist.id, &ep_ids,
                            )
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
}
