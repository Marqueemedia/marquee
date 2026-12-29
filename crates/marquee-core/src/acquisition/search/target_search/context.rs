//! Read-only context and eligible-indexer loader for `target_search`.
//!
//! Owns `AcquisitionService::load_target_search_context`. Does *not* execute indexer HTTP queries
//! (`target_search::execute`).
//! Invariants: emits `"skipped"` telemetry for backoff-paused indexers and validates that pinned
//! `download_client_id` protocols match the indexer's download protocol.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use marquee_db::entities::{
    download_blocklist, download_client_tags, download_clients, episodes, indexer_tags, indexers,
    media_aliases, media_external_ids, media_file_episodes, media_files, media_items,
    series_details, version_target_episodes, version_target_tags, version_targets,
};
use marquee_domain::{DownloadProtocol, IndexerId, TagId, VersionTargetId};
use sea_orm::{ColumnTrait, Condition, EntityTrait, QueryFilter, QueryOrder};

use super::TargetSearchContext;
use crate::acquisition::grab::select_download_client_by_tags;
use crate::acquisition::search::{
    IndexerSearchTelemetry, indexer_download_protocol, indexer_matches_target_tags,
};
use crate::acquisition::{AcquisitionService, SQL_IN_CHUNK_SIZE};
use crate::error::CoreError;

impl AcquisitionService {
    pub(super) async fn load_target_search_context(
        &self,
        target_id: VersionTargetId,
        interactive: bool,
        now: DateTime<Utc>,
    ) -> Result<TargetSearchContext, CoreError> {
        let conn = self.db.read().conn();
        let target = version_targets::Entity::find_by_id(target_id.as_i64())
            .one(conn)
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!("Version target {} not found", target_id.as_i64()))
            })?;
        let item = media_items::Entity::find_by_id(target.media_item_id)
            .one(conn)
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!("Media item {} not found", target.media_item_id))
            })?;
        let series_type = if item.media_type != "movie" {
            series_details::Entity::find_by_id(item.id)
                .one(conn)
                .await?
                .map(|sd| sd.series_type)
        } else {
            None
        };
        let aliases: Vec<String> = media_aliases::Entity::find()
            .filter(media_aliases::Column::MediaItemId.eq(item.id))
            .order_by_asc(media_aliases::Column::Id)
            .all(conn)
            .await?
            .into_iter()
            .map(|a| a.alias)
            .collect();
        let ext_ids = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::MediaItemId.eq(item.id))
            .all(conn)
            .await?;
        let tag_ids = version_target_tags::Entity::find()
            .filter(version_target_tags::Column::VersionTargetId.eq(target.id))
            .all(conn)
            .await?
            .into_iter()
            .map(|r| TagId::new(r.tag_id))
            .collect::<Vec<_>>();
        let existing_files = media_files::Entity::find()
            .filter(media_files::Column::VersionTargetId.eq(target.id))
            .all(conn)
            .await?;
        let mut file_ep_map: HashMap<i64, Vec<i64>> = HashMap::new();
        if !existing_files.is_empty() {
            let fids: Vec<i64> = existing_files.iter().map(|f| f.id).collect();
            for chunk in fids.chunks(SQL_IN_CHUNK_SIZE) {
                for j in media_file_episodes::Entity::find()
                    .filter(media_file_episodes::Column::MediaFileId.is_in(chunk.iter().copied()))
                    .all(conn)
                    .await?
                {
                    file_ep_map
                        .entry(j.media_file_id)
                        .or_default()
                        .push(j.episode_id);
                }
            }
        }
        let item_episodes = if item.media_type != "movie" {
            episodes::Entity::find()
                .filter(episodes::Column::MediaItemId.eq(item.id))
                .order_by_asc(episodes::Column::SeasonNumber)
                .order_by_asc(episodes::Column::EpisodeNumber)
                .all(conn)
                .await?
        } else {
            Vec::new()
        };
        let target_ep_mon: HashMap<i64, bool> = version_target_episodes::Entity::find()
            .filter(version_target_episodes::Column::VersionTargetId.eq(target.id))
            .all(conn)
            .await?
            .into_iter()
            .map(|v| (v.episode_id, v.monitored))
            .collect();
        let blocklist_rows = download_blocklist::Entity::find()
            .filter(
                Condition::any()
                    .add(download_blocklist::Column::MediaItemId.eq(item.id))
                    .add(download_blocklist::Column::MediaItemId.is_null()),
            )
            .all(conn)
            .await?;
        let mut idx_q = indexers::Entity::find()
            .filter(indexers::Column::Enabled.eq(true))
            .order_by_asc(indexers::Column::Priority)
            .order_by_asc(indexers::Column::Id);
        if interactive {
            idx_q = idx_q.filter(indexers::Column::EnableInteractiveSearch.eq(true));
        } else {
            idx_q = idx_q.filter(indexers::Column::EnableAutomaticSearch.eq(true));
        }
        let all_enabled = idx_q.all(conn).await?;
        let mut idx_tags_map: HashMap<i64, Vec<TagId>> = HashMap::new();
        if !all_enabled.is_empty() {
            let idx_ids: Vec<i64> = all_enabled.iter().map(|i| i.id).collect();
            for chunk in idx_ids.chunks(SQL_IN_CHUNK_SIZE) {
                for jt in indexer_tags::Entity::find()
                    .filter(indexer_tags::Column::IndexerId.is_in(chunk.iter().copied()))
                    .all(conn)
                    .await?
                {
                    idx_tags_map
                        .entry(jt.indexer_id)
                        .or_default()
                        .push(TagId::new(jt.tag_id));
                }
            }
        }
        let enabled_clients = download_clients::Entity::find()
            .filter(download_clients::Column::Enabled.eq(true))
            .order_by_asc(download_clients::Column::Priority)
            .order_by_asc(download_clients::Column::Id)
            .all(conn)
            .await?;
        let any_enabled_client = !enabled_clients.is_empty();
        let enabled_client_protocols: HashMap<i64, Option<DownloadProtocol>> = enabled_clients
            .iter()
            .map(|c| (c.id, c.protocol.parse::<DownloadProtocol>().ok()))
            .collect();
        let mut client_tags_map: HashMap<i64, Vec<TagId>> = HashMap::new();
        if !enabled_clients.is_empty() {
            let cids: Vec<i64> = enabled_clients.iter().map(|c| c.id).collect();
            for chunk in cids.chunks(SQL_IN_CHUNK_SIZE) {
                for jt in download_client_tags::Entity::find()
                    .filter(
                        download_client_tags::Column::DownloadClientId.is_in(chunk.iter().copied()),
                    )
                    .all(conn)
                    .await?
                {
                    client_tags_map
                        .entry(jt.download_client_id)
                        .or_default()
                        .push(TagId::new(jt.tag_id));
                }
            }
        }
        let has_matching_client = |proto: DownloadProtocol| -> bool {
            let candidates: Vec<download_clients::Model> = enabled_clients
                .iter()
                .filter(|c| c.protocol.eq_ignore_ascii_case(proto.as_str()))
                .cloned()
                .collect();
            select_download_client_by_tags(candidates, &client_tags_map, &tag_ids).is_some()
        };
        let has_torrent_client = has_matching_client(DownloadProtocol::Torrent);
        let has_usenet_client = has_matching_client(DownloadProtocol::Usenet);

        let mut skipped_telemetry = Vec::new();
        let mut tag_matched_indexers = Vec::new();
        for idx in all_enabled {
            let itags = idx_tags_map
                .get(&idx.id)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            if !indexer_matches_target_tags(itags, &tag_ids) {
                continue;
            }
            if let Some(backoff_until) = idx.backoff_until
                && backoff_until.with_timezone(&Utc) > now
            {
                skipped_telemetry.push(IndexerSearchTelemetry {
                    indexer_id: IndexerId::new(idx.id),
                    indexer_name: idx.name,
                    status: "skipped".to_string(),
                    result_count: 0,
                    latency_ms: 0,
                    error: Some(format!(
                        "Skipped: in backoff until {}",
                        backoff_until.to_rfc3339()
                    )),
                });
                continue;
            }
            if matches!(idx.protocol.as_str(), "newznab" | "torznab") {
                let cats: Vec<i32> = serde_json::from_str(&idx.categories_json).unwrap_or_default();
                if !cats.is_empty() {
                    let compatible = if item.media_type == "movie" {
                        cats.iter().any(|&c| (2000..3000).contains(&c) || c >= 100_000)
                    } else {
                        cats.iter().any(|&c| (5000..6000).contains(&c) || c >= 100_000)
                    };
                    if !compatible {
                        skipped_telemetry.push(IndexerSearchTelemetry {
                            indexer_id: IndexerId::new(idx.id),
                            indexer_name: idx.name,
                            status: "skipped".to_string(),
                            result_count: 0,
                            latency_ms: 0,
                            error: Some(format!(
                                "Skipped: configured categories do not include '{}' releases",
                                item.media_type
                            )),
                        });
                        continue;
                    }
                }
            }
            tag_matched_indexers.push(idx);
        }

        let enforce_client_availability = !interactive || any_enabled_client;
        let mut eligible_indexers = Vec::with_capacity(tag_matched_indexers.len());
        for idx in tag_matched_indexers {
            if !enforce_client_availability {
                eligible_indexers.push(idx);
                continue;
            }
            let proto = indexer_download_protocol(&idx.protocol);
            let client_ready = match idx.download_client_id {
                Some(pinned_id) => enabled_client_protocols
                    .get(&pinned_id)
                    .is_some_and(|p| *p == Some(proto)),
                None => match proto {
                    DownloadProtocol::Torrent => has_torrent_client,
                    DownloadProtocol::Usenet => has_usenet_client,
                },
            };
            if client_ready {
                eligible_indexers.push(idx);
            } else {
                let reason = if let Some(pinned_id) = idx.download_client_id {
                    match enabled_client_protocols.get(&pinned_id) {
                        Some(_) => format!(
                            "Skipped: pinned download client protocol does not match '{proto}'"
                        ),
                        None => "Skipped: pinned download client is disabled".to_string(),
                    }
                } else {
                    format!("Skipped: no enabled '{proto}' download client configured")
                };
                skipped_telemetry.push(IndexerSearchTelemetry {
                    indexer_id: IndexerId::new(idx.id),
                    indexer_name: idx.name,
                    status: "skipped".to_string(),
                    result_count: 0,
                    latency_ms: 0,
                    error: Some(reason),
                });
            }
        }

        Ok(TargetSearchContext {
            target,
            item,
            series_type,
            aliases,
            ext_ids,
            tag_ids,
            existing_files,
            file_ep_map,
            item_episodes,
            target_ep_mon,
            blocklist_rows,
            eligible_indexers,
            skipped_telemetry,
        })
    }
}
