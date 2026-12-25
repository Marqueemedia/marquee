//! Automatic single-target search-and-grab and scheduled missing/upgrade backlog sweeps.
//!
//! Owns `auto_search_and_grab*`, missing/upgrade sweep orchestration, pre-air release guards,
//! active download counting, and bulk search pacing on `AcquisitionService`. Does *not* own
//! low-level indexer querying (`query_and_rank`) or RSS feed polling (`rss_sync`).
//! Invariants: respects `broadcast_pre_air_guard_enabled`, season-pack precedence, and `CancellationToken`.

use std::collections::{HashMap, HashSet};
use std::time::Duration as StdDuration;

use chrono::{DateTime, Duration, NaiveDate, Utc};
use marquee_db::entities::{
    download_clients, episodes, indexers, media_items, movie_details, tracked_downloads,
    version_targets,
};
use marquee_domain::{
    DownloadProtocol, DownloadState, EpisodeId, EpisodeTitleRequired, VersionTargetId,
};
use marquee_integrations::http::redact_urls_in_text;
use sea_orm::sea_query::NullOrdering;
use sea_orm::{
    ColumnTrait, Condition, EntityTrait, Order, PaginatorTrait, QueryFilter, QueryOrder,
    QuerySelect,
};
use tokio_util::sync::CancellationToken;

use crate::acquisition::grab::{GrabOutcome, GrabReleaseRequest};
use crate::acquisition::{AcquisitionService, SQL_IN_CHUNK_SIZE};
use crate::error::CoreError;
use crate::settings::{AutomationSettings, CONFIG_KEY_AUTOMATION};

use super::{AutoSearchOutcome, SweepSummary, TargetSearchResult, indexer_download_protocol};

const MAX_PROTOCOL_FAILURES_PER_RUN: usize = 2;

fn parse_iso_date(raw: Option<&str>) -> Option<NaiveDate> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
}

pub(super) fn is_episode_pre_air(ep: &episodes::Model, now: DateTime<Utc>) -> bool {
    if let Some(air_ts) = ep.air_timestamp {
        return air_ts.with_timezone(&Utc) > now;
    }
    if let Some(air_date) = parse_iso_date(ep.air_date.as_deref()) {
        return air_date > now.date_naive();
    }
    false
}

pub(super) fn is_episode_tba(ep: &episodes::Model) -> bool {
    match ep.title.as_deref().map(str::trim) {
        None | Some("") => true,
        Some(t) => t.eq_ignore_ascii_case("tba") || t.eq_ignore_ascii_case("tbd"),
    }
}

/// Returns `true` when `policy` requires skipping an automatic grab for `matched_eps`.
/// Episodes that aired more than 48 hours ago bypass the TBA hold to avoid permanent deadlocks.
pub(super) fn should_skip_tba_episodes(
    policy: EpisodeTitleRequired,
    is_bulk: bool,
    matched_eps: &[&episodes::Model],
    now: DateTime<Utc>,
) -> bool {
    if matched_eps.is_empty() {
        return false;
    }
    match policy {
        EpisodeTitleRequired::Never => false,
        EpisodeTitleRequired::BulkSeasonReleases if !is_bulk => false,
        EpisodeTitleRequired::Always | EpisodeTitleRequired::BulkSeasonReleases => {
            let cutoff = now - Duration::hours(48);
            let is_pending_tba = |ep: &episodes::Model| {
                if !is_episode_tba(ep) {
                    return false;
                }
                if let Some(ts) = ep.air_timestamp {
                    return ts.with_timezone(&Utc) > cutoff;
                }
                if let Some(ad) = parse_iso_date(ep.air_date.as_deref()) {
                    return ad >= cutoff.date_naive();
                }
                true
            };
            if is_bulk {
                matched_eps.iter().any(|e| is_pending_tba(e))
            } else {
                matched_eps.iter().all(|e| is_pending_tba(e))
            }
        }
    }
}

pub(super) fn is_movie_pre_air(
    minimum_availability: &str,
    details: Option<&movie_details::Model>,
    today: NaiveDate,
    availability_delay_days: i32,
) -> bool {
    let Some(md) = details else {
        return false;
    };
    let effective_today = today - Duration::days(i64::from(availability_delay_days));
    let cinemas = parse_iso_date(md.in_cinemas_date.as_deref());
    let digital = parse_iso_date(md.digital_release_date.as_deref());
    let physical = parse_iso_date(md.physical_release_date.as_deref());

    match minimum_availability.trim().to_ascii_lowercase().as_str() {
        "announced" => false,
        "in_cinemas" => {
            if digital.is_some_and(|d| d <= effective_today)
                || physical.is_some_and(|d| d <= effective_today)
            {
                return false;
            }
            cinemas.is_some_and(|d| d > effective_today)
        }
        _ => {
            // Default: "released"
            if digital.is_some() || physical.is_some() {
                let any_released = digital.is_some_and(|d| d <= effective_today)
                    || physical.is_some_and(|d| d <= effective_today);
                !any_released
            } else {
                cinemas.is_some_and(|d| d > effective_today)
            }
        }
    }
}

impl AcquisitionService {
    /// Counts tracked downloads currently occupying active download slots
    /// (`submitting`, `queued`, or `downloading`).
    pub async fn active_download_count(&self) -> Result<u64, CoreError> {
        let count = tracked_downloads::Entity::find()
            .filter(tracked_downloads::Column::State.is_in([
                DownloadState::Submitting.as_str(),
                DownloadState::Queued.as_str(),
                DownloadState::Downloading.as_str(),
            ]))
            .count(self.db.read().conn())
            .await?;
        Ok(count)
    }

    /// Computes a smooth inter-target pacing delay for multi-target searches and sweeps
    /// based on the tightest `rate_limit_per_min` among enabled automatic-search indexers
    /// that have an enabled download client for their protocol.
    pub async fn recommended_bulk_search_pace(&self) -> StdDuration {
        let conn = self.db.read().conn();
        let Ok(enabled_clients) = download_clients::Entity::find()
            .filter(download_clients::Column::Enabled.eq(true))
            .all(conn)
            .await
        else {
            return StdDuration::ZERO;
        };
        if enabled_clients.is_empty() {
            return StdDuration::ZERO;
        }
        let enabled_client_ids: HashSet<i64> = enabled_clients.iter().map(|c| c.id).collect();
        let enabled_protocols: HashSet<DownloadProtocol> = enabled_clients
            .iter()
            .filter_map(|c| c.protocol.parse::<DownloadProtocol>().ok())
            .collect();

        let Ok(active_idx) = indexers::Entity::find()
            .filter(indexers::Column::Enabled.eq(true))
            .filter(indexers::Column::EnableAutomaticSearch.eq(true))
            .all(conn)
            .await
        else {
            return StdDuration::ZERO;
        };

        let min_rpm = active_idx
            .into_iter()
            .filter(|idx| match idx.download_client_id {
                Some(cid) => enabled_client_ids.contains(&cid),
                None => enabled_protocols.contains(&indexer_download_protocol(&idx.protocol)),
            })
            .map(|idx| idx.rate_limit_per_min)
            .filter(|&rpm| rpm > 0)
            .min();

        let Some(rpm) = min_rpm else {
            return StdDuration::ZERO;
        };
        let ms = (60_000u64 / u64::try_from(rpm).unwrap_or(60)).clamp(150, 5_000);
        StdDuration::from_millis(ms)
    }

    /// Runs an automatic search for a target (optionally scoped to a season or episode)
    /// and grabs the best accepted release(s):
    /// - Movies: grabs the top accepted release.
    /// - Full Season / Series: prefers season packs first, then falls back to individual
    ///   episodes for any remaining uncovered episodes without double-grabbing.
    pub async fn auto_search_and_grab(
        &self,
        target_id: VersionTargetId,
        season: Option<i32>,
        episode: Option<i32>,
    ) -> Result<TargetSearchResult, CoreError> {
        Ok(self
            .auto_search_and_grab_detailed(target_id, season, episode)
            .await?
            .search)
    }

    pub async fn auto_search_and_grab_detailed(
        &self,
        target_id: VersionTargetId,
        season: Option<i32>,
        episode: Option<i32>,
    ) -> Result<AutoSearchOutcome, CoreError> {
        let auto_cfg: AutomationSettings = self
            .config_store
            .get_json(CONFIG_KEY_AUTOMATION)
            .await
            .ok()
            .flatten()
            .map(|(_, v)| v)
            .unwrap_or_default();
        let media_cfg = crate::media_fs::load_media_management_config(&self.config_store)
            .await
            .unwrap_or_default();
        let now = Utc::now();
        let search_res = self.search_target(target_id, season, episode, false).await?;

        let (movie_pre_air, pre_air_episode_ids) = if auto_cfg.broadcast_pre_air_guard_enabled {
            self.load_pre_air_guard_for_target(target_id, now, media_cfg.availability_delay_days)
                .await?
        } else {
            (false, HashSet::new())
        };
        let target_episodes_by_id: HashMap<i64, episodes::Model> = if media_cfg
            .episode_title_required
            != EpisodeTitleRequired::Never
        {
            self.load_episodes_for_target(target_id).await?
        } else {
            HashMap::new()
        };

        let mut covered_episodes: HashSet<EpisodeId> = HashSet::new();
        let mut proto_failures: HashMap<DownloadProtocol, usize> = HashMap::new();
        let mut grabbed = 0usize;
        let mut delayed = 0usize;
        let mut grab_errors = Vec::new();

        if movie_pre_air {
            tracing::debug!(
                version_target_id = %target_id,
                "broadcast_pre_air_guard_enabled skipped pre-air movie target"
            );
            return Ok(AutoSearchOutcome {
                search: search_res,
                grabbed,
                delayed,
                grab_errors,
            });
        }

        for best in search_res.releases.iter().filter(|r| r.accepted) {
            if auto_cfg.broadcast_pre_air_guard_enabled
                && !best.matched_episode_ids.is_empty()
                && best
                    .matched_episode_ids
                    .iter()
                    .all(|eid| pre_air_episode_ids.contains(&eid.as_i64()))
            {
                continue;
            }
            if media_cfg.episode_title_required != EpisodeTitleRequired::Never
                && !best.matched_episode_ids.is_empty()
            {
                let matched_models: Vec<&episodes::Model> = best
                    .matched_episode_ids
                    .iter()
                    .filter_map(|eid| target_episodes_by_id.get(&eid.as_i64()))
                    .collect();
                let is_bulk = best.is_season_pack || best.matched_episode_ids.len() > 1;
                if should_skip_tba_episodes(
                    media_cfg.episode_title_required,
                    is_bulk,
                    &matched_models,
                    now,
                ) {
                    continue;
                }
            }
            // Skip single/multi-episode releases that overlap any episode already covered by a
            // season pack or earlier grab in this run so partial-overlap packs never double-grab.
            if !best.matched_episode_ids.is_empty()
                && best
                    .matched_episode_ids
                    .iter()
                    .any(|eid| covered_episodes.contains(eid))
            {
                continue;
            }
            if proto_failures.get(&best.protocol).copied().unwrap_or(0)
                >= MAX_PROTOCOL_FAILURES_PER_RUN
            {
                continue;
            }

            let grab_req = GrabReleaseRequest {
                version_target_id: target_id,
                episode_ids: best.matched_episode_ids.clone(),
                release_title: best.title.clone(),
                download_url: best.download_url.clone(),
                protocol: best.protocol,
                indexer_id: Some(best.indexer_id),
                indexer_name: Some(best.indexer_name.clone()),
                download_client_id: None,
                quality: Some(best.quality.clone()),
                custom_format_score: Some(best.custom_format_score),
                size_bytes: best.size_bytes.and_then(|v| i64::try_from(v).ok()),
                info_hash: best.info_hash.clone(),
                published_at: best.published_at,
                is_season_pack: best.is_season_pack,
                bypass_delay: false,
                fallback_triggered: false,
            };

            match self.hold_or_grab_release(grab_req).await {
                Ok(GrabOutcome::Grabbed(_)) => {
                    proto_failures.insert(best.protocol, 0);
                    grabbed += 1;
                    if best.matched_episode_ids.is_empty() {
                        break;
                    }
                    covered_episodes.extend(best.matched_episode_ids.iter().copied());
                }
                Ok(GrabOutcome::Delayed(_)) => {
                    proto_failures.insert(best.protocol, 0);
                    delayed += 1;
                    if best.matched_episode_ids.is_empty() {
                        break;
                    }
                    covered_episodes.extend(best.matched_episode_ids.iter().copied());
                }
                Err(CoreError::Conflict(msg)) => {
                    tracing::debug!(
                        version_target_id = %target_id,
                        release = %best.title,
                        reason = %msg,
                        "auto_search_and_grab skipped conflicting release"
                    );
                }
                Err(CoreError::Forbidden(msg)) => {
                    grab_errors.push(format!("{}: {msg}", best.title));
                    break;
                }
                Err(err) => {
                    *proto_failures.entry(best.protocol).or_insert(0) += 1;
                    let safe_err = redact_urls_in_text(&err.to_string());
                    tracing::warn!(
                        version_target_id = %target_id,
                        release = %best.title,
                        protocol = %best.protocol,
                        error = %safe_err,
                        "auto_search_and_grab failed to grab release"
                    );
                    grab_errors.push(format!("{}: {safe_err}", best.title));
                }
            }
        }

        Ok(AutoSearchOutcome {
            search: search_res,
            grabbed,
            delayed,
            grab_errors,
        })
    }

    async fn load_episodes_for_target(
        &self,
        target_id: VersionTargetId,
    ) -> Result<HashMap<i64, episodes::Model>, CoreError> {
        let conn = self.db.read().conn();
        let Some(target) = version_targets::Entity::find_by_id(target_id.as_i64())
            .one(conn)
            .await?
        else {
            return Ok(HashMap::new());
        };
        let eps = episodes::Entity::find()
            .filter(episodes::Column::MediaItemId.eq(target.media_item_id))
            .all(conn)
            .await?;
        Ok(eps.into_iter().map(|e| (e.id, e)).collect())
    }

    async fn load_pre_air_guard_for_target(
        &self,
        target_id: VersionTargetId,
        now: DateTime<Utc>,
        availability_delay_days: i32,
    ) -> Result<(bool, HashSet<i64>), CoreError> {
        let conn = self.db.read().conn();
        let Some(target) = version_targets::Entity::find_by_id(target_id.as_i64())
            .one(conn)
            .await?
        else {
            return Ok((false, HashSet::new()));
        };
        let Some(item) = media_items::Entity::find_by_id(target.media_item_id)
            .one(conn)
            .await?
        else {
            return Ok((false, HashSet::new()));
        };
        if item.media_type == "movie" {
            let md = movie_details::Entity::find_by_id(item.id).one(conn).await?;
            return Ok((
                is_movie_pre_air(
                    &target.minimum_availability,
                    md.as_ref(),
                    now.date_naive(),
                    availability_delay_days,
                ),
                HashSet::new(),
            ));
        }
        let eps = episodes::Entity::find()
            .filter(episodes::Column::MediaItemId.eq(item.id))
            .all(conn)
            .await?;
        let pre_air: HashSet<i64> = eps
            .iter()
            .filter(|e| is_episode_pre_air(e, now))
            .map(|e| e.id)
            .collect();
        Ok((false, pre_air))
    }

    pub async fn missing_upgrade_sweep(
        &self,
        max_targets: usize,
        cancel: CancellationToken,
    ) -> Result<SweepSummary, CoreError> {
        let media_cfg = crate::media_fs::load_media_management_config(&self.config_store).await?;
        if media_cfg.read_only_mode {
            tracing::warn!("Read-Only Safe Mode is enabled; skipping missing/upgrade sweep");
            return Ok(SweepSummary::default());
        }

        let auto_cfg: AutomationSettings = self
            .config_store
            .get_json(CONFIG_KEY_AUTOMATION)
            .await
            .ok()
            .flatten()
            .map(|(_, v)| v)
            .unwrap_or_default();

        let now = Utc::now();
        let max_per_hour = usize::try_from(auto_cfg.max_auto_grabs_per_hour.max(0)).unwrap_or(0);
        let mut hourly_grabs = if max_per_hour > 0 {
            let since = (now - Duration::hours(1)).fixed_offset();
            let count = tracked_downloads::Entity::find()
                .filter(tracked_downloads::Column::GrabbedAt.gte(since))
                .count(self.db.read().conn())
                .await?;
            usize::try_from(count).unwrap_or(usize::MAX)
        } else {
            0
        };
        if max_per_hour > 0 && hourly_grabs >= max_per_hour {
            tracing::info!(
                hourly_grabs,
                max_per_hour,
                "max_auto_grabs_per_hour cap reached; skipping missing/upgrade sweep"
            );
            return Ok(SweepSummary::default());
        }

        let configured_batch =
            usize::try_from(auto_cfg.sweep_batch_size.clamp(1, 500)).unwrap_or(25);
        let effective_batch = if max_targets == 0 {
            configured_batch
        } else {
            max_targets.min(configured_batch)
        };
        let limit = u64::try_from(effective_batch.max(1)).unwrap_or(25);

        let mut query = version_targets::Entity::find()
            .filter(version_targets::Column::Monitored.eq(true))
            .filter(
                Condition::any()
                    .add(version_targets::Column::MissingMonitoredCount.gt(0))
                    .add(version_targets::Column::CutoffMet.eq(false)),
            );
        if auto_cfg.sweep_cooldown_hours > 0 {
            let cooldown_cutoff =
                (now - Duration::hours(i64::from(auto_cfg.sweep_cooldown_hours))).fixed_offset();
            query = query.filter(
                Condition::any()
                    .add(version_targets::Column::LastSearchedAt.is_null())
                    .add(version_targets::Column::LastSearchedAt.lte(cooldown_cutoff)),
            );
        }
        let candidates = query
            .order_by_with_nulls(
                version_targets::Column::LastSearchedAt,
                Order::Asc,
                NullOrdering::First,
            )
            .order_by_asc(version_targets::Column::UpdatedAt)
            .limit(limit)
            .all(self.db.read().conn())
            .await?;

        // Batch-load movie details and episode air dates for pre-air guard when enabled.
        let mut movie_details_by_item: HashMap<i64, movie_details::Model> = HashMap::new();
        let mut media_type_by_item: HashMap<i64, String> = HashMap::new();
        let mut pre_air_eps_by_item: HashMap<i64, HashSet<i64>> = HashMap::new();
        let mut episodes_by_item: HashMap<i64, HashMap<i64, episodes::Model>> = HashMap::new();
        let need_eps_loaded = auto_cfg.broadcast_pre_air_guard_enabled
            || media_cfg.episode_title_required != EpisodeTitleRequired::Never;
        if need_eps_loaded && !candidates.is_empty() {
            let conn = self.db.read().conn();
            let item_ids: Vec<i64> = candidates
                .iter()
                .map(|c| c.media_item_id)
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            for chunk in item_ids.chunks(SQL_IN_CHUNK_SIZE) {
                if auto_cfg.broadcast_pre_air_guard_enabled {
                    for item in media_items::Entity::find()
                        .filter(media_items::Column::Id.is_in(chunk.iter().copied()))
                        .all(conn)
                        .await?
                    {
                        media_type_by_item.insert(item.id, item.media_type);
                    }
                    for md in movie_details::Entity::find()
                        .filter(movie_details::Column::MediaItemId.is_in(chunk.iter().copied()))
                        .all(conn)
                        .await?
                    {
                        movie_details_by_item.insert(md.media_item_id, md);
                    }
                }
                for ep in episodes::Entity::find()
                    .filter(episodes::Column::MediaItemId.is_in(chunk.iter().copied()))
                    .all(conn)
                    .await?
                {
                    if auto_cfg.broadcast_pre_air_guard_enabled && is_episode_pre_air(&ep, now) {
                        pre_air_eps_by_item
                            .entry(ep.media_item_id)
                            .or_default()
                            .insert(ep.id);
                    }
                    if media_cfg.episode_title_required != EpisodeTitleRequired::Never {
                        episodes_by_item
                            .entry(ep.media_item_id)
                            .or_default()
                            .insert(ep.id, ep);
                    }
                }
            }
        }

        let mut summary = SweepSummary {
            targets_checked: candidates.len(),
            ..Default::default()
        };
        let mut proto_failures: HashMap<DownloadProtocol, usize> = HashMap::new();
        let pace = if candidates.len() > 1 {
            self.recommended_bulk_search_pace().await
        } else {
            StdDuration::ZERO
        };
        let max_concurrent_cap = (auto_cfg.max_concurrent_downloads > 0)
            .then(|| u64::try_from(auto_cfg.max_concurrent_downloads).unwrap_or(100));

        'targets: for (idx, target) in candidates.into_iter().enumerate() {
            if cancel.is_cancelled() {
                return Err(CoreError::BadRequest("Sweep cancelled".into()));
            }
            if max_per_hour > 0 && hourly_grabs >= max_per_hour {
                tracing::info!(
                    hourly_grabs,
                    max_per_hour,
                    "max_auto_grabs_per_hour cap reached mid-sweep; stopping"
                );
                break 'targets;
            }
            if let Some(cap) = max_concurrent_cap
                && self.active_download_count().await.unwrap_or(0) >= cap
            {
                tracing::info!(
                    cap,
                    "max_concurrent_downloads cap reached mid-sweep; stopping early"
                );
                break 'targets;
            }
            if idx > 0 && !pace.is_zero() {
                tokio::select! {
                    _ = cancel.cancelled() => return Err(CoreError::BadRequest("Sweep cancelled".into())),
                    _ = tokio::time::sleep(pace) => {}
                }
            }
            if auto_cfg.broadcast_pre_air_guard_enabled
                && media_type_by_item
                    .get(&target.media_item_id)
                    .is_some_and(|mt| mt == "movie")
                && is_movie_pre_air(
                    &target.minimum_availability,
                    movie_details_by_item.get(&target.media_item_id),
                    now.date_naive(),
                    media_cfg.availability_delay_days,
                )
            {
                tracing::debug!(
                    version_target_id = target.id,
                    "broadcast_pre_air_guard_enabled skipped pre-air movie target"
                );
                continue;
            }
            summary.searches_run += 1;
            let tid = VersionTargetId::new(target.id);
            let search_res = match self.search_target(tid, None, None, false).await {
                Ok(r) => r,
                Err(e) => {
                    summary.errors.push(format!(
                        "Target {}: {}",
                        target.id,
                        redact_urls_in_text(&e.to_string())
                    ));
                    continue;
                }
            };
            let searched_at = Utc::now().fixed_offset();
            let tid_raw = target.id;
            let _ = self
                .db
                .write_tx(|tx| {
                    Box::pin(async move {
                        version_targets::Entity::update_many()
                            .col_expr(
                                version_targets::Column::LastSearchedAt,
                                sea_orm::sea_query::Expr::value(Some(searched_at)),
                            )
                            .filter(version_targets::Column::Id.eq(tid_raw))
                            .exec(tx)
                            .await?;
                        Ok::<_, CoreError>(())
                    })
                })
                .await;
            summary.errors.extend(search_res.indexer_errors);

            let pre_air_eps = pre_air_eps_by_item.get(&target.media_item_id);
            let mut covered_episodes: HashSet<EpisodeId> = HashSet::new();
            for best in search_res.releases.into_iter().filter(|r| r.accepted) {
                if auto_cfg.broadcast_pre_air_guard_enabled
                    && !best.matched_episode_ids.is_empty()
                    && let Some(pre_set) = pre_air_eps
                    && best
                        .matched_episode_ids
                        .iter()
                        .all(|eid| pre_set.contains(&eid.as_i64()))
                {
                    continue;
                }
                if media_cfg.episode_title_required != EpisodeTitleRequired::Never
                    && !best.matched_episode_ids.is_empty()
                    && let Some(ep_map) = episodes_by_item.get(&target.media_item_id)
                {
                    let matched_models: Vec<&episodes::Model> = best
                        .matched_episode_ids
                        .iter()
                        .filter_map(|eid| ep_map.get(&eid.as_i64()))
                        .collect();
                    let is_bulk = best.is_season_pack || best.matched_episode_ids.len() > 1;
                    if should_skip_tba_episodes(
                        media_cfg.episode_title_required,
                        is_bulk,
                        &matched_models,
                        now,
                    ) {
                        continue;
                    }
                }
                if !best.matched_episode_ids.is_empty()
                    && best
                        .matched_episode_ids
                        .iter()
                        .any(|eid| covered_episodes.contains(eid))
                {
                    continue;
                }
                if proto_failures.get(&best.protocol).copied().unwrap_or(0)
                    >= MAX_PROTOCOL_FAILURES_PER_RUN
                {
                    continue;
                }
                let protocol = best.protocol;
                let matched_eps = best.matched_episode_ids;
                let grab_req = GrabReleaseRequest {
                    version_target_id: tid,
                    episode_ids: matched_eps.clone(),
                    release_title: best.title,
                    download_url: best.download_url,
                    protocol,
                    indexer_id: Some(best.indexer_id),
                    indexer_name: Some(best.indexer_name),
                    download_client_id: None,
                    quality: Some(best.quality),
                    custom_format_score: Some(best.custom_format_score),
                    size_bytes: best.size_bytes.and_then(|s| i64::try_from(s).ok()),
                    published_at: best.published_at,
                    info_hash: best.info_hash,
                    is_season_pack: best.is_season_pack,
                    bypass_delay: false,
                    fallback_triggered: false,
                };
                match self.hold_or_grab_release(grab_req).await {
                    Ok(GrabOutcome::Grabbed(_)) => {
                        proto_failures.insert(protocol, 0);
                        summary.grabs_triggered += 1;
                        hourly_grabs = hourly_grabs.saturating_add(1);
                        if matched_eps.is_empty() {
                            break;
                        }
                        covered_episodes.extend(matched_eps);
                        if max_per_hour > 0 && hourly_grabs >= max_per_hour {
                            tracing::info!(
                                hourly_grabs,
                                max_per_hour,
                                "max_auto_grabs_per_hour cap reached mid-sweep; stopping"
                            );
                            break 'targets;
                        }
                        if let Some(cap) = max_concurrent_cap
                            && self.active_download_count().await.unwrap_or(0) >= cap
                        {
                            tracing::info!(
                                cap,
                                "max_concurrent_downloads cap reached mid-sweep; stopping early"
                            );
                            break 'targets;
                        }
                    }
                    Ok(GrabOutcome::Delayed(_)) => {
                        proto_failures.insert(protocol, 0);
                        summary.delayed_grabs += 1;
                        hourly_grabs = hourly_grabs.saturating_add(1);
                        if matched_eps.is_empty() {
                            break;
                        }
                        covered_episodes.extend(matched_eps);
                        if max_per_hour > 0 && hourly_grabs >= max_per_hour {
                            tracing::info!(
                                hourly_grabs,
                                max_per_hour,
                                "max_auto_grabs_per_hour cap reached mid-sweep; stopping"
                            );
                            break 'targets;
                        }
                    }
                    Err(CoreError::Conflict(_)) => continue,
                    Err(CoreError::Forbidden(msg)) => {
                        summary.errors.push(format!("Target {}: {msg}", target.id));
                        break 'targets;
                    }
                    Err(e) => {
                        *proto_failures.entry(protocol).or_insert(0) += 1;
                        summary.errors.push(format!(
                            "Target {}: {}",
                            target.id,
                            redact_urls_in_text(&e.to_string())
                        ));
                    }
                }
            }
        }

        Ok(summary)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pre_air_helpers_detect_future_episodes_and_movies() {
        let now = Utc::now();
        let tomorrow = (now + Duration::days(1)).format("%Y-%m-%d").to_string();
        let yesterday = (now - Duration::days(1)).format("%Y-%m-%d").to_string();

        let future_ep = episodes::Model {
            id: 1,
            media_item_id: 1,
            season_id: 1,
            season_number: 1,
            episode_number: 1,
            absolute_number: None,
            scene_season_number: None,
            scene_episode_number: None,
            scene_absolute_number: None,
            title: None,
            overview: None,
            air_date: Some(tomorrow.clone()),
            air_timestamp: None,
            runtime_mins: None,
        };
        assert!(is_episode_pre_air(&future_ep, now));

        let aired_ep = episodes::Model {
            air_date: Some(yesterday.clone()),
            ..future_ep.clone()
        };
        assert!(!is_episode_pre_air(&aired_ep, now));

        let unknown_ep = episodes::Model {
            air_date: None,
            air_timestamp: None,
            ..future_ep.clone()
        };
        assert!(!is_episode_pre_air(&unknown_ep, now));

        let future_ts_ep = episodes::Model {
            air_date: Some(yesterday.clone()),
            air_timestamp: Some((now + Duration::hours(2)).fixed_offset()),
            ..future_ep
        };
        assert!(is_episode_pre_air(&future_ts_ep, now));

        let future_movie = movie_details::Model {
            media_item_id: 1,
            in_cinemas_date: Some(tomorrow.clone()),
            digital_release_date: Some(tomorrow),
            physical_release_date: None,
            collection_checked_at: None,
        };
        assert!(is_movie_pre_air("released", Some(&future_movie), now.date_naive(), 0));
        assert!(is_movie_pre_air("in_cinemas", Some(&future_movie), now.date_naive(), 0));
        assert!(!is_movie_pre_air("announced", Some(&future_movie), now.date_naive(), 0));

        let released_movie = movie_details::Model {
            digital_release_date: Some(yesterday),
            ..future_movie
        };
        assert!(!is_movie_pre_air("released", Some(&released_movie), now.date_naive(), 0));
        assert!(!is_movie_pre_air("released", None, now.date_naive(), 0));

        // Positive delay holds back yesterday's release; negative delay unlocks tomorrow's.
        assert!(is_movie_pre_air("released", Some(&released_movie), now.date_naive(), 5));
        assert!(!is_movie_pre_air("released", Some(&released_movie), now.date_naive(), -2));
    }

    #[test]
    fn episode_title_required_guard_handles_tba_bulk_and_48h_bypass() {
        let now = Utc::now();
        let make_ep = |id: i64, title: Option<&str>, days_offset: i64| episodes::Model {
            id,
            media_item_id: 1,
            season_id: 1,
            season_number: 1,
            episode_number: id as i32,
            absolute_number: None,
            scene_season_number: None,
            scene_episode_number: None,
            scene_absolute_number: None,
            title: title.map(str::to_string),
            overview: None,
            air_date: Some((now + Duration::days(days_offset)).format("%Y-%m-%d").to_string()),
            air_timestamp: None,
            runtime_mins: None,
        };
        let tba_fresh = make_ep(1, Some("TBA"), 0);
        let tba_old = make_ep(2, Some("TBD"), -5);
        let named = make_ep(3, Some("Pilot"), 0);

        assert!(!should_skip_tba_episodes(EpisodeTitleRequired::Never, false, &[&tba_fresh], now));
        assert!(should_skip_tba_episodes(EpisodeTitleRequired::Always, false, &[&tba_fresh], now));
        assert!(!should_skip_tba_episodes(EpisodeTitleRequired::Always, false, &[&tba_old], now));
        assert!(!should_skip_tba_episodes(EpisodeTitleRequired::Always, false, &[&named], now));
        assert!(!should_skip_tba_episodes(
            EpisodeTitleRequired::BulkSeasonReleases,
            false,
            &[&tba_fresh],
            now
        ));
        assert!(should_skip_tba_episodes(
            EpisodeTitleRequired::BulkSeasonReleases,
            true,
            &[&named, &tba_fresh],
            now
        ));
    }
}
