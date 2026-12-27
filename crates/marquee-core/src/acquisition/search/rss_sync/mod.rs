//! Periodic RSS feed polling, cross-feed ranking, watermark persistence, and auto-grab orchestration.
//!
//! Owns `AcquisitionService::rss_sync`, `poll_rss_indexer`, `select_rss_watermark`, and
//! `persist_rss_watermark`. Delegates state snapshot loading to `rss_sync::state` and candidate
//! evaluation/ranking to `rss_sync::candidates`.
//! Invariants: clamps future-dated RSS `pubDate` watermarks to `now`, updates watermarks via
//! targeted `update_many`, wraps RSS fetches with `CancellationToken`, and skips in `read_only_mode`.

mod candidates;
mod state;

use std::collections::HashSet;
use std::time::Instant;

use chrono::{DateTime, Duration, FixedOffset, Utc};
use marquee_db::entities::indexers;
use marquee_domain::FreeleechMode;
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::indexers::{IndexerClient, RawRelease};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, sea_query::Expr};
use tokio_util::sync::CancellationToken;

use self::candidates::{RssCandidateGrab, sort_rss_candidates};
use self::state::RssLazyCache;
use super::RssSyncSummary;
use crate::acquisition::grab::GrabOutcome;
use crate::acquisition::{AcquisitionService, classify_indexer_error};
use crate::error::CoreError;

const MAX_FUTURE_RSS_SKEW_MINS: i64 = 5;

pub(super) type RssWatermark = (String, Option<DateTime<FixedOffset>>);

/// Selects the highest safe RSS watermark from `releases`, ignoring items whose `published_at`
/// is skewed more than 5 minutes in the future (falling back to clamping at `now` if needed).
fn select_rss_watermark(releases: &[RawRelease], now: DateTime<Utc>) -> Option<RssWatermark> {
    let max_allowed = now + Duration::minutes(MAX_FUTURE_RSS_SKEW_MINS);
    let safe_best = releases
        .iter()
        .filter_map(|r| {
            let pub_dt = r.published_at?;
            (pub_dt <= max_allowed).then_some((r, pub_dt.min(now)))
        })
        .max_by_key(|(_, dt)| *dt)
        .map(|(r, dt)| (r.guid.clone(), Some(dt.fixed_offset())));

    safe_best.or_else(|| {
        releases.first().map(|r| {
            let clamped = r.published_at.map(|dt| dt.min(now).fixed_offset());
            (r.guid.clone(), clamped)
        })
    })
}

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

        let mut polled_feeds: Vec<(usize, Vec<RawRelease>, Option<RssWatermark>)> =
            Vec::with_capacity(state.rss_indexers.len());
        for (idx_pos, idx_row) in state.rss_indexers.iter().enumerate() {
            if cancel.is_cancelled() {
                return Err(CoreError::BadRequest("RSS sync cancelled".into()));
            }
            if let Some((new_releases, top_watermark)) = self
                .poll_rss_indexer(idx_row, now, &cancel, &mut summary)
                .await?
            {
                polled_feeds.push((idx_pos, new_releases, top_watermark));
            }
        }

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

        sort_rss_candidates(&mut candidates, &state.prefer_freeleech_map);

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

    async fn poll_rss_indexer(
        &self,
        idx_row: &indexers::Model,
        now: DateTime<Utc>,
        cancel: &CancellationToken,
        summary: &mut RssSyncSummary,
    ) -> Result<Option<(Vec<RawRelease>, Option<RssWatermark>)>, CoreError> {
        let client = match self.build_indexer_adapter(idx_row) {
            Ok(c) => c,
            Err(err) => {
                let msg = redact_secrets_in_text(&err.to_string());
                self.record_indexer_outcome(idx_row.id, false, 0, Some(msg.clone()), None, true)
                    .await;
                summary.errors.push(format!("{}: {}", idx_row.name, msg));
                return Ok(None);
            }
        };
        let cats: Vec<i32> = serde_json::from_str(&idx_row.categories_json).unwrap_or_default();
        let started = Instant::now();
        let rss_res = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                return Err(CoreError::BadRequest("RSS sync cancelled".into()));
            }
            res = client.rss(&cats) => res,
        };
        let fetched = match rss_res {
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
                return Ok(None);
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

        let top_watermark = select_rss_watermark(&new_releases, now);
        Ok(Some((new_releases, top_watermark)))
    }

    async fn persist_rss_watermark(
        &self,
        idx_id: i64,
        top_guid: String,
        top_pub: Option<DateTime<FixedOffset>>,
    ) {
        if let Err(err) = self
            .db
            .write_tx(|tx| {
                let top_guid = top_guid.clone();
                Box::pin(async move {
                    indexers::Entity::update_many()
                        .col_expr(indexers::Column::LastRssGuid, Expr::value(Some(top_guid)))
                        .col_expr(indexers::Column::LastRssPubDate, Expr::value(top_pub))
                        .filter(indexers::Column::Id.eq(idx_id))
                        .exec(tx)
                        .await?;
                    Ok::<_, CoreError>(())
                })
            })
            .await
        {
            tracing::warn!(
                indexer_id = idx_id,
                error = %redact_secrets_in_text(&err.to_string()),
                "failed persisting RSS watermark"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use marquee_domain::DownloadProtocol;

    fn raw_rel(guid: &str, published_at: Option<DateTime<Utc>>) -> RawRelease {
        RawRelease {
            guid: guid.to_string(),
            title: guid.to_string(),
            download_url: "magnet:?xt=urn:btih:1111111111111111111111111111111111111111".to_string(),
            info_url: None,
            protocol: DownloadProtocol::Torrent,
            size_bytes: None,
            seeders: None,
            leechers: None,
            peers: None,
            grabs: None,
            info_hash: None,
            published_at,
            age_hours: None,
            imdb_id: None,
            tmdb_id: None,
            tvdb_id: None,
            categories: Vec::new(),
            is_freeleech: false,
            download_volume_factor: None,
            flags: Vec::new(),
            language: None,
        }
    }

    #[test]
    fn future_dated_rss_watermark_is_clamped_to_now() {
        let now = Utc::now();
        let future = now + Duration::days(30);
        let recent = now - Duration::minutes(10);

        let mixed = vec![raw_rel("future", Some(future)), raw_rel("recent", Some(recent))];
        let (guid, pub_dt) = select_rss_watermark(&mixed, now).unwrap();
        assert_eq!(guid, "recent");
        assert_eq!(pub_dt.unwrap().with_timezone(&Utc), recent);

        let only_future = vec![raw_rel("future-only", Some(future))];
        let (guid2, pub_dt2) = select_rss_watermark(&only_future, now).unwrap();
        assert_eq!(guid2, "future-only");
        assert_eq!(pub_dt2.unwrap().with_timezone(&Utc), now);
    }
}
