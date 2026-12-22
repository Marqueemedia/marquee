//! Periodic RSS feed polling, catalog matching, watermark persistence, and auto-grab triggering.
//!
//! Owns `AcquisitionService::rss_sync`, snapshot preloading on `ReadDb`, lazy per-item hydration,
//! and RSS watermark advancement. Does *not* own interactive/automatic searches (`target_search`,
//! `auto_sweep`) or delayed grab execution (`acquisition::grab::delayed`).
//! Invariants: skips in `read_only_mode`, enforces `max_auto_grabs_per_hour`, and runs RSS HTTP fetches outside write TXs.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use chrono::{DateTime, Duration, FixedOffset, Utc};
use marquee_db::entities::{
    download_blocklist, download_clients, episodes, indexer_tags, indexers, media_aliases,
    media_external_ids, media_file_episodes, media_files, media_items, movie_details,
    tracked_downloads, version_target_episodes, version_target_tags, version_targets,
};
use marquee_domain::parser::{
    parse_release_name, release_matches_target_edition, release_matches_target_language,
};
use marquee_domain::quality::release_profiles::evaluate_release_profiles;
use marquee_domain::quality::{
    CompiledRuleset, QualityProfile, ScoreContext, effective_profile_for_target_language,
    score_release_with_context,
};
use marquee_domain::{DownloadProtocol, FreeleechMode, IndexerId, TagId, VersionTargetId};
use marquee_integrations::http::redact_urls_in_text;
use marquee_integrations::indexers::{IndexerClient, RawRelease};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder,
    Set,
};
use tokio_util::sync::CancellationToken;

use crate::acquisition::grab::{GrabOutcome, GrabReleaseRequest};
use crate::acquisition::{AcquisitionService, SQL_IN_CHUNK_SIZE, classify_indexer_error};
use crate::error::CoreError;
use crate::quality::profile_view_to_domain;
use crate::settings::{AutomationSettings, CONFIG_KEY_AUTOMATION};

use super::auto_sweep::{is_episode_pre_air, is_movie_pre_air};
use super::matching::{
    ExternalIdLookup, ItemExternalIds, UpgradeTargetContext, candidate_eval_for_upgrade,
    evaluate_upgrade_over_target, looks_like_tv_release, match_release_to_item_episodes,
    normalize_candidate_size_bytes, normalize_match_title, normalized_title_variants,
    release_external_id_matches,
};
use super::{
    RssSyncSummary, indexer_download_protocol, indexer_matches_target_tags,
    parse_protocol_preference,
};

struct RssSyncState {
    now: DateTime<Utc>,
    rss_indexers: Vec<indexers::Model>,
    tags_by_indexer: HashMap<i64, Vec<TagId>>,
    targets_by_item: HashMap<i64, Vec<version_targets::Model>>,
    items_by_id: HashMap<i64, media_items::Model>,
    movie_details_by_item: HashMap<i64, movie_details::Model>,
    alias_map: HashMap<String, Vec<i64>>,
    ext_ids_by_item: HashMap<i64, ItemExternalIds>,
    ext_lookup: ExternalIdLookup,
    tags_by_target: HashMap<i64, Vec<TagId>>,
    block_titles: HashMap<Option<i64>, HashSet<String>>,
    block_hashes: HashMap<Option<i64>, HashSet<String>>,
    ruleset: Arc<CompiledRuleset>,
    profiles_cache: HashMap<i64, QualityProfile>,
    bad_groups: Vec<String>,
    preferred_protocol: Option<DownloadProtocol>,
    broadcast_pre_air_guard_enabled: bool,
    seadex_enabled: bool,
    seadex_best_bonus: i32,
    seadex_preferred_bonus: i32,
    max_auto_grabs_per_hour: usize,
    initial_hourly_grabs: usize,
}

#[derive(Default)]
struct RssLazyCache {
    episodes_by_item: HashMap<i64, Vec<episodes::Model>>,
    existing_by_target: HashMap<i64, Vec<media_files::Model>>,
    file_ep_by_target: HashMap<i64, HashMap<i64, Vec<i64>>>,
    ep_mon_by_target: HashMap<i64, HashMap<i64, bool>>,
    seadex_by_item: HashMap<i64, Option<marquee_integrations::quality_sync::SeaDexEntry>>,
}

type RssWatermark = (String, Option<DateTime<FixedOffset>>);

impl AcquisitionService {
    pub async fn rss_sync(&self, cancel: CancellationToken) -> Result<RssSyncSummary, CoreError> {
        if crate::media_fs::load_media_management_config(&self.config_store)
            .await?
            .read_only_mode
        {
            tracing::warn!("Read-Only Safe Mode is enabled; skipping RSS sync");
            return Ok(RssSyncSummary::default());
        }

        let now = Utc::now();
        let Some(state) = self.load_rss_sync_state(now).await? else {
            return Ok(RssSyncSummary::default());
        };

        let mut lazy = RssLazyCache::default();
        let mut summary = RssSyncSummary::default();
        let mut hourly_grabs = state.initial_hourly_grabs;

        for idx_row in &state.rss_indexers {
            if cancel.is_cancelled() {
                return Err(CoreError::BadRequest("RSS sync cancelled".into()));
            }
            if state.max_auto_grabs_per_hour > 0 && hourly_grabs >= state.max_auto_grabs_per_hour {
                tracing::info!(
                    hourly_grabs,
                    max_per_hour = state.max_auto_grabs_per_hour,
                    "max_auto_grabs_per_hour cap reached mid-RSS sync; stopping"
                );
                break;
            }
            let Some((mut new_releases, top_watermark)) =
                self.poll_rss_indexer(idx_row, &mut summary).await
            else {
                continue;
            };

            if let Some(pref) = state.preferred_protocol {
                new_releases.sort_by(|a, b| {
                    let a_pref = a.protocol == pref;
                    let b_pref = b.protocol == pref;
                    b_pref.cmp(&a_pref)
                });
            }

            let fl_mode = idx_row
                .freeleech_mode
                .parse::<FreeleechMode>()
                .unwrap_or(FreeleechMode::None);

            for rel in new_releases {
                if cancel.is_cancelled() {
                    return Err(CoreError::BadRequest("RSS sync cancelled".into()));
                }
                if state.max_auto_grabs_per_hour > 0
                    && hourly_grabs >= state.max_auto_grabs_per_hour
                {
                    tracing::info!(
                        hourly_grabs,
                        max_per_hour = state.max_auto_grabs_per_hour,
                        "max_auto_grabs_per_hour cap reached mid-RSS sync; stopping"
                    );
                    return Ok(summary);
                }
                self.process_rss_release(
                    idx_row,
                    fl_mode,
                    &rel,
                    &state,
                    &mut lazy,
                    &mut hourly_grabs,
                    &mut summary,
                )
                .await?;
            }

            if let Some((top_guid, top_pub)) = top_watermark {
                self.persist_rss_watermark(idx_row.id, top_guid, top_pub)
                    .await;
            }
        }

        Ok(summary)
    }

    async fn load_rss_sync_state(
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
        let broadcast_pre_air_guard_enabled = auto_cfg.broadcast_pre_air_guard_enabled;

        let (
            initial_hourly_grabs,
            rss_indexers,
            tags_by_indexer,
            targets,
            items_by_id,
            movie_details_by_item,
            alias_map,
            ext_ids_by_item,
            ext_lookup,
            tags_by_target,
            block_titles,
            block_hashes,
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
            let enabled_client_ids: HashSet<i64> = enabled_clients.iter().map(|c| c.id).collect();
            let enabled_protocols: HashSet<DownloadProtocol> = enabled_clients
                .iter()
                .filter_map(|c| c.protocol.parse::<DownloadProtocol>().ok())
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
                .filter(|idx| match idx.download_client_id {
                    Some(pinned_id) => enabled_client_ids.contains(&pinned_id),
                    None => enabled_protocols.contains(&indexer_download_protocol(&idx.protocol)),
                })
                .collect();
            if rss_indexers.is_empty() {
                return Ok(None);
            }

            let targets = version_targets::Entity::find()
                .filter(version_targets::Column::Monitored.eq(true))
                .filter(
                    Condition::any()
                        .add(version_targets::Column::MissingMonitoredCount.gt(0))
                        .add(version_targets::Column::CutoffMet.eq(false)),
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

            let mut items_by_id: HashMap<i64, media_items::Model> = HashMap::new();
            for chunk in item_ids.chunks(SQL_IN_CHUNK_SIZE) {
                for item in media_items::Entity::find()
                    .filter(media_items::Column::Id.is_in(chunk.iter().copied()))
                    .all(conn)
                    .await?
                {
                    items_by_id.insert(item.id, item);
                }
            }

            let mut alias_map: HashMap<String, Vec<i64>> = HashMap::new();
            for item in items_by_id.values() {
                for norm in normalized_title_variants(&item.title) {
                    alias_map.entry(norm).or_default().push(item.id);
                }
            }
            for chunk in item_ids.chunks(SQL_IN_CHUNK_SIZE) {
                for alias in media_aliases::Entity::find()
                    .filter(media_aliases::Column::MediaItemId.is_in(chunk.iter().copied()))
                    .all(conn)
                    .await?
                {
                    for norm in normalized_title_variants(&alias.alias) {
                        alias_map.entry(norm).or_default().push(alias.media_item_id);
                    }
                }
            }

            let mut ext_by_item_rows: HashMap<i64, Vec<media_external_ids::Model>> = HashMap::new();
            for chunk in item_ids.chunks(SQL_IN_CHUNK_SIZE) {
                for row in media_external_ids::Entity::find()
                    .filter(media_external_ids::Column::MediaItemId.is_in(chunk.iter().copied()))
                    .all(conn)
                    .await?
                {
                    ext_by_item_rows
                        .entry(row.media_item_id)
                        .or_default()
                        .push(row);
                }
            }
            let mut ext_ids_by_item: HashMap<i64, ItemExternalIds> = HashMap::new();
            let mut ext_lookup = ExternalIdLookup::default();
            for (iid, rows) in ext_by_item_rows {
                let parsed_ext = ItemExternalIds::from_rows(&rows);
                for v in &parsed_ext.tmdb_ids {
                    ext_lookup.tmdb.entry(*v).or_default().push(iid);
                }
                for v in &parsed_ext.tvdb_ids {
                    ext_lookup.tvdb.entry(*v).or_default().push(iid);
                }
                for v in &parsed_ext.imdb_ids {
                    ext_lookup.imdb.entry(v.clone()).or_default().push(iid);
                }
                ext_ids_by_item.insert(iid, parsed_ext);
            }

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

            let mut blocklist_rows = download_blocklist::Entity::find()
                .filter(download_blocklist::Column::MediaItemId.is_null())
                .all(conn)
                .await?;
            for chunk in item_ids.chunks(SQL_IN_CHUNK_SIZE) {
                blocklist_rows.extend(
                    download_blocklist::Entity::find()
                        .filter(download_blocklist::Column::MediaItemId.is_in(chunk.iter().copied()))
                        .all(conn)
                        .await?,
                );
            }
            let mut block_titles: HashMap<Option<i64>, HashSet<String>> = HashMap::new();
            let mut block_hashes: HashMap<Option<i64>, HashSet<String>> = HashMap::new();
            for b in blocklist_rows {
                block_titles
                    .entry(b.media_item_id)
                    .or_default()
                    .insert(b.release_title.trim().to_ascii_lowercase());
                if let Some(h) = b.download_id.as_deref() {
                    let h_norm = h.trim().to_ascii_lowercase();
                    if !h_norm.is_empty() {
                        block_hashes
                            .entry(b.media_item_id)
                            .or_default()
                            .insert(h_norm);
                    }
                }
            }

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
                items_by_id,
                movie_details_by_item,
                alias_map,
                ext_ids_by_item,
                ext_lookup,
                tags_by_target,
                block_titles,
                block_hashes,
            )
        };

        let mut targets_by_item: HashMap<i64, Vec<version_targets::Model>> = HashMap::new();
        for t in targets {
            targets_by_item.entry(t.media_item_id).or_default().push(t);
        }

        let ruleset = self.quality.compiled_ruleset().await?;
        let global_limits = self.quality.global_size_limits().await?;
        let mut profiles_cache: HashMap<i64, QualityProfile> = HashMap::new();
        for prof in self.quality.list_profiles().await? {
            let effective = profile_view_to_domain(&prof).with_global_size_limits(&global_limits);
            profiles_cache.insert(prof.id.as_i64(), effective);
        }
        let bad_groups = self.quality.active_bad_groups().await;
        let preferred_protocol = parse_protocol_preference(&auto_cfg.protocol_preference);
        let mut rss_indexers = rss_indexers;
        if let Some(pref) = preferred_protocol {
            sort_rss_indexers_by_protocol(&mut rss_indexers, pref);
        }

        Ok(Some(RssSyncState {
            now,
            rss_indexers,
            tags_by_indexer,
            targets_by_item,
            items_by_id,
            movie_details_by_item,
            alias_map,
            ext_ids_by_item,
            ext_lookup,
            tags_by_target,
            block_titles,
            block_hashes,
            ruleset,
            profiles_cache,
            bad_groups,
            preferred_protocol,
            broadcast_pre_air_guard_enabled,
            seadex_enabled: auto_cfg.seadex_enabled,
            seadex_best_bonus: auto_cfg.seadex_best_bonus,
            seadex_preferred_bonus: auto_cfg.seadex_preferred_bonus,
            max_auto_grabs_per_hour,
            initial_hourly_grabs,
        }))
    }

    async fn poll_rss_indexer(
        &self,
        idx_row: &indexers::Model,
        summary: &mut RssSyncSummary,
    ) -> Option<(Vec<RawRelease>, Option<RssWatermark>)> {
        let client = match self.build_indexer_adapter(idx_row) {
            Ok(c) => c,
            Err(err) => {
                let msg = redact_urls_in_text(&err.to_string());
                self.record_indexer_outcome(idx_row.id, false, 0, Some(msg.clone()), None, true)
                    .await;
                summary.errors.push(format!("{}: {}", idx_row.name, msg));
                return None;
            }
        };
        let cats: Vec<i32> = serde_json::from_str(&idx_row.categories_json).unwrap_or_default();
        let started = Instant::now();
        let fetched = match client.rss(&cats).await {
            Ok(items) => {
                let latency = i32::try_from(started.elapsed().as_millis()).unwrap_or(i32::MAX);
                self.record_indexer_outcome(idx_row.id, true, latency, None, None, false)
                    .await;
                summary.indexers_polled += 1;
                items
            }
            Err(err) => {
                let latency = i32::try_from(started.elapsed().as_millis()).unwrap_or(i32::MAX);
                let (retry_after, is_local) = classify_indexer_error(&err);
                let msg = redact_urls_in_text(&err.to_string());
                self.record_indexer_outcome(
                    idx_row.id,
                    false,
                    latency,
                    Some(msg.clone()),
                    retry_after,
                    is_local,
                )
                .await;
                summary.errors.push(format!("{}: {}", idx_row.name, msg));
                return None;
            }
        };

        let mut new_releases = Vec::new();
        for rel in fetched {
            if idx_row.last_rss_guid.as_deref() == Some(rel.guid.as_str()) {
                break;
            }
            if idx_row.last_rss_guid.is_some()
                && let Some(last_pub) = idx_row.last_rss_pub_date
                && let Some(rel_pub) = rel.published_at
                && rel_pub.fixed_offset() < last_pub
            {
                continue;
            }
            new_releases.push(rel);
        }
        summary.releases_fetched += new_releases.len();

        let top_watermark = new_releases
            .iter()
            .filter(|r| r.published_at.is_some())
            .max_by_key(|r| r.published_at)
            .or_else(|| new_releases.first())
            .map(|r| (r.guid.clone(), r.published_at.map(|dt| dt.fixed_offset())));

        Some((new_releases, top_watermark))
    }

    #[allow(clippy::too_many_arguments)]
    async fn process_rss_release(
        &self,
        idx_row: &indexers::Model,
        fl_mode: FreeleechMode,
        rel: &RawRelease,
        state: &RssSyncState,
        lazy: &mut RssLazyCache,
        hourly_grabs: &mut usize,
        summary: &mut RssSyncSummary,
    ) -> Result<(), CoreError> {
        if rel.protocol == DownloadProtocol::Torrent
            && idx_row.minimum_seeders > 0
            && rel.seeders.unwrap_or(0) < idx_row.minimum_seeders
        {
            return Ok(());
        }
        if fl_mode == FreeleechMode::Only && !rel.is_freeleech {
            return Ok(());
        }
        let parsed = parse_release_name(&rel.title);
        let norm_title = normalize_match_title(&parsed.title);
        let mut candidate_item_ids: BTreeSet<i64> = state
            .alias_map
            .get(&norm_title)
            .into_iter()
            .flatten()
            .copied()
            .collect();
        let ext_matched_ids = state.ext_lookup.find_matches(rel);
        candidate_item_ids.extend(ext_matched_ids.iter().copied());
        if candidate_item_ids.is_empty() {
            return Ok(());
        }

        let title_lower = rel.title.trim().to_ascii_lowercase();
        let hash_lower = rel
            .info_hash
            .as_deref()
            .map(|h| h.trim().to_ascii_lowercase());
        let idx_tags = state
            .tags_by_indexer
            .get(&idx_row.id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        for item_id in candidate_item_ids {
            let Some(item_targets) = state.targets_by_item.get(&item_id) else {
                continue;
            };
            let Some(item) = state.items_by_id.get(&item_id) else {
                continue;
            };
            if item.media_type == "movie" && looks_like_tv_release(&parsed, &rel.categories) {
                continue;
            }
            if let Some(ext) = state.ext_ids_by_item.get(&item_id)
                && release_external_id_matches(ext, rel) == Some(false)
            {
                continue;
            }
            let ext_confirmed = ext_matched_ids.contains(&item_id);
            if !ext_confirmed
                && let (Some(ry), Some(iy)) = (parsed.year, item.year)
                && (ry - iy).abs() > 1
            {
                continue;
            }

            let is_blocklisted = [None, Some(item.id)].into_iter().any(|scope| {
                state
                    .block_titles
                    .get(&scope)
                    .is_some_and(|set| set.contains(&title_lower))
                    || hash_lower.as_deref().is_some_and(|h| {
                        state
                            .block_hashes
                            .get(&scope)
                            .is_some_and(|set| set.contains(h))
                    })
            });
            if is_blocklisted {
                continue;
            }

            for target in item_targets {
                if state.max_auto_grabs_per_hour > 0
                    && *hourly_grabs >= state.max_auto_grabs_per_hour
                {
                    return Ok(());
                }
                if state.broadcast_pre_air_guard_enabled
                    && item.media_type == "movie"
                    && is_movie_pre_air(
                        &target.minimum_availability,
                        state.movie_details_by_item.get(&item.id),
                        state.now.date_naive(),
                    )
                {
                    continue;
                }
                let Some(pid) = target.quality_profile_id else {
                    continue;
                };
                let Some(profile) = state.profiles_cache.get(&pid) else {
                    continue;
                };

                let tag_ids = state
                    .tags_by_target
                    .get(&target.id)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                if !indexer_matches_target_tags(idx_tags, tag_ids) {
                    continue;
                }
                if !evaluate_release_profiles(
                    &rel.title,
                    Some(IndexerId::new(idx_row.id)),
                    tag_ids,
                    &state.ruleset,
                )
                .is_empty()
                {
                    continue;
                }

                self.ensure_rss_target_details_loaded(item, target.id, lazy)
                    .await?;

                let target_ep_mon = lazy.ep_mon_by_target.get(&target.id);
                let (ep_ids, is_season_pack) = if item.media_type == "movie" {
                    (Vec::new(), false)
                } else {
                    let item_eps = lazy
                        .episodes_by_item
                        .get(&item.id)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    let (eps, sp) =
                        match_release_to_item_episodes(&item.media_type, &parsed, item_eps);
                    if eps.is_empty() {
                        continue;
                    }
                    if !eps.iter().any(|eid| {
                        target_ep_mon
                            .and_then(|m| m.get(&eid.as_i64()).copied())
                            .unwrap_or(true)
                    }) {
                        continue;
                    }
                    if state.broadcast_pre_air_guard_enabled
                        && eps.iter().all(|eid| {
                            item_eps
                                .iter()
                                .find(|e| e.id == eid.as_i64())
                                .is_some_and(|e| is_episode_pre_air(e, state.now))
                        })
                    {
                        continue;
                    }
                    (eps, sp)
                };

                if let Some(req_lang) = target
                    .preferred_language
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    && !release_matches_target_language(&rel.title, &parsed, req_lang)
                {
                    continue;
                }
                if let Some(req_ed) = target
                    .edition
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    && !release_matches_target_edition(&rel.title, &parsed, req_ed)
                {
                    continue;
                }

                let seadex_match = if state.seadex_enabled && item.media_type == "anime" {
                    if let std::collections::hash_map::Entry::Vacant(e) =
                        lazy.seadex_by_item.entry(item.id)
                    {
                        let fetched = self.resolve_seadex_entry_for_item(item, None).await;
                        e.insert(fetched);
                    }
                    lazy.seadex_by_item
                        .get(&item.id)
                        .and_then(|opt| opt.as_ref())
                        .and_then(|entry| {
                            marquee_integrations::quality_sync::match_release_to_seadex(
                                entry,
                                rel.info_hash.as_deref(),
                                &parsed,
                            )
                        })
                } else {
                    None
                };

                let eff_profile = effective_profile_for_target_language(
                    profile,
                    target.preferred_language.as_deref(),
                );
                let normalized_size = normalize_candidate_size_bytes(rel.size_bytes, ep_ids.len());
                let ctx = ScoreContext {
                    size_bytes: normalized_size,
                    runtime_mins: item.runtime_mins,
                    indexer_flags: &rel.flags,
                    original_language: item.original_language.as_deref(),
                    community_bad_groups: &state.bad_groups,
                    seadex_match: seadex_match.as_ref(),
                    seadex_best_bonus: Some(state.seadex_best_bonus),
                    seadex_preferred_bonus: Some(state.seadex_preferred_bonus),
                };
                let eval =
                    score_release_with_context(&rel.title, eff_profile.as_ref(), &state.ruleset, &ctx);
                if !eval.accepted {
                    continue;
                }

                let target_files = lazy
                    .existing_by_target
                    .get(&target.id)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let empty_fmap = HashMap::new();
                let empty_mon = HashMap::new();
                let f_ep_map = lazy.file_ep_by_target.get(&target.id).unwrap_or(&empty_fmap);
                let ep_mon = target_ep_mon.unwrap_or(&empty_mon);
                let upgrade_eval = candidate_eval_for_upgrade(
                    &rel.title,
                    &eval,
                    &rel.flags,
                    normalized_size,
                    item.runtime_mins,
                    item.original_language.as_deref(),
                    &state.bad_groups,
                    seadex_match.as_ref(),
                    Some(state.seadex_best_bonus),
                    Some(state.seadex_preferred_bonus),
                    eff_profile.as_ref(),
                    &state.ruleset,
                );
                let (upgrade_ok, _, _) = evaluate_upgrade_over_target(
                    &upgrade_eval,
                    &UpgradeTargetContext {
                        matched_ep_ids: &ep_ids,
                        existing_files: target_files,
                        file_ep_map: f_ep_map,
                        target_ep_mon: ep_mon,
                        runtime_mins: item.runtime_mins,
                        original_language: item.original_language.as_deref(),
                        community_bad_groups: &state.bad_groups,
                        profile: eff_profile.as_ref(),
                        ruleset: &state.ruleset,
                    },
                );
                if !upgrade_ok {
                    continue;
                }

                let grab_req = GrabReleaseRequest {
                    version_target_id: VersionTargetId::new(target.id),
                    episode_ids: ep_ids,
                    release_title: rel.title.clone(),
                    download_url: rel.download_url.clone(),
                    protocol: rel.protocol,
                    indexer_id: Some(IndexerId::new(idx_row.id)),
                    indexer_name: Some(idx_row.name.clone()),
                    download_client_id: None,
                    quality: Some(eval.quality),
                    custom_format_score: Some(eval.custom_format_score),
                    size_bytes: rel.size_bytes.and_then(|s| i64::try_from(s).ok()),
                    published_at: rel.published_at,
                    info_hash: rel.info_hash.clone(),
                    is_season_pack,
                    bypass_delay: false,
                    fallback_triggered: false,
                };

                match self.hold_or_grab_release(grab_req).await {
                    Ok(GrabOutcome::Grabbed(_)) => {
                        summary.grabs_triggered += 1;
                        *hourly_grabs = hourly_grabs.saturating_add(1);
                    }
                    Ok(GrabOutcome::Delayed(_)) => {
                        summary.delayed_grabs += 1;
                        *hourly_grabs = hourly_grabs.saturating_add(1);
                    }
                    Err(CoreError::Conflict(_)) => {}
                    Err(e) => summary.errors.push(redact_urls_in_text(&e.to_string())),
                }
            }
        }

        Ok(())
    }

    async fn ensure_rss_target_details_loaded(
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
            lazy.episodes_by_item.insert(item.id, eps);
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

    async fn persist_rss_watermark(
        &self,
        idx_id: i64,
        top_guid: String,
        top_pub: Option<DateTime<FixedOffset>>,
    ) {
        let _ = self
            .db
            .write_tx(|tx| {
                let top_guid = top_guid.clone();
                Box::pin(async move {
                    if let Some(row) = indexers::Entity::find_by_id(idx_id).one(tx).await? {
                        let mut active: indexers::ActiveModel = row.into();
                        active.last_rss_guid = Set(Some(top_guid));
                        active.last_rss_pub_date = Set(top_pub);
                        active.update(tx).await?;
                    }
                    Ok::<_, CoreError>(())
                })
            })
            .await;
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
        assert!(indexer_matches_preferred_protocol("newznab", DownloadProtocol::Usenet));
        assert!(!indexer_matches_preferred_protocol("torznab", DownloadProtocol::Usenet));
        assert!(!indexer_matches_preferred_protocol("torrent_rss", DownloadProtocol::Usenet));
        assert!(indexer_matches_preferred_protocol("torznab", DownloadProtocol::Torrent));
        assert!(indexer_matches_preferred_protocol("torrent_rss", DownloadProtocol::Torrent));
        assert!(!indexer_matches_preferred_protocol("newznab", DownloadProtocol::Torrent));
    }
}
