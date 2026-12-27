//! Live download-client queue listing and removal/blocklist actions on `AcquisitionService`.
//!
//! Owns `list_queue`, `remove_queue_item`, and `remove_queue_item_with_client_control`.
//! Delegates stalled `submitting`/`importing` recovery to `queue::recovery`. Does *not* own
//! automated CDH poll cycles (`acquisition::cdh::cycle`).
//! Invariants: blocks file deletion in `read_only_mode` and runs client HTTP calls outside write TXs.

mod recovery;

use std::collections::HashMap;
use std::time::Duration as StdDuration;

use chrono::Utc;
use futures::stream::{self, StreamExt};
use marquee_db::PgLockExt;
use marquee_db::entities::{
    active_download_claims, activity_history, download_blocklist, download_clients,
    tracked_downloads,
};
use marquee_domain::{
    ActivityEventType, DownloadClientId, DownloadClientType, DownloadEvent, DownloadState,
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
}
