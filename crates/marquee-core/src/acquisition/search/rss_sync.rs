//! Periodic RSS feed polling, cross-feed ranking, watermark persistence, and auto-grab triggering.
//!
//! Owns `AcquisitionService::rss_sync`, snapshot preloading on `ReadDb`, lazy per-item hydration,
//! collect-then-rank candidate selection across all polled feeds, and RSS watermark advancement.
//! Does *not* own interactive/automatic searches (`target_search`, `auto_sweep`) or delayed grab
//! execution (`acquisition::grab::delayed`).
//! Invariants: skips in `read_only_mode`, enforces `max_auto_grabs_per_hour`, polls all RSS feeds
//! before ranking/grabbing so superior releases win across feeds, and only advances watermarks
//! when processing completes without hitting hourly caps or cancellation.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use chrono::{DateTime, Duration, FixedOffset, Utc};
use marquee_db::entities::{
    download_clients, episodes, indexer_tags, indexers, media_file_episodes, media_files,
    media_items, movie_details, tracked_downloads, version_target_episodes, version_target_tags,
    version_targets,
};
use marquee_domain::parser::parse_release_name;
use marquee_domain::quality::{CompiledRuleset, QualityProfile};
use marquee_domain::{
    DownloadProtocol, FreeleechMode, IndexerId, MediaType, PropersRepacksPolicy, TagId,
    VersionTargetId,
};
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::indexers::{IndexerClient, RawRelease};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder,
    Set,
};
use tokio_util::sync::CancellationToken;

use crate::acquisition::grab::{GrabOutcome, GrabReleaseRequest, select_delay_profile_for_media_type};
use crate::acquisition::{AcquisitionService, SQL_IN_CHUNK_SIZE, classify_indexer_error};
use crate::error::CoreError;
use crate::quality::{DelayProfileView, PreferredProtocol};
use crate::settings::{AutomationSettings, CONFIG_KEY_AUTOMATION};

use super::auto_sweep::{is_episode_pre_air, is_movie_pre_air, should_skip_tba_episodes};
use super::evaluate::{TargetReleaseEvalInput, evaluate_release_for_target};
use super::matching::{
    BlocklistLookup, CatalogMatchIndex, load_effective_quality_profiles, looks_like_tv_release,
    match_release_to_item_episodes, release_matches_item_constraints,
};
use super::query_and_rank::ProtocolRanking;
use super::{
    RssSyncSummary, indexer_download_protocol, indexer_matches_target_tags,
    parse_protocol_preference,
};

struct RssSyncState {
    now: DateTime<Utc>,
    rss_indexers: Vec<indexers::Model>,
    tags_by_indexer: HashMap<i64, Vec<TagId>>,
    prefer_freeleech_map: HashMap<i64, FreeleechMode>,
    targets_by_item: HashMap<i64, Vec<version_targets::Model>>,
    catalog: CatalogMatchIndex,
    movie_details_by_item: HashMap<i64, movie_details::Model>,
    tags_by_target: HashMap<i64, Vec<TagId>>,
    blocklist: BlocklistLookup,
    ruleset: Arc<CompiledRuleset>,
    delay_profiles: Vec<DelayProfileView>,
    propers_repacks_policy: PropersRepacksPolicy,
    profiles_cache: HashMap<i64, QualityProfile>,
    bad_groups: Vec<String>,
    preferred_protocol: Option<DownloadProtocol>,
    broadcast_pre_air_guard_enabled: bool,
    availability_delay_days: i32,
    episode_title_required: marquee_domain::EpisodeTitleRequired,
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

struct RssCandidateGrab {
    target_id: i64,
    is_movie: bool,
    ep_ids: Vec<i64>,
    indexer_id: i64,
    prefers_protocol_override: bool,
    prefers_protocol_tiebreak: bool,
    is_season_pack: bool,
    quality_rank: Option<usize>,
    custom_format_score: i32,
    preferred_size_delta_tenths: Option<u32>,
    is_freeleech: bool,
    seeders: Option<i32>,
    grab_req: GrabReleaseRequest,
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

        // Phase 1: Poll all RSS feeds before evaluating/grabbing so better releases win across feeds.
        let mut polled_feeds: Vec<(usize, Vec<RawRelease>, Option<RssWatermark>)> =
            Vec::with_capacity(state.rss_indexers.len());
        for (idx_pos, idx_row) in state.rss_indexers.iter().enumerate() {
            if cancel.is_cancelled() {
                return Err(CoreError::BadRequest("RSS sync cancelled".into()));
            }
            if let Some((new_releases, top_watermark)) =
                self.poll_rss_indexer(idx_row, &mut summary).await
            {
                polled_feeds.push((idx_pos, new_releases, top_watermark));
            }
        }

        // Phase 2: Evaluate all candidate releases across all polled feeds.
        let mut candidates: Vec<RssCandidateGrab> = Vec::new();
        for (idx_pos, new_releases, _) in &polled_feeds {
            let idx_row = &state.rss_indexers[*idx_pos];
            let fl_mode = state
                .prefer_freeleech_map
                .get(&idx_row.id)
                .copied()
                .unwrap_or(FreeleechMode::None);
            for rel in new_releases {
                if cancel.is_cancelled() {
                    return Err(CoreError::BadRequest("RSS sync cancelled".into()));
                }
                self.collect_rss_candidates(
                    idx_row,
                    fl_mode,
                    rel,
                    &state,
                    &mut lazy,
                    &mut candidates,
                )
                .await?;
            }
        }

        // Phase 3: Rank candidates across all feeds using a strict total order.
        sort_rss_candidates(&mut candidates, &state.prefer_freeleech_map);

        // Phase 4: Grab best-first, skipping inferior releases for already-claimed movies/episodes.
        let mut covered_movies: HashSet<i64> = HashSet::new();
        let mut covered_target_eps: HashSet<(i64, i64)> = HashSet::new();
        let mut capped_out = false;

        for cand in candidates {
            if cancel.is_cancelled() {
                return Err(CoreError::BadRequest("RSS sync cancelled".into()));
            }
            if state.max_auto_grabs_per_hour > 0 && hourly_grabs >= state.max_auto_grabs_per_hour {
                tracing::info!(
                    hourly_grabs,
                    max_per_hour = state.max_auto_grabs_per_hour,
                    "max_auto_grabs_per_hour cap reached mid-RSS sync; stopping"
                );
                capped_out = true;
                break;
            }
            if cand.is_movie {
                if covered_movies.contains(&cand.target_id) {
                    continue;
                }
            } else if cand
                .ep_ids
                .iter()
                .any(|&eid| covered_target_eps.contains(&(cand.target_id, eid)))
            {
                continue;
            }

            let target_id = cand.target_id;
            let is_movie = cand.is_movie;
            let ep_ids = cand.ep_ids;
            match self.hold_or_grab_release(cand.grab_req).await {
                Ok(GrabOutcome::Grabbed(_)) => {
                    summary.grabs_triggered += 1;
                    hourly_grabs = hourly_grabs.saturating_add(1);
                    if is_movie {
                        covered_movies.insert(target_id);
                    } else {
                        for eid in ep_ids {
                            covered_target_eps.insert((target_id, eid));
                        }
                    }
                }
                Ok(GrabOutcome::Delayed(_)) => {
                    summary.delayed_grabs += 1;
                    hourly_grabs = hourly_grabs.saturating_add(1);
                    if is_movie {
                        covered_movies.insert(target_id);
                    } else {
                        for eid in ep_ids {
                            covered_target_eps.insert((target_id, eid));
                        }
                    }
                }
                Err(CoreError::Conflict(_)) => {}
                Err(e) => summary.errors.push(redact_secrets_in_text(&e.to_string())),
            }
        }

        // Advance watermarks only when all ranked candidates were processed without capping out.
        if !capped_out && !cancel.is_cancelled() {
            for (idx_pos, _, top_watermark) in polled_feeds {
                if let Some((top_guid, top_pub)) = top_watermark {
                    self.persist_rss_watermark(state.rss_indexers[idx_pos].id, top_guid, top_pub)
                        .await;
                }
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
                .filter(version_targets::Column::QualityProfileId.is_not_null())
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
                let msg = redact_secrets_in_text(&err.to_string());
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
                let msg = redact_secrets_in_text(&err.to_string());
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
    async fn collect_rss_candidates(
        &self,
        idx_row: &indexers::Model,
        fl_mode: FreeleechMode,
        rel: &RawRelease,
        state: &RssSyncState,
        lazy: &mut RssLazyCache,
        out: &mut Vec<RssCandidateGrab>,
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
        let mut candidate_item_ids = state.catalog.find_by_title(&parsed.title);
        let ext_matched_ids = state.catalog.ext_lookup.find_matches(rel);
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

        let looks_like_tv = looks_like_tv_release(&parsed, &rel.categories);
        for item_id in candidate_item_ids {
            let Some(item_targets) = state.targets_by_item.get(&item_id) else {
                continue;
            };
            let Some(item) = state.catalog.items_by_id.get(&item_id) else {
                continue;
            };
            if !release_matches_item_constraints(
                item,
                &parsed,
                looks_like_tv,
                state.catalog.ext_ids_by_item.get(&item_id),
                rel,
                ext_matched_ids.contains(&item_id),
            ) {
                continue;
            }
            if state
                .blocklist
                .is_blocked(item.id, &title_lower, hash_lower.as_deref())
            {
                continue;
            }

            for target in item_targets {
                if state.broadcast_pre_air_guard_enabled
                    && item.media_type == "movie"
                    && is_movie_pre_air(
                        &target.minimum_availability,
                        state.movie_details_by_item.get(&item.id),
                        state.now.date_naive(),
                        state.availability_delay_days,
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
                let target_media_type = item.media_type.parse::<MediaType>().ok();
                let delay_profile = select_delay_profile_for_media_type(
                    &state.delay_profiles,
                    tag_ids,
                    target_media_type,
                );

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
                    if state.episode_title_required != marquee_domain::EpisodeTitleRequired::Never {
                        let matched_models: Vec<&episodes::Model> = eps
                            .iter()
                            .filter_map(|eid| item_eps.iter().find(|e| e.id == eid.as_i64()))
                            .collect();
                        if should_skip_tba_episodes(
                            state.episode_title_required,
                            sp || eps.len() > 1,
                            &matched_models,
                            state.now,
                        ) {
                            continue;
                        }
                    }
                    (eps, sp)
                };

                let seadex_entry = if state.seadex_enabled && item.media_type == "anime" {
                    if let std::collections::hash_map::Entry::Vacant(e) =
                        lazy.seadex_by_item.entry(item.id)
                    {
                        let fetched = self.resolve_seadex_entry_for_item(item, None).await;
                        e.insert(fetched);
                    }
                    lazy.seadex_by_item.get(&item.id).and_then(|opt| opt.as_ref())
                } else {
                    None
                };

                let target_files = lazy
                    .existing_by_target
                    .get(&target.id)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let empty_fmap = HashMap::new();
                let empty_mon = HashMap::new();
                let f_ep_map = lazy.file_ep_by_target.get(&target.id).unwrap_or(&empty_fmap);
                let ep_mon = target_ep_mon.unwrap_or(&empty_mon);

                let eval_out = evaluate_release_for_target(&TargetReleaseEvalInput {
                    release_title: &rel.title,
                    parsed: &parsed,
                    protocol: rel.protocol,
                    size_bytes: rel.size_bytes,
                    seeders: rel.seeders,
                    info_hash: rel.info_hash.as_deref(),
                    is_freeleech: rel.is_freeleech,
                    flags: &rel.flags,
                    indexer_id: Some(IndexerId::new(idx_row.id)),
                    indexer_min_seeders: idx_row.minimum_seeders,
                    indexer_freeleech_mode: fl_mode,
                    is_blocklisted: false, // already checked above
                    item,
                    target,
                    tag_ids,
                    target_media_type,
                    matched_ep_ids: &ep_ids,
                    existing_files: target_files,
                    file_ep_map: f_ep_map,
                    target_ep_mon: ep_mon,
                    profile: Some(profile),
                    ruleset: &state.ruleset,
                    delay_profile,
                    bad_groups: &state.bad_groups,
                    seadex_entry,
                    seadex_best_bonus: Some(state.seadex_best_bonus),
                    seadex_preferred_bonus: Some(state.seadex_preferred_bonus),
                    propers_repacks_policy: state.propers_repacks_policy,
                    require_profile: true,
                });
                if !eval_out.rejections.is_empty() {
                    continue;
                }

                let protocol_ranking = match state.preferred_protocol {
                    Some(pref) => ProtocolRanking::Override(pref),
                    None => match delay_profile.map(|dp| dp.preferred_protocol) {
                        Some(PreferredProtocol::Usenet) => {
                            ProtocolRanking::Tiebreaker(DownloadProtocol::Usenet)
                        }
                        Some(PreferredProtocol::Torrent) => {
                            ProtocolRanking::Tiebreaker(DownloadProtocol::Torrent)
                        }
                        _ => ProtocolRanking::None,
                    },
                };

                let ep_ids_raw: Vec<i64> = ep_ids.iter().map(|e| e.as_i64()).collect();
                let grab_req = GrabReleaseRequest {
                    version_target_id: VersionTargetId::new(target.id),
                    episode_ids: ep_ids,
                    release_title: rel.title.clone(),
                    download_url: rel.download_url.clone(),
                    protocol: rel.protocol,
                    indexer_id: Some(IndexerId::new(idx_row.id)),
                    indexer_name: Some(idx_row.name.clone()),
                    download_client_id: None,
                    quality: Some(eval_out.eval.quality),
                    custom_format_score: Some(eval_out.eval.custom_format_score),
                    size_bytes: rel.size_bytes.and_then(|s| i64::try_from(s).ok()),
                    published_at: rel.published_at,
                    info_hash: rel.info_hash.clone(),
                    is_season_pack,
                    bypass_delay: false,
                    fallback_triggered: false,
                };

                let prefers_protocol_override =
                    matches!(protocol_ranking, ProtocolRanking::Override(pref) if rel.protocol == pref);
                let prefers_protocol_tiebreak =
                    matches!(protocol_ranking, ProtocolRanking::Tiebreaker(pref) if rel.protocol == pref);

                out.push(RssCandidateGrab {
                    target_id: target.id,
                    is_movie: item.media_type == "movie",
                    ep_ids: ep_ids_raw,
                    indexer_id: idx_row.id,
                    prefers_protocol_override,
                    prefers_protocol_tiebreak,
                    is_season_pack,
                    quality_rank: eval_out.eval.quality_rank,
                    custom_format_score: eval_out.eval.custom_format_score,
                    preferred_size_delta_tenths: eval_out.eval.preferred_size_delta_tenths,
                    is_freeleech: rel.is_freeleech,
                    seeders: rel.seeders,
                    grab_req,
                });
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

fn sort_rss_candidates(
    candidates: &mut [RssCandidateGrab],
    prefer_freeleech_map: &HashMap<i64, FreeleechMode>,
) {
    candidates.sort_by(|a, b| {
        b.prefers_protocol_override
            .cmp(&a.prefers_protocol_override)
            .then_with(|| b.is_season_pack.cmp(&a.is_season_pack))
            .then_with(|| {
                a.quality_rank
                    .unwrap_or(usize::MAX)
                    .cmp(&b.quality_rank.unwrap_or(usize::MAX))
            })
            .then_with(|| b.custom_format_score.cmp(&a.custom_format_score))
            .then_with(|| {
                a.preferred_size_delta_tenths
                    .unwrap_or(u32::MAX)
                    .cmp(&b.preferred_size_delta_tenths.unwrap_or(u32::MAX))
            })
            .then_with(|| {
                b.prefers_protocol_tiebreak
                    .cmp(&a.prefers_protocol_tiebreak)
            })
            .then_with(|| {
                let a_fl = prefer_freeleech_map
                    .get(&a.indexer_id)
                    .copied()
                    .unwrap_or(FreeleechMode::None)
                    == FreeleechMode::Prefer
                    && a.is_freeleech;
                let b_fl = prefer_freeleech_map
                    .get(&b.indexer_id)
                    .copied()
                    .unwrap_or(FreeleechMode::None)
                    == FreeleechMode::Prefer
                    && b.is_freeleech;
                b_fl.cmp(&a_fl)
            })
            .then_with(|| b.seeders.unwrap_or(0).cmp(&a.seeders.unwrap_or(0)))
    });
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

    #[test]
    fn sort_rss_candidates_is_total_order_across_mixed_target_protocol_preferences() {
        let mk = |target_id: i64,
                  prefers_protocol_override: bool,
                  prefers_protocol_tiebreak: bool,
                  seeders: i32| RssCandidateGrab {
            target_id,
            is_movie: true,
            ep_ids: Vec::new(),
            indexer_id: 1,
            prefers_protocol_override,
            prefers_protocol_tiebreak,
            is_season_pack: false,
            quality_rank: Some(2),
            custom_format_score: 100,
            preferred_size_delta_tenths: Some(5),
            is_freeleech: false,
            seeders: Some(seeders),
            grab_req: GrabReleaseRequest {
                version_target_id: VersionTargetId::new(target_id),
                episode_ids: Vec::new(),
                release_title: format!("T{target_id}"),
                download_url: "magnet:?xt=urn:btih:1111111111111111111111111111111111111111"
                    .to_string(),
                protocol: DownloadProtocol::Torrent,
                indexer_id: None,
                indexer_name: None,
                download_client_id: None,
                quality: None,
                custom_format_score: None,
                size_bytes: None,
                published_at: None,
                info_hash: None,
                is_season_pack: false,
                bypass_delay: false,
                fallback_triggered: false,
            },
        };

        let mut cands = Vec::new();
        for i in 0..40 {
            cands.push(mk(i, i % 5 == 0, i % 2 == 0, (i % 7) as i32));
        }
        let fl_map = HashMap::new();
        sort_rss_candidates(&mut cands, &fl_map);
        // Override candidates must sort strictly ahead of non-override tiebreak candidates.
        assert!(cands[0].prefers_protocol_override);
        assert!(
            cands
                .windows(2)
                .all(|w| w[0].prefers_protocol_override >= w[1].prefers_protocol_override)
        );
    }
}
