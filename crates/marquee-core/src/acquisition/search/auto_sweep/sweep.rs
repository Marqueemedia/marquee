//! Scheduled and scoped missing/cutoff backlog sweeps for `AcquisitionService`.
//!
//! Owns `missing_upgrade_sweep` and `missing_upgrade_sweep_scoped`. Does *not* own single-target
//! search orchestration (`auto_sweep::mod`) or pre-air/TBA predicates (`auto_sweep::pre_air`).
//! Invariants: filters profile-less targets in SQL, over-fetches so pre-air/active-claim skips do
//! not starve batches, honors `CancellationToken` mid-HTTP, and stamps `last_searched_at` only on success.

use std::collections::{HashMap, HashSet};
use std::time::Duration as StdDuration;

use chrono::{Duration, Utc};
use marquee_db::entities::{
    active_download_claims, episodes, libraries, media_file_episodes, media_files, media_items,
    movie_details, series_details, tracked_downloads, version_target_episodes, version_targets,
};
use marquee_domain::{DownloadProtocol, EpisodeId, EpisodeTitleRequired, VersionTargetId};
use marquee_integrations::http::redact_secrets_in_text;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ColumnTrait, Condition, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect,
};
use tokio_util::sync::CancellationToken;

use crate::acquisition::grab::{GrabOutcome, GrabReleaseRequest};
use crate::acquisition::{AcquisitionService, SQL_IN_CHUNK_SIZE};
use crate::error::CoreError;
use crate::settings::{AutomationSettings, CONFIG_KEY_AUTOMATION};

use super::pre_air::{
    is_episode_pre_air, is_movie_pre_air, parse_claim_key, plan_series_sweep_scopes,
    should_skip_tba_episodes,
};
use super::{MAX_PROTOCOL_FAILURES_PER_RUN, SweepMode, SweepScope};
use crate::acquisition::search::SweepSummary;

impl AcquisitionService {
    pub async fn missing_upgrade_sweep(
        &self,
        max_targets: usize,
        cancel: CancellationToken,
    ) -> Result<SweepSummary, CoreError> {
        self.missing_upgrade_sweep_scoped(max_targets, SweepScope::default(), cancel)
            .await
    }

    pub async fn missing_upgrade_sweep_scoped(
        &self,
        max_targets: usize,
        scope: SweepScope,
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
        // Over-fetch a bounded window so skipped pre-air or actively-downloading targets cannot
        // starve eligible targets later in the queue.
        let fetch_limit =
            u64::try_from(effective_batch.saturating_mul(4).clamp(effective_batch, 500))
                .unwrap_or(100);

        let allowed_library_ids: Option<Vec<i64>> = if let Some(ref media_types) = scope.media_types
            && !media_types.is_empty()
        {
            let mt_strs: Vec<String> = media_types.iter().map(|m| m.as_str().to_string()).collect();
            let mut lib_q = libraries::Entity::find()
                .filter(libraries::Column::MediaType.is_in(mt_strs));
            if let Some(lib_id) = scope.library_id {
                lib_q = lib_q.filter(libraries::Column::Id.eq(lib_id.as_i64()));
            }
            let ids: Vec<i64> = lib_q
                .all(self.db.read().conn())
                .await?
                .into_iter()
                .map(|l| l.id)
                .collect();
            if ids.is_empty() {
                return Ok(SweepSummary::default());
            }
            Some(ids)
        } else {
            scope.library_id.map(|id| vec![id.as_i64()])
        };

        let available_lt_monitored = || {
            sea_orm::ExprTrait::lt(
                Expr::col(version_targets::Column::AvailableEpisodeCount),
                Expr::col(version_targets::Column::MonitoredEpisodeCount),
            )
        };
        let mode_cond = match scope.sweep_mode {
            SweepMode::All => Condition::any()
                .add(version_targets::Column::MissingMonitoredCount.gt(0))
                .add(version_targets::Column::CutoffMet.eq(false))
                // Include caught-up ongoing series whose upcoming episodes may have crossed
                // their air date since the last rollup recomputation.
                .add(available_lt_monitored()),
            SweepMode::Missing => Condition::any()
                .add(version_targets::Column::MissingMonitoredCount.gt(0))
                .add(available_lt_monitored()),
            SweepMode::Cutoff => Condition::all()
                .add(version_targets::Column::FileCount.gt(0))
                .add(version_targets::Column::CutoffMet.eq(false)),
        };

        let cooldown_cutoff = (now
            - Duration::hours(i64::from(auto_cfg.sweep_cooldown_hours.max(0))))
        .fixed_offset();
        let page_size = fetch_limit;
        let max_scan_rows = effective_batch.saturating_mul(20).clamp(500, 5_000);
        let mut total_scanned: usize = 0;
        let mut phase: u8 = 0;
        let mut null_cursor: Option<(chrono::DateTime<chrono::FixedOffset>, i64)> = None;
        let mut non_null_cursor: Option<(
            chrono::DateTime<chrono::FixedOffset>,
            chrono::DateTime<chrono::FixedOffset>,
            i64,
        )> = None;

        let mut summary = SweepSummary::default();
        let mut proto_failures: HashMap<DownloadProtocol, usize> = HashMap::new();
        let pace = if effective_batch > 1 {
            self.recommended_bulk_search_pace().await
        } else {
            StdDuration::ZERO
        };
        let max_concurrent_cap = (auto_cfg.max_concurrent_downloads > 0)
            .then(|| u64::try_from(auto_cfg.max_concurrent_downloads).unwrap_or(100));

        'pages: loop {
            if summary.targets_checked >= effective_batch || total_scanned >= max_scan_rows {
                break 'pages;
            }
            if cancel.is_cancelled() {
                return Err(CoreError::BadRequest("Sweep cancelled".into()));
            }
            let mut query = version_targets::Entity::find()
                .filter(version_targets::Column::Monitored.eq(true))
                .filter(version_targets::Column::QualityProfileId.is_not_null())
                .filter(mode_cond.clone());
            if let Some(ref lib_ids) = allowed_library_ids {
                query = query.filter(version_targets::Column::LibraryId.is_in(lib_ids.clone()));
            }
            query = if phase == 0 {
                let mut q = query.filter(version_targets::Column::LastSearchedAt.is_null());
                if let Some((last_u, last_id)) = null_cursor {
                    q = q.filter(
                        Condition::any()
                            .add(version_targets::Column::UpdatedAt.gt(last_u))
                            .add(
                                Condition::all()
                                    .add(version_targets::Column::UpdatedAt.eq(last_u))
                                    .add(version_targets::Column::Id.gt(last_id)),
                            ),
                    );
                }
                q.order_by_asc(version_targets::Column::UpdatedAt)
                    .order_by_asc(version_targets::Column::Id)
            } else {
                let mut q = query
                    .filter(version_targets::Column::LastSearchedAt.is_not_null())
                    .filter(version_targets::Column::LastSearchedAt.lte(cooldown_cutoff));
                if let Some((last_s, last_u, last_id)) = non_null_cursor {
                    q = q.filter(
                        Condition::any()
                            .add(version_targets::Column::LastSearchedAt.gt(last_s))
                            .add(
                                Condition::all()
                                    .add(version_targets::Column::LastSearchedAt.eq(last_s))
                                    .add(
                                        Condition::any()
                                            .add(version_targets::Column::UpdatedAt.gt(last_u))
                                            .add(
                                                Condition::all()
                                                    .add(
                                                        version_targets::Column::UpdatedAt
                                                            .eq(last_u),
                                                    )
                                                    .add(version_targets::Column::Id.gt(last_id)),
                                            ),
                                    ),
                            ),
                    );
                }
                q.order_by_asc(version_targets::Column::LastSearchedAt)
                    .order_by_asc(version_targets::Column::UpdatedAt)
                    .order_by_asc(version_targets::Column::Id)
            };

            let candidates = query.limit(page_size).all(self.db.read().conn()).await?;
            if candidates.is_empty() {
                if phase == 0 {
                    phase = 1;
                    continue 'pages;
                }
                break 'pages;
            }
            let page_len = candidates.len();
            total_scanned = total_scanned.saturating_add(page_len);
            if let Some(last) = candidates.last() {
                if phase == 0 {
                    null_cursor = Some((last.updated_at, last.id));
                } else if let Some(s) = last.last_searched_at {
                    non_null_cursor = Some((s, last.updated_at, last.id));
                }
            }
            let advance_phase = (page_len as u64) < page_size;

            // Batch-load active download claims, movie details, series types, and episode coverage.
            let mut movie_details_by_item: HashMap<i64, movie_details::Model> = HashMap::new();
            let mut media_type_by_item: HashMap<i64, String> = HashMap::new();
            let mut series_type_by_item: HashMap<i64, String> = HashMap::new();
            let mut pre_air_eps_by_item: HashMap<i64, HashSet<i64>> = HashMap::new();
            let mut episodes_by_item: HashMap<i64, HashMap<i64, episodes::Model>> = HashMap::new();
            let mut episode_lists_by_item: HashMap<i64, Vec<episodes::Model>> = HashMap::new();
            let mut ep_mon_by_target: HashMap<i64, HashMap<i64, bool>> = HashMap::new();
            let mut ep_cutoff_by_target: HashMap<i64, HashMap<i64, bool>> = HashMap::new();
            let mut covered_eps_by_target: HashMap<i64, HashSet<i64>> = HashMap::new();
            let mut active_movie_targets: HashSet<i64> = HashSet::new();
            let mut active_ep_claims: HashMap<i64, HashSet<i64>> = HashMap::new();
            {
                let conn = self.db.read().conn();
                let item_ids: Vec<i64> = candidates
                    .iter()
                    .map(|c| c.media_item_id)
                    .collect::<HashSet<_>>()
                    .into_iter()
                    .collect();
                let target_ids: Vec<i64> = candidates.iter().map(|c| c.id).collect();
                let target_id_set: HashSet<i64> = target_ids.iter().copied().collect();

                for claim in active_download_claims::Entity::find().all(conn).await? {
                    if let Some((tid, ep_opt)) = parse_claim_key(&claim.claim_key)
                        && target_id_set.contains(&tid)
                    {
                        match ep_opt {
                            None => {
                                active_movie_targets.insert(tid);
                            }
                            Some(eid) => {
                                active_ep_claims.entry(tid).or_default().insert(eid);
                            }
                        }
                    }
                }

                for chunk in item_ids.chunks(SQL_IN_CHUNK_SIZE) {
                    for item in media_items::Entity::find()
                        .filter(media_items::Column::Id.is_in(chunk.iter().copied()))
                        .all(conn)
                        .await?
                    {
                        media_type_by_item.insert(item.id, item.media_type);
                    }
                    for sd in series_details::Entity::find()
                        .filter(series_details::Column::MediaItemId.is_in(chunk.iter().copied()))
                        .all(conn)
                        .await?
                    {
                        series_type_by_item.insert(sd.media_item_id, sd.series_type);
                    }
                    if auto_cfg.broadcast_pre_air_guard_enabled {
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
                        .order_by_asc(episodes::Column::SeasonNumber)
                        .order_by_asc(episodes::Column::EpisodeNumber)
                        .all(conn)
                        .await?
                    {
                        if auto_cfg.broadcast_pre_air_guard_enabled && is_episode_pre_air(&ep, now)
                        {
                            pre_air_eps_by_item
                                .entry(ep.media_item_id)
                                .or_default()
                                .insert(ep.id);
                        }
                        episode_lists_by_item
                            .entry(ep.media_item_id)
                            .or_default()
                            .push(ep.clone());
                        episodes_by_item
                            .entry(ep.media_item_id)
                            .or_default()
                            .insert(ep.id, ep);
                    }
                }

                let mut file_to_target: HashMap<i64, i64> = HashMap::new();
                let mut file_ids = Vec::new();
                for chunk in target_ids.chunks(SQL_IN_CHUNK_SIZE) {
                    for vte in version_target_episodes::Entity::find()
                        .filter(
                            version_target_episodes::Column::VersionTargetId
                                .is_in(chunk.iter().copied()),
                        )
                        .all(conn)
                        .await?
                    {
                        ep_mon_by_target
                            .entry(vte.version_target_id)
                            .or_default()
                            .insert(vte.episode_id, vte.monitored);
                        ep_cutoff_by_target
                            .entry(vte.version_target_id)
                            .or_default()
                            .insert(vte.episode_id, vte.cutoff_met);
                    }
                    for f in media_files::Entity::find()
                        .filter(media_files::Column::VersionTargetId.is_in(chunk.iter().copied()))
                        .all(conn)
                        .await?
                    {
                        file_to_target.insert(f.id, f.version_target_id);
                        file_ids.push(f.id);
                    }
                }
                for chunk in file_ids.chunks(SQL_IN_CHUNK_SIZE) {
                    for j in media_file_episodes::Entity::find()
                        .filter(
                            media_file_episodes::Column::MediaFileId.is_in(chunk.iter().copied()),
                        )
                        .all(conn)
                        .await?
                    {
                        if let Some(&tid) = file_to_target.get(&j.media_file_id) {
                            covered_eps_by_target
                                .entry(tid)
                                .or_default()
                                .insert(j.episode_id);
                        }
                    }
                }
            }

            for target in candidates {
                if cancel.is_cancelled() {
                    return Err(CoreError::BadRequest("Sweep cancelled".into()));
                }
                if summary.targets_checked >= effective_batch {
                    break 'pages;
                }
                if max_per_hour > 0 && hourly_grabs >= max_per_hour {
                    tracing::info!(
                        hourly_grabs,
                        max_per_hour,
                        "max_auto_grabs_per_hour cap reached mid-sweep; stopping"
                    );
                    break 'pages;
                }
                if let Some(cap) = max_concurrent_cap
                    && self.active_download_count().await.unwrap_or(0) >= cap
                {
                    tracing::info!(
                        cap,
                        "max_concurrent_downloads cap reached mid-sweep; stopping early"
                    );
                    break 'pages;
                }
                let is_movie = media_type_by_item
                    .get(&target.media_item_id)
                    .is_some_and(|mt| mt == "movie");
                if is_movie && active_movie_targets.contains(&target.id) {
                    tracing::debug!(
                        version_target_id = target.id,
                        "skipping movie target with active download claim"
                    );
                    continue;
                }
                if auto_cfg.broadcast_pre_air_guard_enabled
                    && is_movie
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

                let scopes = if is_movie {
                    vec![(None, None)]
                } else {
                    let item_eps = episode_lists_by_item
                        .get(&target.media_item_id)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    let planned = plan_series_sweep_scopes(
                        scope.sweep_mode,
                        target.cutoff_met,
                        series_type_by_item
                            .get(&target.media_item_id)
                            .map(String::as_str),
                        item_eps,
                        ep_mon_by_target.get(&target.id),
                        ep_cutoff_by_target.get(&target.id),
                        covered_eps_by_target.get(&target.id),
                        active_ep_claims.get(&target.id),
                        pre_air_eps_by_item.get(&target.media_item_id),
                        auto_cfg.broadcast_pre_air_guard_enabled,
                        media_cfg.episode_title_required,
                        now,
                    );
                    if planned.is_empty() {
                        continue;
                    }
                    planned
                };

                if summary.targets_checked > 0 && !pace.is_zero() {
                    tokio::select! {
                        _ = cancel.cancelled() => return Err(CoreError::BadRequest("Sweep cancelled".into())),
                        _ = tokio::time::sleep(pace) => {}
                    }
                }
                summary.targets_checked += 1;

                let tid = VersionTargetId::new(target.id);
                let pre_air_eps = pre_air_eps_by_item.get(&target.media_item_id);
                let mut covered_episodes: HashSet<EpisodeId> = HashSet::new();
                let mut failed_ep_ids: HashSet<EpisodeId> = HashSet::new();
                let mut movie_grabbed = false;
                let mut movie_grab_failed = false;
                let mut any_search_succeeded = false;

                for (scope_idx, (scope_season, scope_ep)) in scopes.into_iter().enumerate() {
                    if cancel.is_cancelled() {
                        return Err(CoreError::BadRequest("Sweep cancelled".into()));
                    }
                    if scope_idx > 0 && !pace.is_zero() {
                        tokio::select! {
                            _ = cancel.cancelled() => return Err(CoreError::BadRequest("Sweep cancelled".into())),
                            _ = tokio::time::sleep(pace) => {}
                        }
                    }
                    summary.searches_run += 1;
                    let search_res = match tokio::select! {
                        _ = cancel.cancelled() => return Err(CoreError::BadRequest("Sweep cancelled".into())),
                        r = self.search_target(tid, scope_season, scope_ep, false) => r,
                    } {
                        Ok(r) => {
                            if r.indexers_queried > 0
                                && r.indexer_telemetry.iter().any(|t| t.status == "ok")
                            {
                                any_search_succeeded = true;
                            }
                            r
                        }
                        Err(e) => {
                            summary.errors.push(format!(
                                "Target {}: {}",
                                target.id,
                                redact_secrets_in_text(&e.to_string())
                            ));
                            continue;
                        }
                    };
                    summary.errors.extend(search_res.indexer_errors);

                    for best in search_res.releases.into_iter().filter(|r| r.accepted) {
                        if auto_cfg.broadcast_pre_air_guard_enabled
                            && !best.matched_episode_ids.is_empty()
                            && let Some(pre_set) = pre_air_eps
                            && if best.is_season_pack {
                                best.matched_episode_ids
                                    .iter()
                                    .any(|eid| pre_set.contains(&eid.as_i64()))
                            } else {
                                best.matched_episode_ids
                                    .iter()
                                    .all(|eid| pre_set.contains(&eid.as_i64()))
                            }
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
                                    movie_grabbed = true;
                                    break;
                                }
                                covered_episodes.extend(matched_eps);
                                if max_per_hour > 0 && hourly_grabs >= max_per_hour {
                                    tracing::info!(
                                        hourly_grabs,
                                        max_per_hour,
                                        "max_auto_grabs_per_hour cap reached mid-sweep; stopping"
                                    );
                                    break 'pages;
                                }
                                if let Some(cap) = max_concurrent_cap
                                    && self.active_download_count().await.unwrap_or(0) >= cap
                                {
                                    tracing::info!(
                                        cap,
                                        "max_concurrent_downloads cap reached mid-sweep; stopping early"
                                    );
                                    break 'pages;
                                }
                            }
                            Ok(GrabOutcome::Delayed(_)) => {
                                proto_failures.insert(protocol, 0);
                                summary.delayed_grabs += 1;
                                hourly_grabs = hourly_grabs.saturating_add(1);
                                if matched_eps.is_empty() {
                                    movie_grabbed = true;
                                    break;
                                }
                                covered_episodes.extend(matched_eps);
                                if max_per_hour > 0 && hourly_grabs >= max_per_hour {
                                    tracing::info!(
                                        hourly_grabs,
                                        max_per_hour,
                                        "max_auto_grabs_per_hour cap reached mid-sweep; stopping"
                                    );
                                    break 'pages;
                                }
                            }
                            Err(CoreError::Conflict(msg)) => {
                                if msg.contains("Maximum concurrent downloads") {
                                    break 'pages;
                                }
                                continue;
                            }
                            Err(CoreError::Forbidden(msg)) => {
                                summary.errors.push(format!("Target {}: {msg}", target.id));
                                break 'pages;
                            }
                            Err(e) => {
                                *proto_failures.entry(protocol).or_insert(0) += 1;
                                if matched_eps.is_empty() {
                                    movie_grab_failed = true;
                                } else {
                                    failed_ep_ids.extend(matched_eps);
                                }
                                summary.errors.push(format!(
                                    "Target {}: {}",
                                    target.id,
                                    redact_secrets_in_text(&e.to_string())
                                ));
                            }
                        }
                    }
                }

                let has_uncovered_grab_failure = (movie_grab_failed && !movie_grabbed)
                    || failed_ep_ids
                        .iter()
                        .any(|eid| !covered_episodes.contains(eid));
                if any_search_succeeded && !has_uncovered_grab_failure {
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
                }
            }

            if advance_phase {
                if phase == 0 {
                    phase = 1;
                } else {
                    break 'pages;
                }
            }
        }

        Ok(summary)
    }
}
