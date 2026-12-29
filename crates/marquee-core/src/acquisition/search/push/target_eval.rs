//! Per-target evaluation, hourly cap enforcement, and grab dispatch for pushed releases.
//!
//! Owns `AcquisitionService::evaluate_and_grab_push_target`. Does *not* own request validation
//! (`push::mod`) or catalog scope preloading (`push::scope`).
//! Invariant: reuses `ctx.auto_cfg` and counts both `tracked_downloads` and pending
//! `pending_delayed_grabs` against `max_auto_grabs_per_hour`.

use std::collections::HashMap;

use chrono::{Duration, Utc};
use marquee_db::entities::{
    active_download_claims, episodes, media_items, pending_delayed_grabs, tracked_downloads,
    version_targets,
};
use marquee_domain::{FreeleechMode, MediaType, VersionTargetId};
use marquee_integrations::http::{redact_secrets_in_text, redact_urls_in_text};
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter};

use super::scope::PushEvalState;
use super::{PushReleaseContext, PushReleaseOutcome};
use crate::acquisition::grab::{
    GrabOutcome, GrabReleaseRequest, build_claim_keys, dedup_episode_ids,
    select_delay_profile_for_media_type,
};
use crate::acquisition::search::auto_sweep::{
    is_episode_pre_air, is_movie_pre_air, should_skip_tba_episodes,
};
use crate::acquisition::search::evaluate::{TargetReleaseEvalInput, evaluate_release_for_target};
use crate::acquisition::search::indexer_matches_target_tags;
use crate::acquisition::search::matching::match_release_to_item_episodes;
use crate::acquisition::{AcquisitionService, SQL_IN_CHUNK_SIZE};
use crate::error::CoreError;

impl AcquisitionService {
    pub(super) async fn evaluate_and_grab_push_target(
        &self,
        item: &media_items::Model,
        target: &version_targets::Model,
        ctx: &PushReleaseContext,
        eval_state: &PushEvalState,
        seadex_by_item: &mut HashMap<
            i64,
            (bool, Option<marquee_integrations::quality_sync::SeaDexEntry>),
        >,
    ) -> Result<PushReleaseOutcome, CoreError> {
        let empty_fmap: HashMap<i64, Vec<i64>> = HashMap::new();
        let empty_mon: HashMap<i64, bool> = HashMap::new();
        let mut rejections = Vec::new();
        let media_type = item.media_type.parse::<MediaType>().ok();
        let tag_ids = eval_state
            .tags_by_target
            .get(&target.id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let is_blocklisted = eval_state.blocklist.is_blocked(
            item.id,
            ctx.protocol,
            &ctx.title,
            ctx.info_hash.as_deref(),
        );

        let (indexer_min_seeders, indexer_freeleech_mode) =
            if let Some(ref idx_row) = ctx.matched_indexer {
                if !indexer_matches_target_tags(&ctx.idx_tags, tag_ids) {
                    rejections.push("Indexer tags do not match target tags".to_string());
                }
                (
                    idx_row.minimum_seeders,
                    idx_row
                        .freeleech_mode
                        .parse::<FreeleechMode>()
                        .unwrap_or(FreeleechMode::None),
                )
            } else {
                (0, FreeleechMode::None)
            };

        if ctx.auto_cfg.broadcast_pre_air_guard_enabled
            && item.media_type == "movie"
            && is_movie_pre_air(
                &target.minimum_availability,
                eval_state.movie_details_by_item.get(&item.id),
                ctx.now.date_naive(),
                ctx.availability_delay_days,
            )
        {
            rejections.push("Movie has not reached minimum availability yet".to_string());
        }

        let delay_profile = select_delay_profile_for_media_type(
            &eval_state.delay_profiles,
            tag_ids,
            media_type,
        );

        let target_ep_mon = eval_state
            .ep_mon_by_target
            .get(&target.id)
            .unwrap_or(&empty_mon);
        let (ep_ids, is_season_pack) = if item.media_type == "movie" {
            (Vec::new(), false)
        } else {
            let item_eps = eval_state
                .episodes_by_item
                .get(&item.id)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let (eps, sp) =
                match_release_to_item_episodes(&item.media_type, &ctx.parsed, item_eps);
            if eps.is_empty() {
                rejections.push("Could not match release to any known episode".to_string());
            } else {
                if !eps
                    .iter()
                    .any(|eid| target_ep_mon.get(&eid.as_i64()).copied().unwrap_or(true))
                {
                    rejections.push("Matched episode(s) are not monitored".to_string());
                }
                if ctx.auto_cfg.broadcast_pre_air_guard_enabled
                    && if sp {
                        eps.iter().any(|eid| {
                            item_eps
                                .iter()
                                .find(|e| e.id == eid.as_i64())
                                .is_some_and(|e| is_episode_pre_air(e, ctx.now))
                        })
                    } else {
                        eps.iter().all(|eid| {
                            item_eps
                                .iter()
                                .find(|e| e.id == eid.as_i64())
                                .is_some_and(|e| is_episode_pre_air(e, ctx.now))
                        })
                    }
                {
                    rejections.push("Matched episode(s) have not aired yet".to_string());
                }
                if ctx.episode_title_required != marquee_domain::EpisodeTitleRequired::Never {
                    let matched_models: Vec<&episodes::Model> = eps
                        .iter()
                        .filter_map(|eid| item_eps.iter().find(|e| e.id == eid.as_i64()))
                        .collect();
                    if should_skip_tba_episodes(
                        ctx.episode_title_required,
                        sp || eps.len() > 1,
                        &matched_models,
                        ctx.now,
                    ) {
                        rejections.push("Matched episode title is still TBA".to_string());
                    }
                }
            }
            (eps, sp)
        };

        let (is_mapped_anime, seadex_entry) =
            if matches!(item.media_type.as_str(), "anime" | "movie" | "series") {
                if let std::collections::hash_map::Entry::Vacant(e) = seadex_by_item.entry(item.id)
                {
                    let fetched = self
                        .resolve_anime_and_seadex_for_item(item, None, ctx.auto_cfg.seadex_enabled)
                        .await;
                    e.insert(fetched);
                }
                seadex_by_item
                    .get(&item.id)
                    .map(|(mapped, opt)| (*mapped, opt.as_ref()))
                    .unwrap_or((false, None))
            } else {
                (false, None)
            };

        let target_files = eval_state
            .existing_by_target
            .get(&target.id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let f_ep_map = eval_state
            .file_ep_by_target
            .get(&target.id)
            .unwrap_or(&empty_fmap);
        let profile = target
            .quality_profile_id
            .and_then(|pid| eval_state.profiles_cache.get(&pid));

        let ep_runtime_by_id: HashMap<i64, i32> = eval_state
            .episodes_by_item
            .get(&item.id)
            .map(|eps| {
                eps.iter()
                    .filter_map(|e| e.runtime_mins.filter(|&m| m > 0).map(|m| (e.id, m)))
                    .collect()
            })
            .unwrap_or_default();
        let eval_out = evaluate_release_for_target(&TargetReleaseEvalInput {
            release_title: &ctx.title,
            parsed: &ctx.parsed,
            protocol: ctx.protocol,
            size_bytes: ctx.size_u64,
            seeders: ctx.seeders,
            info_hash: ctx.info_hash.as_deref(),
            is_freeleech: ctx.is_freeleech,
            flags: &ctx.flags,
            indexer_id: ctx.effective_indexer_id,
            indexer_min_seeders,
            indexer_freeleech_mode,
            is_blocklisted,
            item,
            target,
            tag_ids,
            target_media_type: media_type,
            matched_ep_ids: &ep_ids,
            ep_runtime_by_id: &ep_runtime_by_id,
            existing_files: target_files,
            file_ep_map: f_ep_map,
            target_ep_mon,
            profile,
            ruleset: &eval_state.ruleset,
            delay_profile,
            bad_groups: &eval_state.bad_groups,
            seadex_entry,
            seadex_best_bonus: Some(ctx.auto_cfg.seadex_best_bonus),
            seadex_preferred_bonus: Some(ctx.auto_cfg.seadex_preferred_bonus),
            is_mapped_anime,
            is_daily_series: eval_state
                .is_daily_by_item
                .get(&item.id)
                .copied()
                .unwrap_or(false),
            propers_repacks_policy: ctx.auto_cfg.propers_repacks_policy,
            require_profile: true,
        });
        rejections.extend(eval_out.rejections);
        let (quality, quality_rank, matched_formats, custom_format_score) = (
            eval_out.eval.quality,
            eval_out.eval.quality_rank,
            eval_out.eval.matched_formats,
            eval_out.eval.custom_format_score,
        );

        if rejections.is_empty() && (item.media_type == "movie" || !ep_ids.is_empty()) {
            let ep_ids_raw = dedup_episode_ids(&ep_ids);
            let claim_keys = build_claim_keys(target.id, &item.media_type, &ep_ids_raw);
            let conn = self.db.read().conn();
            let mut has_claim = false;
            for chunk in claim_keys.chunks(SQL_IN_CHUNK_SIZE) {
                if active_download_claims::Entity::find()
                    .filter(active_download_claims::Column::ClaimKey.is_in(chunk.iter().cloned()))
                    .count(conn)
                    .await?
                    > 0
                {
                    has_claim = true;
                    break;
                }
            }
            if has_claim {
                rejections.push(
                    "An active download claim already exists for this target or episode"
                        .to_string(),
                );
            }
        }

        let mut grabbed = false;
        let mut delayed = false;
        if rejections.is_empty() {
            let max_per_hour =
                usize::try_from(ctx.auto_cfg.max_auto_grabs_per_hour.max(0)).unwrap_or(0);
            if max_per_hour > 0 {
                let since = (Utc::now() - Duration::hours(1)).fixed_offset();
                let conn = self.db.read().conn();
                let tracked_count = tracked_downloads::Entity::find()
                    .filter(tracked_downloads::Column::GrabbedAt.gte(since))
                    .count(conn)
                    .await?;
                let delayed_count = pending_delayed_grabs::Entity::find()
                    .filter(pending_delayed_grabs::Column::State.eq("pending"))
                    .filter(pending_delayed_grabs::Column::CreatedAt.gte(since))
                    .count(conn)
                    .await?;
                let total_count = tracked_count.saturating_add(delayed_count);
                if usize::try_from(total_count).unwrap_or(usize::MAX) >= max_per_hour {
                    rejections.push(format!(
                        "Hourly auto-grab limit reached ({max_per_hour}/hr)"
                    ));
                }
            }
        }
        if rejections.is_empty() {
            let grab_req = GrabReleaseRequest {
                version_target_id: VersionTargetId::new(target.id),
                episode_ids: ep_ids.clone(),
                release_title: ctx.title.clone(),
                download_url: ctx.download_url.clone(),
                protocol: ctx.protocol,
                indexer_id: ctx.effective_indexer_id,
                indexer_name: (!ctx.effective_indexer_name.is_empty())
                    .then(|| ctx.effective_indexer_name.clone()),
                download_client_id: ctx.validated_client_id,
                quality: Some(quality.clone()),
                custom_format_score: Some(custom_format_score),
                size_bytes: ctx.size_bytes,
                published_at: ctx.publish_date,
                info_hash: ctx.info_hash.clone(),
                is_season_pack,
                bypass_delay: false,
                fallback_triggered: false,
            };
            match self.hold_or_grab_release(grab_req).await {
                Ok(GrabOutcome::Grabbed(_)) => {
                    grabbed = true;
                }
                Ok(GrabOutcome::Delayed(_)) => {
                    delayed = true;
                }
                Err(CoreError::Forbidden(msg)) => {
                    return Err(CoreError::Forbidden(msg));
                }
                Err(err) => {
                    rejections.push(redact_secrets_in_text(&redact_urls_in_text(
                        &err.to_string(),
                    )));
                }
            }
        }

        let approved = rejections.is_empty();
        Ok(PushReleaseOutcome {
            guid: ctx.guid.clone(),
            title: ctx.title.clone(),
            protocol: ctx.protocol,
            download_url_redacted: ctx.download_url_redacted.clone(),
            info_url: ctx.info_url_redacted.clone(),
            size_bytes: ctx.size_u64,
            indexer_id: ctx.effective_indexer_id,
            indexer_name: ctx.effective_indexer_name.clone(),
            seeders: ctx.seeders,
            leechers: ctx.leechers,
            flags: ctx.flags.clone(),
            published_at: ctx.publish_date,
            age_hours: ctx.age_hours,
            quality,
            quality_rank,
            matched_formats,
            custom_format_score,
            version_target_id: Some(VersionTargetId::new(target.id)),
            media_type,
            matched_episode_ids: ep_ids,
            is_season_pack,
            approved,
            rejected: !approved,
            rejections,
            grabbed,
            delayed,
        })
    }
}
