//! RSS candidate evaluation and strict total-order cross-feed ranking.
//!
//! Owns `RssCandidateGrab`, `AcquisitionService::collect_rss_candidates`, and
//! `sort_rss_candidates`. Does *not* poll feeds (`rss_sync::mod`) or load snapshots
//! (`rss_sync::state`).
//! Invariant: strict total ordering across mixed protocol preferences so override candidates
//! always rank ahead of tiebreak candidates.

use std::collections::HashMap;

use marquee_db::entities::{episodes, indexers};
use marquee_domain::parser::parse_release_name;
use marquee_domain::{
    DownloadProtocol, FreeleechMode, IndexerId, MediaType, PropersRepacksPolicy, VersionTargetId,
};
use marquee_integrations::indexers::RawRelease;

use super::state::{RssLazyCache, RssSyncState};
use crate::acquisition::AcquisitionService;
use crate::acquisition::grab::{GrabReleaseRequest, select_delay_profile_for_media_type};
use crate::acquisition::search::auto_sweep::{
    is_episode_pre_air, is_movie_pre_air, should_skip_tba_episodes,
};
use crate::acquisition::search::evaluate::{TargetReleaseEvalInput, evaluate_release_for_target};
use crate::acquisition::search::indexer_matches_target_tags;
use crate::acquisition::search::matching::{
    looks_like_tv_release, match_release_to_item_episodes, release_matches_item_constraints,
};
use crate::acquisition::search::query_and_rank::ProtocolRanking;
use crate::error::CoreError;
use crate::quality::PreferredProtocol;

pub(super) struct RssCandidateGrab {
    pub(super) target_id: i64,
    pub(super) is_movie: bool,
    pub(super) ep_ids: Vec<i64>,
    pub(super) indexer_id: i64,
    pub(super) indexer_priority: i32,
    pub(super) prefers_protocol_override: bool,
    pub(super) prefers_protocol_tiebreak: bool,
    pub(super) is_season_pack: bool,
    pub(super) quality_rank: Option<usize>,
    pub(super) custom_format_score: i32,
    pub(super) preferred_size_delta_tenths: Option<u32>,
    pub(super) is_freeleech: bool,
    pub(super) seeders: Option<i32>,
    pub(super) revision: (u8, u8),
    pub(super) grab_req: GrabReleaseRequest,
}

impl AcquisitionService {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn collect_rss_candidates(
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
        let looks_like_tv = looks_like_tv_release(&parsed, &rel.categories);
        let mut candidate_item_ids = state.catalog.find_by_title(&parsed.title);
        let ext_matched_ids = state.catalog.ext_lookup.find_matches(rel, looks_like_tv);
        candidate_item_ids.extend(ext_matched_ids.iter().copied());
        if candidate_item_ids.is_empty() {
            return Ok(());
        }

        let idx_tags = state
            .tags_by_indexer
            .get(&idx_row.id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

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
                .is_blocked(item.id, rel.protocol, &rel.title, rel.info_hash.as_deref())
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
                    let pre_air_hit = if sp {
                        eps.iter().any(|eid| {
                            item_eps
                                .iter()
                                .find(|e| e.id == eid.as_i64())
                                .is_some_and(|e| is_episode_pre_air(e, state.now))
                        })
                    } else {
                        eps.iter().all(|eid| {
                            item_eps
                                .iter()
                                .find(|e| e.id == eid.as_i64())
                                .is_some_and(|e| is_episode_pre_air(e, state.now))
                        })
                    };
                    if state.broadcast_pre_air_guard_enabled && pre_air_hit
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

                let (is_mapped_anime, seadex_entry) =
                    if matches!(item.media_type.as_str(), "anime" | "movie" | "series") {
                        if let std::collections::hash_map::Entry::Vacant(e) =
                            lazy.seadex_by_item.entry(item.id)
                        {
                            let fetched = self
                                .resolve_anime_and_seadex_for_item(item, None, state.seadex_enabled)
                                .await;
                            e.insert(fetched);
                        }
                        lazy.seadex_by_item
                            .get(&item.id)
                            .map(|(mapped, opt)| (*mapped, opt.as_ref()))
                            .unwrap_or((false, None))
                    } else {
                        (false, None)
                    };

                let target_files = lazy
                    .existing_by_target
                    .get(&target.id)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let empty_fmap = HashMap::new();
                let empty_mon = HashMap::new();
                let empty_runtimes = HashMap::new();
                let f_ep_map = lazy.file_ep_by_target.get(&target.id).unwrap_or(&empty_fmap);
                let ep_mon = target_ep_mon.unwrap_or(&empty_mon);
                let ep_runtime_by_id = lazy
                    .ep_runtime_by_item
                    .get(&item.id)
                    .unwrap_or(&empty_runtimes);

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
                    is_blocklisted: false,
                    item,
                    target,
                    tag_ids,
                    target_media_type,
                    matched_ep_ids: &ep_ids,
                    ep_runtime_by_id,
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
                    is_mapped_anime,
                    is_daily_series: lazy.is_daily_by_item.get(&item.id).copied().unwrap_or(false),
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

                let prefers_protocol_override = matches!(protocol_ranking, ProtocolRanking::Override(pref) if rel.protocol == pref);
                let prefers_protocol_tiebreak = matches!(protocol_ranking, ProtocolRanking::Tiebreaker(pref) if rel.protocol == pref);

                out.push(RssCandidateGrab {
                    target_id: target.id,
                    is_movie: item.media_type == "movie",
                    ep_ids: ep_ids_raw,
                    indexer_id: idx_row.id,
                    indexer_priority: idx_row.priority,
                    prefers_protocol_override,
                    prefers_protocol_tiebreak,
                    is_season_pack,
                    quality_rank: eval_out.eval.quality_rank,
                    custom_format_score: eval_out.eval.custom_format_score,
                    preferred_size_delta_tenths: eval_out.eval.preferred_size_delta_tenths,
                    is_freeleech: rel.is_freeleech,
                    seeders: rel.seeders,
                    revision: (parsed.revision.real, parsed.revision.version),
                    grab_req,
                });
            }
        }

        Ok(())
    }
}

pub(super) fn sort_rss_candidates(
    candidates: &mut [RssCandidateGrab],
    prefer_freeleech_map: &HashMap<i64, FreeleechMode>,
    propers_repacks_policy: PropersRepacksPolicy,
) {
    candidates.sort_by(|a, b| {
        let rev_cmp = if propers_repacks_policy != PropersRepacksPolicy::DoNotPrefer {
            b.revision.cmp(&a.revision)
        } else {
            std::cmp::Ordering::Equal
        };
        b.prefers_protocol_override
            .cmp(&a.prefers_protocol_override)
            .then_with(|| b.is_season_pack.cmp(&a.is_season_pack))
            .then_with(|| {
                a.quality_rank
                    .unwrap_or(usize::MAX)
                    .cmp(&b.quality_rank.unwrap_or(usize::MAX))
            })
            .then_with(|| b.custom_format_score.cmp(&a.custom_format_score))
            .then(rev_cmp)
            .then_with(|| {
                a.preferred_size_delta_tenths
                    .unwrap_or(u32::MAX)
                    .cmp(&b.preferred_size_delta_tenths.unwrap_or(u32::MAX))
            })
            .then_with(|| b.prefers_protocol_tiebreak.cmp(&a.prefers_protocol_tiebreak))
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
            .then_with(|| a.indexer_priority.cmp(&b.indexer_priority))
            .then_with(|| b.seeders.unwrap_or(0).cmp(&a.seeders.unwrap_or(0)))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sort_rss_candidates_is_total_order_across_mixed_target_protocol_preferences() {
        let mk = |target_id: i64,
                  prefers_protocol_override: bool,
                  prefers_protocol_tiebreak: bool,
                  indexer_priority: i32,
                  seeders: i32| RssCandidateGrab {
            target_id,
            is_movie: true,
            ep_ids: Vec::new(),
            indexer_id: 1,
            indexer_priority,
            prefers_protocol_override,
            prefers_protocol_tiebreak,
            is_season_pack: false,
            quality_rank: Some(2),
            custom_format_score: 100,
            preferred_size_delta_tenths: Some(5),
            is_freeleech: false,
            seeders: Some(seeders),
            revision: (0, 0),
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
            cands.push(mk(i, i % 5 == 0, i % 2 == 0, (i % 3) as i32, (i % 7) as i32));
        }
        let fl_map = HashMap::new();
        sort_rss_candidates(&mut cands, &fl_map, PropersRepacksPolicy::DoNotPrefer);
        assert!(cands[0].prefers_protocol_override);
        assert!(
            cands
                .windows(2)
                .all(|w| w[0].prefers_protocol_override >= w[1].prefers_protocol_override)
        );

        let mut prio_tie = vec![mk(1, false, false, 10, 500), mk(2, false, false, 1, 5)];
        sort_rss_candidates(&mut prio_tie, &fl_map, PropersRepacksPolicy::DoNotPrefer);
        assert_eq!(prio_tie[0].target_id, 2);
    }
}
