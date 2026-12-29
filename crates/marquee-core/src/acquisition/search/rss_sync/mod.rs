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
const RSS_PAGE_SIZE: usize = 100;
const MAX_RSS_PAGES: usize = 5;
const RSS_PUBDATE_SKEW_GRACE_SECS: i64 = 120;

pub(super) type RssWatermark = (String, Option<DateTime<FixedOffset>>);

/// Filters paginated RSS pages against the previous watermark GUID and `pubDate` without
/// breaking mid-page on `last_rss_guid` (so out-of-order releases after the watermark on the
/// same page are still examined). Returns `(page_new_releases, hit_last_guid, unique_on_page,
/// any_recent_on_page, has_any_pub_date)`.
fn filter_rss_page(
    fetched: Vec<RawRelease>,
    last_rss_guid: Option<&str>,
    last_rss_pub_date: Option<DateTime<FixedOffset>>,
    seen_guids: &mut HashSet<String>,
) -> (Vec<RawRelease>, bool, usize, bool, bool) {
    let mut page_new = Vec::new();
    let mut hit_last_guid = false;
    let mut unique_on_page = 0usize;
    let mut has_any_pub_date = false;
    let mut any_recent_on_page = false;
    let cutoff_pub =
        last_rss_pub_date.map(|dt| dt - Duration::seconds(RSS_PUBDATE_SKEW_GRACE_SECS));

    for rel in fetched {
        if !seen_guids.insert(rel.guid.clone()) {
            continue;
        }
        unique_on_page += 1;
        if let Some(rel_pub) = rel.published_at {
            has_any_pub_date = true;
            if cutoff_pub.is_none_or(|cut| rel_pub.fixed_offset() >= cut) {
                any_recent_on_page = true;
            }
        }
        if last_rss_guid == Some(rel.guid.as_str()) {
            hit_last_guid = true;
            if last_rss_pub_date.is_none() {
                // Feeds without `pubDate` are strictly positional; everything after the
                // watermark GUID was already seen on the previous poll.
                break;
            }
            continue;
        }
        if hit_last_guid {
            // Only keep genuinely newer out-of-order releases after the watermark GUID; skip
            // equal-timestamp and timestamp-less items to prevent infinite re-fetching.
            let strictly_newer = last_rss_pub_date.is_some_and(|last_pub| {
                rel.published_at
                    .is_some_and(|dt| dt.fixed_offset() > last_pub)
            });
            if !strictly_newer {
                continue;
            }
        } else if last_rss_guid.is_some()
            && let Some(cut) = cutoff_pub
            && let Some(rel_pub) = rel.published_at
            && rel_pub.fixed_offset() < cut
        {
            continue;
        }
        page_new.push(rel);
    }

    (
        page_new,
        hit_last_guid,
        unique_on_page,
        any_recent_on_page,
        has_any_pub_date,
    )
}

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

/// Merges a freshly selected RSS watermark monotonically against the previously persisted
/// watermark so out-of-order grace-window items never regress `last_rss_pub_date` (avoiding
/// oscillation) and timestamp-less items never wipe `last_rss_pub_date` to `NULL`.
fn merge_monotonic_rss_watermark(
    candidate: Option<RssWatermark>,
    prev_pub: Option<DateTime<FixedOffset>>,
    hit_last_guid: bool,
    page_fetch_incomplete: bool,
) -> Option<RssWatermark> {
    if page_fetch_incomplete {
        return None;
    }
    let (new_guid, new_pub_opt) = candidate?;
    match (prev_pub, new_pub_opt) {
        (Some(prev), Some(next)) if next < prev => None,
        (Some(prev), None) if hit_last_guid => {
            let _ = prev;
            None
        }
        (Some(prev), None) => Some((new_guid, Some(prev))),
        (_, next_opt) => Some((new_guid, next_opt)),
    }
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

        sort_rss_candidates(
            &mut candidates,
            &state.prefer_freeleech_map,
            state.propers_repacks_policy,
        );

        let mut covered_movies: HashSet<i64> = HashSet::new();
        let mut covered_target_eps: HashSet<(i64, i64)> = HashSet::new();
        let mut failed_candidates: Vec<(i64, i64, bool, Vec<i64>)> = Vec::new();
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
            if let Some(cap) = state.max_concurrent_downloads
                && self.active_download_count().await.unwrap_or(0) >= cap
            {
                tracing::info!(
                    cap,
                    "max_concurrent_downloads cap reached mid-RSS sync; stopping without advancing watermarks"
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

            let idx_id = cand.indexer_id;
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
                Err(CoreError::Forbidden(msg)) => {
                    summary.errors.push(redact_secrets_in_text(&msg));
                    capped_out = true;
                    break;
                }
                Err(CoreError::Conflict(msg)) => {
                    if msg.contains("Maximum concurrent downloads") {
                        capped_out = true;
                        break;
                    }
                }
                Err(e) => {
                    failed_candidates.push((idx_id, target_id, is_movie, ep_ids));
                    summary.errors.push(redact_secrets_in_text(&e.to_string()));
                }
            }
        }

        if !capped_out && !cancel.is_cancelled() {
            let blocked_indexer_ids: HashSet<i64> = failed_candidates
                .into_iter()
                .filter(|(_, tid, is_movie, ep_ids)| {
                    if *is_movie {
                        !covered_movies.contains(tid)
                    } else {
                        ep_ids.is_empty()
                            || ep_ids
                                .iter()
                                .any(|&eid| !covered_target_eps.contains(&(*tid, eid)))
                    }
                })
                .map(|(idx_id, _, _, _)| idx_id)
                .collect();
            for (idx_pos, _, top_watermark) in polled_feeds {
                let indexer_id = state.rss_indexers[idx_pos].id;
                if blocked_indexer_ids.contains(&indexer_id) {
                    tracing::debug!(
                        indexer_id,
                        "Withholding RSS watermark advance after uncovered grab failure"
                    );
                    continue;
                }
                if let Some((top_guid, top_pub)) = top_watermark {
                    self.persist_rss_watermark(indexer_id, top_guid, top_pub)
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
        let mut new_releases = Vec::new();
        let mut seen_guids: HashSet<String> = HashSet::new();
        let mut saw_last_guid = false;
        let mut page_fetch_incomplete = false;

        for page in 0..MAX_RSS_PAGES {
            let offset = page * RSS_PAGE_SIZE;
            let started = Instant::now();
            let rss_res = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    return Err(CoreError::BadRequest("RSS sync cancelled".into()));
                }
                res = client.rss_page(&cats, offset, RSS_PAGE_SIZE) => res,
            };
            let fetched = match rss_res {
                Ok(items) => {
                    if page == 0 {
                        let latency =
                            i32::try_from(started.elapsed().as_millis()).unwrap_or(i32::MAX);
                        self.record_indexer_outcome(idx_row.id, true, latency, None, None, false)
                            .await;
                        summary.indexers_polled += 1;
                    }
                    items
                }
                Err(err) => {
                    if page == 0 {
                        let latency =
                            i32::try_from(started.elapsed().as_millis()).unwrap_or(i32::MAX);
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
                    page_fetch_incomplete = true;
                    tracing::warn!(
                        indexer_id = idx_row.id,
                        indexer = %idx_row.name,
                        offset,
                        error = %redact_secrets_in_text(&err.to_string()),
                        "RSS pagination request failed; keeping earlier pages and withholding watermark"
                    );
                    break;
                }
            };

            let fetched_len = fetched.len();
            let (page_new, hit_last_guid, unique_on_page, any_recent_on_page, has_any_pub_date) =
                filter_rss_page(
                    fetched,
                    idx_row.last_rss_guid.as_deref(),
                    idx_row.last_rss_pub_date,
                    &mut seen_guids,
                );
            saw_last_guid |= hit_last_guid;
            new_releases.extend(page_new);

            if idx_row.last_rss_guid.is_none()
                || hit_last_guid
                || fetched_len < RSS_PAGE_SIZE
                || unique_on_page == 0
                || (idx_row.last_rss_pub_date.is_some()
                    && has_any_pub_date
                    && !any_recent_on_page)
            {
                break;
            }
        }
        summary.releases_fetched += new_releases.len();

        let top_watermark = merge_monotonic_rss_watermark(
            select_rss_watermark(&new_releases, now),
            idx_row.last_rss_pub_date,
            saw_last_guid,
            page_fetch_incomplete,
        );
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

    #[test]
    fn filter_rss_page_keeps_out_of_order_items_after_watermark_guid() {
        let now = Utc::now();
        let last_pub = (now - Duration::minutes(10)).fixed_offset();
        let newer = now - Duration::minutes(2);
        let slightly_older_within_grace = now - Duration::minutes(11);
        let very_old = now - Duration::hours(2);

        let page = vec![
            raw_rel("new-1", Some(newer)),
            raw_rel("within-grace", Some(slightly_older_within_grace)),
            raw_rel("watermark", Some(last_pub.with_timezone(&Utc))),
            raw_rel("out-of-order-new", Some(newer)),
            raw_rel("same-ts", Some(last_pub.with_timezone(&Utc))),
            raw_rel("no-ts", None),
            raw_rel("too-old", Some(very_old)),
        ];
        let mut seen = HashSet::new();
        let (kept, hit_wm, unique, any_recent, has_pub) =
            filter_rss_page(page, Some("watermark"), Some(last_pub), &mut seen);
        let kept_guids: Vec<&str> = kept.iter().map(|r| r.guid.as_str()).collect();
        assert_eq!(
            kept_guids,
            vec!["new-1", "within-grace", "out-of-order-new"]
        );
        assert!(hit_wm);
        assert_eq!(unique, 7);
        assert!(any_recent);
        assert!(has_pub);

        // Timestamp-less feed breaks strictly at watermark GUID and skips subsequent items.
        let positional_page = vec![
            raw_rel("pos-new", None),
            raw_rel("watermark", None),
            raw_rel("pos-old", None),
        ];
        let mut seen_pos = HashSet::new();
        let (kept_pos, hit_pos, _, _, _) =
            filter_rss_page(positional_page, Some("watermark"), None, &mut seen_pos);
        let kept_pos_guids: Vec<&str> = kept_pos.iter().map(|r| r.guid.as_str()).collect();
        assert_eq!(kept_pos_guids, vec!["pos-new"]);
        assert!(hit_pos);

        // Second page repeating the same items (indexer ignored offset) reports unique == 0.
        let dup_page = vec![raw_rel("new-1", Some(newer)), raw_rel("watermark", None)];
        let (kept2, _hit2, unique2, _, _) =
            filter_rss_page(dup_page, Some("watermark"), Some(last_pub), &mut seen);
        assert!(kept2.is_empty());
        assert_eq!(unique2, 0);
    }

    #[test]
    fn merge_monotonic_rss_watermark_never_regresses_or_wipes_timestamp() {
        let now = Utc::now().fixed_offset();
        let older = now - Duration::minutes(1);
        let newer = now + Duration::minutes(1);

        // Grace-window older item must NOT regress watermark backward.
        assert_eq!(
            merge_monotonic_rss_watermark(Some(("late".into(), Some(older))), Some(now), true, false),
            None
        );
        // Timestamp-less item above watermark must NOT wipe last_rss_pub_date to NULL.
        assert_eq!(
            merge_monotonic_rss_watermark(Some(("nots".into(), None)), Some(now), true, false),
            None
        );
        assert_eq!(
            merge_monotonic_rss_watermark(Some(("nots".into(), None)), Some(now), false, false),
            Some(("nots".into(), Some(now)))
        );
        // Incomplete page fetch withholds watermark advancement.
        assert_eq!(
            merge_monotonic_rss_watermark(Some(("new".into(), Some(newer))), Some(now), false, true),
            None
        );
        // Strictly newer item advances watermark.
        assert_eq!(
            merge_monotonic_rss_watermark(Some(("new".into(), Some(newer))), Some(now), true, false),
            Some(("new".into(), Some(newer)))
        );
    }
}
