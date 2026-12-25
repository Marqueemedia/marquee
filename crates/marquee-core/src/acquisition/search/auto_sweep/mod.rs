//! Automatic single-target search-and-grab and bulk search pacing for `AcquisitionService`.
//!
//! Owns `SweepMode`, `SweepScope`, `auto_search_and_grab*`, `active_download_count`, and
//! `recommended_bulk_search_pace`. Delegates pre-air/TBA/claim-key planning to `pre_air` and
//! scheduled backlog sweeps to `sweep`. Does *not* own low-level querying (`query_and_rank`) or RSS (`rss_sync`).
//! Invariants: respects `broadcast_pre_air_guard_enabled`, `episode_title_required`, and season-pack precedence.

mod pre_air;
mod sweep;

pub(in crate::acquisition::search) use self::pre_air::{
    is_episode_pre_air, is_movie_pre_air, should_skip_tba_episodes,
};

use std::collections::{HashMap, HashSet};
use std::time::Duration as StdDuration;

use chrono::{DateTime, Utc};
use marquee_db::entities::{
    download_clients, episodes, indexers, media_items, movie_details, tracked_downloads,
    version_targets,
};
use marquee_domain::{
    DownloadProtocol, DownloadState, EpisodeId, EpisodeTitleRequired, LibraryId, MediaType,
    VersionTargetId,
};
use marquee_integrations::http::redact_urls_in_text;
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter};

use crate::acquisition::grab::{GrabOutcome, GrabReleaseRequest};
use crate::acquisition::AcquisitionService;
use crate::error::CoreError;
use crate::settings::{AutomationSettings, CONFIG_KEY_AUTOMATION};

use super::{AutoSearchOutcome, TargetSearchResult, indexer_download_protocol};

const MAX_PROTOCOL_FAILURES_PER_RUN: usize = 2;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SweepMode {
    #[default]
    All,
    Missing,
    Cutoff,
}

#[derive(Debug, Clone, Default)]
pub struct SweepScope {
    pub library_id: Option<LibraryId>,
    pub media_types: Option<Vec<MediaType>>,
    pub sweep_mode: SweepMode,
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
        self.auto_search_and_grab_detailed_with_options(target_id, season, episode, false)
            .await
    }

    pub(crate) async fn auto_search_and_grab_detailed_with_options(
        &self,
        target_id: VersionTargetId,
        season: Option<i32>,
        episode: Option<i32>,
        fallback_triggered: bool,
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
                fallback_triggered,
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

}
