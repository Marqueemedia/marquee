use std::collections::{HashMap, HashSet};

use chrono::Utc;
use marquee_db::entities::version_targets;
use marquee_domain::{DownloadProtocol, EpisodeId, VersionTargetId};
use marquee_integrations::http::redact_urls_in_text;
use sea_orm::sea_query::NullOrdering;
use sea_orm::{ColumnTrait, Condition, EntityTrait, Order, QueryFilter, QueryOrder, QuerySelect};
use tokio_util::sync::CancellationToken;

use crate::acquisition::AcquisitionService;
use crate::acquisition::grab::{GrabOutcome, GrabReleaseRequest};
use crate::error::CoreError;

use super::{AutoSearchOutcome, SweepSummary, TargetSearchResult};

const MAX_PROTOCOL_FAILURES_PER_RUN: usize = 2;

impl AcquisitionService {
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
        let search_res = self.search_target(target_id, season, episode, false).await?;
        let mut covered_episodes: HashSet<EpisodeId> = HashSet::new();
        let mut proto_failures: HashMap<DownloadProtocol, usize> = HashMap::new();
        let mut grabbed = 0usize;
        let mut delayed = 0usize;
        let mut grab_errors = Vec::new();

        for best in search_res.releases.iter().filter(|r| r.accepted) {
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

    pub async fn missing_upgrade_sweep(
        &self,
        max_targets: usize,
        cancel: CancellationToken,
    ) -> Result<SweepSummary, CoreError> {
        if crate::media_fs::load_media_management_config(&self.config_store)
            .await?
            .read_only_mode
        {
            tracing::warn!("Read-Only Safe Mode is enabled; skipping missing/upgrade sweep");
            return Ok(SweepSummary::default());
        }

        let limit = u64::try_from(max_targets.max(1)).unwrap_or(50);
        let candidates = version_targets::Entity::find()
            .filter(version_targets::Column::Monitored.eq(true))
            .filter(
                Condition::any()
                    .add(version_targets::Column::MissingMonitoredCount.gt(0))
                    .add(version_targets::Column::CutoffMet.eq(false)),
            )
            .order_by_with_nulls(
                version_targets::Column::LastSearchedAt,
                Order::Asc,
                NullOrdering::First,
            )
            .order_by_asc(version_targets::Column::UpdatedAt)
            .limit(limit)
            .all(self.db.read().conn())
            .await?;

        let mut summary = SweepSummary {
            targets_checked: candidates.len(),
            ..Default::default()
        };
        let mut proto_failures: HashMap<DownloadProtocol, usize> = HashMap::new();

        'targets: for target in candidates {
            if cancel.is_cancelled() {
                return Err(CoreError::BadRequest("Sweep cancelled".into()));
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

            for best in search_res.releases.into_iter().filter(|r| r.accepted) {
                if proto_failures.get(&best.protocol).copied().unwrap_or(0)
                    >= MAX_PROTOCOL_FAILURES_PER_RUN
                {
                    continue;
                }
                let protocol = best.protocol;
                let grab_req = GrabReleaseRequest {
                    version_target_id: tid,
                    episode_ids: best.matched_episode_ids,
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
                        break;
                    }
                    Ok(GrabOutcome::Delayed(_)) => {
                        proto_failures.insert(protocol, 0);
                        summary.delayed_grabs += 1;
                        break;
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
