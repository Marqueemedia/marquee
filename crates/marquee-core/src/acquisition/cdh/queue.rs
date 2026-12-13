use std::collections::{BTreeSet, HashMap, HashSet};

use chrono::{Duration, Utc};
use marquee_db::entities::{
    active_download_claims, activity_history, download_blocklist, download_clients,
    tracked_downloads,
};
use marquee_domain::{ActivityEventType, DownloadClientId, DownloadEvent, DownloadState};
use marquee_integrations::downloads::QueueItem;
use marquee_integrations::http::redact_urls_in_text;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use serde_json::json;

use crate::acquisition::AcquisitionService;
use crate::acquisition::grab::{TrackedDownloadView, model_to_tracked_view};
use crate::error::CoreError;
use crate::events::DomainEvent;

use super::{
    QueueEntryView, apply_mapped_path, category_matches, load_tracked_episodes_map,
    normalize_match_title,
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

        let mut tracked_by_key: HashMap<(i64, String), TrackedDownloadView> = HashMap::new();
        for r in active_rows {
            if let (Some(cid), Some(ext_id)) = (r.client_id, r.external_id.clone()) {
                let eps = ep_map.get(&r.id).cloned().unwrap_or_default();
                tracked_by_key.insert(
                    (cid, ext_id.to_ascii_lowercase()),
                    model_to_tracked_view(r, eps),
                );
            }
        }

        let mut entries = Vec::new();
        for c in clients {
            let adapter = match self.build_client_adapter(&c) {
                Ok(a) => a,
                Err(_) => continue,
            };
            let Ok(mut items) = adapter.list_queue().await else {
                continue;
            };
            let cid_str = c.id.to_string();
            for item in &mut items {
                apply_mapped_path(&c.base_url, &cid_str, item, &mappings);
                let tracked = tracked_by_key
                    .get(&(c.id, item.external_id.to_ascii_lowercase()))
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
                        redact_urls_in_text(&e.to_string())
                    ))
                })?;
        }

        let now = Utc::now().fixed_offset();
        let ext_lower = external_id.trim().to_ascii_lowercase();
        let matched = tracked_downloads::Entity::find()
            .filter(tracked_downloads::Column::ClientId.eq(client_row.id))
            .filter(tracked_downloads::Column::State.is_not_in(["imported", "failed", "removed"]))
            .all(self.db.read().conn())
            .await?
            .into_iter()
            .find(|t| {
                t.external_id
                    .as_deref()
                    .is_some_and(|e| e.eq_ignore_ascii_case(&ext_lower))
            });

        if let Some(td) = matched {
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
            if let Ok(next_state) = cur_state.transition(event) {
                let td_id = td.id;
                let client_name = client_row.name.clone();
                let _ = self
                    .db
                    .write_tx(|tx| {
                        Box::pin(async move {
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
                                return Ok::<_, CoreError>(());
                            }
                            let Some(row) =
                                tracked_downloads::Entity::find_by_id(td_id).one(tx).await?
                            else {
                                return Ok::<_, CoreError>(());
                            };

                            active_download_claims::Entity::delete_many()
                                .filter(
                                    active_download_claims::Column::TrackedDownloadId.eq(td_id),
                                )
                                .exec(tx)
                                .await?;

                            if blocklist {
                                download_blocklist::ActiveModel {
                                    media_item_id: Set(row.media_item_id),
                                    indexer_name: Set(row.indexer_name.clone()),
                                    protocol: Set(row.protocol.clone()),
                                    release_title: Set(row.release_title.clone()),
                                    download_id: Set(row.external_id.clone()),
                                    reason: Set("Removed and blocklisted from queue".to_string()),
                                    created_at: Set(now),
                                    ..Default::default()
                                }
                                .insert(tx)
                                .await?;

                                activity_history::ActiveModel {
                                    event_type: Set(
                                        ActivityEventType::Blocklisted.as_str().to_string(),
                                    ),
                                    media_item_id: Set(row.media_item_id),
                                    version_target_id: Set(row.version_target_id),
                                    episode_id: Set(None),
                                    tracked_download_id: Set(Some(td_id)),
                                    source_title: Set(row.release_title),
                                    quality: Set(row.quality),
                                    custom_format_score: Set(row.custom_format_score),
                                    protocol: Set(Some(row.protocol)),
                                    indexer_name: Set(row.indexer_name),
                                    download_client_name: Set(Some(client_name)),
                                    details_json: Set(
                                        json!({ "external_id": row.external_id }).to_string(),
                                    ),
                                    created_at: Set(now),
                                    ..Default::default()
                                }
                                .insert(tx)
                                .await?;
                            }
                            Ok::<_, CoreError>(())
                        })
                    })
                    .await;
            }
        }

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
        let clients: HashMap<i64, download_clients::Model> = if client_ids.is_empty() {
            HashMap::new()
        } else {
            download_clients::Entity::find()
                .filter(download_clients::Column::Id.is_in(client_ids))
                .filter(download_clients::Column::Enabled.eq(true))
                .all(self.db.read().conn())
                .await?
                .into_iter()
                .map(|c| (c.id, c))
                .collect()
        };

        let mut queues_by_client: HashMap<i64, Vec<QueueItem>> = HashMap::new();
        for (cid, client_row) in &clients {
            if let Ok(adapter) = self.build_client_adapter(client_row)
                && let Ok(items) = adapter.list_queue().await
            {
                queues_by_client.insert(*cid, items);
            }
        }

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

        let mut recovered = 0usize;
        for td in stale_submitting {
            let matched_ext = td.client_id.and_then(|cid| {
                queues_by_client.get(&cid).and_then(|items| {
                    if let Some(ext) = td.external_id.as_deref().filter(|s| !s.trim().is_empty()) {
                        return items
                            .iter()
                            .find(|i| i.external_id.eq_ignore_ascii_case(ext.trim()))
                            .map(|i| i.external_id.clone());
                    }
                    let want_title = normalize_match_title(&td.release_title);
                    items
                        .iter()
                        .find(|i| {
                            !claimed_ext.contains(&(cid, i.external_id.to_ascii_lowercase()))
                                && normalize_match_title(&i.title) == want_title
                                && category_matches(
                                    td.category.as_deref(),
                                    i.category.as_deref(),
                                    &i.labels,
                                )
                        })
                        .map(|i| i.external_id.clone())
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
                        claimed_ext.insert((cid, ext_id.to_ascii_lowercase()));
                    }
                    recovered += 1;
                }
            } else {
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
                                source_title: Set(release_title),
                                quality: Set(quality),
                                custom_format_score: Set(td.custom_format_score),
                                protocol: Set(Some(protocol)),
                                indexer_name: Set(indexer_name),
                                download_client_name: Set(client_name),
                                details_json: Set(json!({ "reason": reason }).to_string()),
                                created_at: Set(now_fixed),
                                ..Default::default()
                            }
                            .insert(tx)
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
