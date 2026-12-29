//! Read-only RSS sync snapshot loading and lazy per-target hydration cache.
//!
//! Owns `RssSyncState`, `RssLazyCache`, `load_rss_sync_state`, and `ensure_rss_target_details_loaded`.
//! Does *not* poll indexers (`rss_sync::mod`) or evaluate/rank candidates (`rss_sync::candidates`).
//! Invariant: validates pinned `download_client_id` protocol compatibility against the indexer's
//! protocol so mismatched pins never trigger doomed RSS grabs.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use marquee_db::entities::{
    download_clients, episodes, indexer_tags, indexers, media_file_episodes, media_files,
    media_items, movie_details, series_details, tracked_downloads, version_target_episodes,
    version_target_tags, version_targets,
};
use marquee_domain::quality::{CompiledRuleset, QualityProfile};
use marquee_domain::{DownloadProtocol, FreeleechMode, PropersRepacksPolicy, TagId};
use sea_orm::{ColumnTrait, Condition, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder};

use crate::acquisition::search::matching::{
    BlocklistLookup, CatalogMatchIndex, load_effective_quality_profiles,
};
use crate::acquisition::search::{indexer_download_protocol, parse_protocol_preference};
use crate::acquisition::{AcquisitionService, SQL_IN_CHUNK_SIZE};
use crate::error::CoreError;
use crate::quality::DelayProfileView;
use crate::settings::{AutomationSettings, CONFIG_KEY_AUTOMATION};

pub(super) struct RssSyncState {
    pub(super) now: DateTime<Utc>,
    pub(super) rss_indexers: Vec<indexers::Model>,
    pub(super) tags_by_indexer: HashMap<i64, Vec<TagId>>,
    pub(super) prefer_freeleech_map: HashMap<i64, FreeleechMode>,
    pub(super) targets_by_item: HashMap<i64, Vec<version_targets::Model>>,
    pub(super) catalog: CatalogMatchIndex,
    pub(super) movie_details_by_item: HashMap<i64, movie_details::Model>,
    pub(super) tags_by_target: HashMap<i64, Vec<TagId>>,
    pub(super) blocklist: BlocklistLookup,
    pub(super) ruleset: Arc<CompiledRuleset>,
    pub(super) delay_profiles: Vec<DelayProfileView>,
    pub(super) propers_repacks_policy: PropersRepacksPolicy,
    pub(super) profiles_cache: HashMap<i64, QualityProfile>,
    pub(super) bad_groups: Vec<String>,
    pub(super) preferred_protocol: Option<DownloadProtocol>,
    pub(super) broadcast_pre_air_guard_enabled: bool,
    pub(super) availability_delay_days: i32,
    pub(super) episode_title_required: marquee_domain::EpisodeTitleRequired,
    pub(super) seadex_enabled: bool,
    pub(super) seadex_best_bonus: i32,
    pub(super) seadex_preferred_bonus: i32,
    pub(super) max_auto_grabs_per_hour: usize,
    pub(super) max_concurrent_downloads: Option<u64>,
    pub(super) initial_hourly_grabs: usize,
}

#[derive(Default)]
pub(super) struct RssLazyCache {
    pub(super) episodes_by_item: HashMap<i64, Vec<episodes::Model>>,
    pub(super) ep_runtime_by_item: HashMap<i64, HashMap<i64, i32>>,
    pub(super) existing_by_target: HashMap<i64, Vec<media_files::Model>>,
    pub(super) file_ep_by_target: HashMap<i64, HashMap<i64, Vec<i64>>>,
    pub(super) ep_mon_by_target: HashMap<i64, HashMap<i64, bool>>,
    pub(super) seadex_by_item:
        HashMap<i64, (bool, Option<marquee_integrations::quality_sync::SeaDexEntry>)>,
    pub(super) is_daily_by_item: HashMap<i64, bool>,
}

impl AcquisitionService {
    pub(super) async fn load_rss_sync_state(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Option<RssSyncState>, CoreError> {
        let auto_cfg: AutomationSettings = self
            .config_store
            .get_json(CONFIG_KEY_AUTOMATION)
            .await
            .ok()
            .flatten()
            .map(|(_, v)| v)
            .unwrap_or_default();
        let max_auto_grabs_per_hour =
            usize::try_from(auto_cfg.max_auto_grabs_per_hour.max(0)).unwrap_or(0);
        let max_concurrent_downloads = (auto_cfg.max_concurrent_downloads > 0)
            .then(|| u64::try_from(auto_cfg.max_concurrent_downloads).unwrap_or(100));
        if let Some(cap) = max_concurrent_downloads
            && self.active_download_count().await.unwrap_or(0) >= cap
        {
            tracing::info!(
                cap,
                "max_concurrent_downloads cap reached; skipping RSS sync without advancing watermarks"
            );
            return Ok(None);
        }
        let broadcast_pre_air_guard_enabled = auto_cfg.broadcast_pre_air_guard_enabled;
        let media_cfg = crate::media_fs::load_media_management_config(&self.config_store)
            .await
            .unwrap_or_default();

        let (
            initial_hourly_grabs,
            rss_indexers,
            tags_by_indexer,
            targets,
            catalog,
            movie_details_by_item,
            tags_by_target,
            blocklist,
        ) = {
            let conn = self.db.read().conn();
            let initial_hourly_grabs = if max_auto_grabs_per_hour > 0 {
                let since = (now - Duration::hours(1)).fixed_offset();
                let count = tracked_downloads::Entity::find()
                    .filter(tracked_downloads::Column::GrabbedAt.gte(since))
                    .count(conn)
                    .await?;
                usize::try_from(count).unwrap_or(usize::MAX)
            } else {
                0
            };
            if max_auto_grabs_per_hour > 0 && initial_hourly_grabs >= max_auto_grabs_per_hour {
                tracing::info!(
                    hourly_grabs = initial_hourly_grabs,
                    max_per_hour = max_auto_grabs_per_hour,
                    "max_auto_grabs_per_hour cap reached; skipping RSS sync"
                );
                return Ok(None);
            }
            let enabled_clients = download_clients::Entity::find()
                .filter(download_clients::Column::Enabled.eq(true))
                .all(conn)
                .await?;
            if enabled_clients.is_empty() {
                return Ok(None);
            }
            let enabled_client_protocols: HashMap<i64, Option<DownloadProtocol>> = enabled_clients
                .iter()
                .map(|c| (c.id, c.protocol.parse::<DownloadProtocol>().ok()))
                .collect();
            let enabled_protocols: HashSet<DownloadProtocol> = enabled_client_protocols
                .values()
                .filter_map(|p| *p)
                .collect();

            let all_idx = indexers::Entity::find()
                .filter(indexers::Column::Enabled.eq(true))
                .filter(indexers::Column::EnableRss.eq(true))
                .order_by_asc(indexers::Column::Priority)
                .all(conn)
                .await?;
            let rss_indexers: Vec<indexers::Model> = all_idx
                .into_iter()
                .filter(|idx| {
                    idx.backoff_until
                        .is_none_or(|dt| dt.with_timezone(&Utc) <= now)
                })
                .filter(|idx| {
                    let proto = indexer_download_protocol(&idx.protocol);
                    match idx.download_client_id {
                        Some(pinned_id) => enabled_client_protocols
                            .get(&pinned_id)
                            .is_some_and(|p| *p == Some(proto)),
                        None => enabled_protocols.contains(&proto),
                    }
                })
                .collect();
            if rss_indexers.is_empty() {
                return Ok(None);
            }

            let targets = version_targets::Entity::find()
                .filter(version_targets::Column::Monitored.eq(true))
                .filter(version_targets::Column::QualityProfileId.is_not_null())
                .filter(
                    Condition::any()
                        .add(version_targets::Column::MissingMonitoredCount.gt(0))
                        .add(version_targets::Column::CutoffMet.eq(false))
                        // Include caught-up ongoing series whose future episodes may have just
                        // crossed their air date since the last rollup recomputation.
                        .add(sea_orm::ExprTrait::lt(
                            sea_orm::sea_query::Expr::col(
                                version_targets::Column::AvailableEpisodeCount,
                            ),
                            sea_orm::sea_query::Expr::col(
                                version_targets::Column::MonitoredEpisodeCount,
                            ),
                        )),
                )
                .all(conn)
                .await?;
            if targets.is_empty() {
                return Ok(None);
            }

            let item_ids: Vec<i64> = targets
                .iter()
                .map(|t| t.media_item_id)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            let target_ids: Vec<i64> = targets.iter().map(|t| t.id).collect();

            let catalog = CatalogMatchIndex::load(conn, &item_ids, true).await?;

            let mut tags_by_indexer: HashMap<i64, Vec<TagId>> = HashMap::new();
            let rss_idx_ids: Vec<i64> = rss_indexers.iter().map(|i| i.id).collect();
            for chunk in rss_idx_ids.chunks(SQL_IN_CHUNK_SIZE) {
                for jt in indexer_tags::Entity::find()
                    .filter(indexer_tags::Column::IndexerId.is_in(chunk.iter().copied()))
                    .all(conn)
                    .await?
                {
                    tags_by_indexer
                        .entry(jt.indexer_id)
                        .or_default()
                        .push(TagId::new(jt.tag_id));
                }
            }

            let mut tags_by_target: HashMap<i64, Vec<TagId>> = HashMap::new();
            for chunk in target_ids.chunks(SQL_IN_CHUNK_SIZE) {
                for jt in version_target_tags::Entity::find()
                    .filter(version_target_tags::Column::VersionTargetId.is_in(chunk.iter().copied()))
                    .all(conn)
                    .await?
                {
                    tags_by_target
                        .entry(jt.version_target_id)
                        .or_default()
                        .push(TagId::new(jt.tag_id));
                }
            }

            let blocklist = BlocklistLookup::load(conn, &item_ids).await?;

            let mut movie_details_by_item: HashMap<i64, movie_details::Model> = HashMap::new();
            if broadcast_pre_air_guard_enabled {
                for chunk in item_ids.chunks(SQL_IN_CHUNK_SIZE) {
                    for md in movie_details::Entity::find()
                        .filter(movie_details::Column::MediaItemId.is_in(chunk.iter().copied()))
                        .all(conn)
                        .await?
                    {
                        movie_details_by_item.insert(md.media_item_id, md);
                    }
                }
            }

            (
                initial_hourly_grabs,
                rss_indexers,
                tags_by_indexer,
                targets,
                catalog,
                movie_details_by_item,
                tags_by_target,
                blocklist,
            )
        };

        let mut targets_by_item: HashMap<i64, Vec<version_targets::Model>> = HashMap::new();
        for t in targets {
            targets_by_item.entry(t.media_item_id).or_default().push(t);
        }

        let ruleset = self.quality.compiled_ruleset().await?;
        let delay_profiles = self.quality.list_delay_profiles().await.unwrap_or_default();
        let profiles_cache = load_effective_quality_profiles(&self.quality).await?;
        let bad_groups = self.quality.active_bad_groups().await;
        let preferred_protocol = parse_protocol_preference(&auto_cfg.protocol_preference);
        let mut rss_indexers = rss_indexers;
        if let Some(pref) = preferred_protocol {
            sort_rss_indexers_by_protocol(&mut rss_indexers, pref);
        }
        let prefer_freeleech_map: HashMap<i64, FreeleechMode> = rss_indexers
            .iter()
            .map(|i| {
                (
                    i.id,
                    i.freeleech_mode
                        .parse::<FreeleechMode>()
                        .unwrap_or(FreeleechMode::None),
                )
            })
            .collect();

        Ok(Some(RssSyncState {
            now,
            rss_indexers,
            tags_by_indexer,
            prefer_freeleech_map,
            targets_by_item,
            catalog,
            movie_details_by_item,
            tags_by_target,
            blocklist,
            ruleset,
            delay_profiles,
            propers_repacks_policy: auto_cfg.propers_repacks_policy,
            profiles_cache,
            bad_groups,
            preferred_protocol,
            broadcast_pre_air_guard_enabled,
            availability_delay_days: media_cfg.availability_delay_days,
            episode_title_required: media_cfg.episode_title_required,
            seadex_enabled: auto_cfg.seadex_enabled,
            seadex_best_bonus: auto_cfg.seadex_best_bonus,
            seadex_preferred_bonus: auto_cfg.seadex_preferred_bonus,
            max_auto_grabs_per_hour,
            max_concurrent_downloads,
            initial_hourly_grabs,
        }))
    }

    pub(super) async fn ensure_rss_target_details_loaded(
        &self,
        item: &media_items::Model,
        target_id: i64,
        lazy: &mut RssLazyCache,
    ) -> Result<(), CoreError> {
        let conn = self.db.read().conn();
        if item.media_type != "movie" && !lazy.episodes_by_item.contains_key(&item.id) {
            let eps = episodes::Entity::find()
                .filter(episodes::Column::MediaItemId.eq(item.id))
                .order_by_asc(episodes::Column::SeasonNumber)
                .order_by_asc(episodes::Column::EpisodeNumber)
                .all(conn)
                .await?;
            let runtimes: HashMap<i64, i32> = eps
                .iter()
                .filter_map(|e| e.runtime_mins.filter(|&m| m > 0).map(|m| (e.id, m)))
                .collect();
            lazy.ep_runtime_by_item.insert(item.id, runtimes);
            lazy.episodes_by_item.insert(item.id, eps);
            let is_daily = series_details::Entity::find_by_id(item.id)
                .one(conn)
                .await?
                .is_some_and(|sd| sd.series_type.eq_ignore_ascii_case("daily"));
            lazy.is_daily_by_item.insert(item.id, is_daily);
        }
        if let std::collections::hash_map::Entry::Vacant(e) =
            lazy.existing_by_target.entry(target_id)
        {
            let files = media_files::Entity::find()
                .filter(media_files::Column::VersionTargetId.eq(target_id))
                .all(conn)
                .await?;
            let mut f_ep_map: HashMap<i64, Vec<i64>> = HashMap::new();
            if !files.is_empty() {
                let fids: Vec<i64> = files.iter().map(|f| f.id).collect();
                for chunk in fids.chunks(SQL_IN_CHUNK_SIZE) {
                    for j in media_file_episodes::Entity::find()
                        .filter(
                            media_file_episodes::Column::MediaFileId.is_in(chunk.iter().copied()),
                        )
                        .all(conn)
                        .await?
                    {
                        f_ep_map
                            .entry(j.media_file_id)
                            .or_default()
                            .push(j.episode_id);
                    }
                }
            }
            let ep_mon: HashMap<i64, bool> = version_target_episodes::Entity::find()
                .filter(version_target_episodes::Column::VersionTargetId.eq(target_id))
                .all(conn)
                .await?
                .into_iter()
                .map(|v| (v.episode_id, v.monitored))
                .collect();
            e.insert(files);
            lazy.file_ep_by_target.insert(target_id, f_ep_map);
            lazy.ep_mon_by_target.insert(target_id, ep_mon);
        }
        Ok(())
    }
}

fn indexer_matches_preferred_protocol(protocol_str: &str, pref: DownloadProtocol) -> bool {
    indexer_download_protocol(protocol_str) == pref
}

fn sort_rss_indexers_by_protocol(indexers: &mut [indexers::Model], pref: DownloadProtocol) {
    indexers.sort_by(|a, b| {
        let a_pref = indexer_matches_preferred_protocol(&a.protocol, pref);
        let b_pref = indexer_matches_preferred_protocol(&b.protocol, pref);
        b_pref
            .cmp(&a_pref)
            .then_with(|| a.priority.cmp(&b.priority))
            .then_with(|| a.id.cmp(&b.id))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexer_protocol_preference_matcher_maps_newznab_and_torznab() {
        assert!(indexer_matches_preferred_protocol(
            "newznab",
            DownloadProtocol::Usenet
        ));
        assert!(!indexer_matches_preferred_protocol(
            "torznab",
            DownloadProtocol::Usenet
        ));
        assert!(!indexer_matches_preferred_protocol(
            "torrent_rss",
            DownloadProtocol::Usenet
        ));
        assert!(indexer_matches_preferred_protocol(
            "torznab",
            DownloadProtocol::Torrent
        ));
        assert!(indexer_matches_preferred_protocol(
            "torrent_rss",
            DownloadProtocol::Torrent
        ));
        assert!(!indexer_matches_preferred_protocol(
            "newznab",
            DownloadProtocol::Torrent
        ));
    }
}
