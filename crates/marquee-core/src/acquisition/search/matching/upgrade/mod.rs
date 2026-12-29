//! Episode matching, per-episode size normalization, and symmetric on-disk upgrade evaluation.
//!
//! Owns `match_release_to_item_episodes`, `normalize_candidate_size_bytes`, `candidate_eval_for_upgrade`,
//! `UpgradeTargetContext`, `evaluate_upgrade_over_target`, `is_candidate_upgrade_over_target`, and
//! `looks_like_tv_release`. Does *not* own catalog title/external-ID indexing (`matching::catalog_index`).
//! Invariants: strips transient `indexer_flags` during upgrade comparison, normalizes multi-episode
//! on-disk file sizes, caps anime absolute ranges at 150 (skipping ambiguous oversized ranges),
//! and guards against proper/repack downgrades under `PreferAndUpgrade`.

#[cfg(test)]
mod tests;

use std::collections::{BTreeSet, HashMap, HashSet};

use marquee_db::entities::{episodes, media_files};
use marquee_db::rollups::{extract_explicit_audio_languages, parse_file_with_metadata};
use marquee_domain::parser::ParsedRelease;
use marquee_domain::quality::{
    QualityProfile, ReleaseEvaluation, ScoreContext, is_upgrade_with_policy,
    score_parsed_release_with_context, score_release_with_context,
};
use marquee_domain::{EpisodeId, PropersRepacksPolicy};
use marquee_integrations::quality_sync::{SeaDexEntry, match_release_to_seadex};

const MAX_ANIME_ABSOLUTE_RANGE: i32 = 150;

pub(crate) fn match_release_to_item_episodes(
    media_type: &str,
    parsed: &ParsedRelease,
    item_episodes: &[episodes::Model],
) -> (Vec<EpisodeId>, bool) {
    if item_episodes.is_empty() {
        return (Vec::new(), false);
    }

    let mut matched = BTreeSet::new();
    let mut is_season_pack = false;

    if let Some(s) = parsed.season {
        let ep_nums: Vec<i32> = if !parsed.episodes.is_empty() {
            parsed.episodes.clone()
        } else if let Some(ep) = parsed.episode {
            vec![ep]
        } else {
            Vec::new()
        };

        if !ep_nums.is_empty() {
            // Apply scene-first precedence per episode number so partial TheXEM mappings
            // never drop unmapped episodes in a multi-episode release.
            for &ep_num in &ep_nums {
                let mut scene_for_ep = Vec::new();
                for ep in item_episodes {
                    if ep.scene_season_number == Some(s) && ep.scene_episode_number == Some(ep_num)
                    {
                        scene_for_ep.push(ep.id);
                    }
                }
                if !scene_for_ep.is_empty() {
                    matched.extend(scene_for_ep);
                } else {
                    for ep in item_episodes {
                        if ep.season_number == s && ep.episode_number == ep_num {
                            matched.insert(ep.id);
                        }
                    }
                }
            }
        } else if parsed.is_batch {
            let s_end = parsed.season_end.filter(|&e| e > s).unwrap_or(s);
            for cur_s in s..=s_end {
                let mut scene_matched = BTreeSet::new();
                for ep in item_episodes {
                    if ep.scene_season_number == Some(cur_s) {
                        scene_matched.insert(ep.id);
                    }
                }
                if !scene_matched.is_empty() {
                    matched.extend(scene_matched);
                } else {
                    for ep in item_episodes {
                        if ep.season_number == cur_s {
                            matched.insert(ep.id);
                        }
                    }
                }
            }
            if !matched.is_empty() {
                is_season_pack = true;
            }
        }
    }

    if matched.is_empty()
        && let Some(ref air_date) = parsed.air_date
    {
        for ep in item_episodes {
            if ep.air_date.as_deref() == Some(air_date.as_str()) {
                matched.insert(ep.id);
            }
        }
    }

    if matched.is_empty()
        && (media_type == "anime" || parsed.season.is_none())
        && let Some(abs_start) = parsed.absolute_episode
    {
        let abs_end_opt = match parsed.absolute_episode_end {
            Some(end) if end < abs_start || end - abs_start > MAX_ANIME_ABSOLUTE_RANGE => None,
            Some(end) => Some(end),
            None => Some(abs_start),
        };
        if let Some(abs_end) = abs_end_opt {
            if abs_end > abs_start || parsed.is_batch {
                is_season_pack = true;
            }
            // Apply scene-first precedence per absolute number so partial TheXEM mappings
            // never drop unmapped episodes from an anime batch release.
            for abs_num in abs_start..=abs_end {
                let mut scene_for_abs = Vec::new();
                for ep in item_episodes {
                    if ep.scene_absolute_number == Some(abs_num) {
                        scene_for_abs.push(ep.id);
                    }
                }
                if !scene_for_abs.is_empty() {
                    matched.extend(scene_for_abs);
                } else {
                    for ep in item_episodes {
                        if ep.absolute_number == Some(abs_num) {
                            matched.insert(ep.id);
                        }
                    }
                }
            }
        }
    }

    (
        matched.into_iter().map(EpisodeId::new).collect(),
        is_season_pack,
    )
}

/// Normalize a candidate or on-disk file's total byte size to a per-episode byte size when it
/// covers multiple episodes so MB/min and `SizeSpecification` rules compare apples-to-apples.
pub(in crate::acquisition::search) fn normalize_candidate_size_bytes(
    size_bytes: Option<u64>,
    matched_episode_count: usize,
) -> Option<u64> {
    let bytes = size_bytes.filter(|&b| b > 0)?;
    if matched_episode_count > 1 {
        Some((bytes / (matched_episode_count as u64)).max(1))
    } else {
        Some(bytes)
    }
}

/// Computes the average positive runtime (in minutes) across `ep_ids` using per-episode runtimes
/// with `fallback_item_runtime` for any episode lacking one. Matches `normalize_candidate_size_bytes`
/// so multi-episode MB/min scoring compares average per-episode size against average runtime.
pub(in crate::acquisition::search) fn resolve_episodes_runtime_mins(
    ep_ids: &[i64],
    ep_runtime_by_id: &HashMap<i64, i32>,
    fallback_item_runtime: Option<i32>,
) -> Option<i32> {
    let fallback = fallback_item_runtime.filter(|&m| m > 0);
    let mut sum: i64 = 0;
    let mut count: i64 = 0;
    for &eid in ep_ids {
        if let Some(mins) = ep_runtime_by_id
            .get(&eid)
            .copied()
            .filter(|&m| m > 0)
            .or(fallback)
        {
            sum += i64::from(mins);
            count += 1;
        }
    }
    if count > 0 {
        i32::try_from((sum + count / 2) / count)
            .ok()
            .filter(|&m| m > 0)
    } else {
        fallback
    }
}

/// Score a candidate release for upgrade comparison against on-disk `media_files` without
/// non-persisted `indexer_flags` so transient flags cannot trigger infinite upgrade loops.
#[allow(clippy::too_many_arguments)]
pub(in crate::acquisition::search) fn candidate_eval_for_upgrade<'a>(
    raw_title: &str,
    base_eval: &ReleaseEvaluation,
    indexer_flags: &[String],
    size_bytes: Option<u64>,
    runtime_mins: Option<i32>,
    original_language: Option<&'a str>,
    release_year: Option<i32>,
    community_bad_groups: &'a [String],
    seadex_match: Option<&'a marquee_domain::quality::SeaDexMatch>,
    seadex_best_bonus: Option<i32>,
    seadex_preferred_bonus: Option<i32>,
    is_mapped_anime: bool,
    is_daily_series: bool,
    profile: &QualityProfile,
    ruleset: &marquee_domain::quality::CompiledRuleset,
) -> ReleaseEvaluation {
    if indexer_flags.is_empty() {
        return base_eval.clone();
    }
    let ctx = ScoreContext {
        size_bytes,
        runtime_mins,
        indexer_flags: &[],
        original_language,
        release_year,
        community_bad_groups,
        seadex_match,
        seadex_best_bonus,
        seadex_preferred_bonus,
        skip_unscored_cfs: true,
        quality_tier_override: None,
        is_anime_content: is_mapped_anime
            || seadex_match.is_some()
            || profile.media_type.eq_ignore_ascii_case("anime")
            || profile
                .simple_config
                .as_ref()
                .is_some_and(|c| c.archetype.starts_with("anime")),
        is_daily_series: is_daily_series
            || profile
                .simple_config
                .as_ref()
                .is_some_and(|c| c.enabled && c.archetype.eq_ignore_ascii_case("tv_daily")),
        languages_explicit: false,
    };
    let mut eval = score_release_with_context(raw_title, profile, ruleset, &ctx);
    eval.accepted = base_eval.accepted;
    eval
}

#[allow(clippy::too_many_arguments)]
fn score_media_file(
    f: &media_files::Model,
    override_size_bytes: Option<u64>,
    runtime_mins: Option<i32>,
    original_language: Option<&str>,
    release_year: Option<i32>,
    community_bad_groups: &[String],
    seadex_entry: Option<&SeaDexEntry>,
    seadex_best_bonus: Option<i32>,
    seadex_preferred_bonus: Option<i32>,
    is_mapped_anime: bool,
    is_daily_series: bool,
    profile: &QualityProfile,
    ruleset: &marquee_domain::quality::CompiledRuleset,
) -> ReleaseEvaluation {
    let name = f
        .original_filename
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&f.relative_path);
    // Overlay persisted probed/edited `media_files` metadata (resolution, codec, HDR, audio,
    // quality_tier) so clean filenames like `Movie (2024).mkv` are not downgraded as SD.
    let parsed = parse_file_with_metadata(f);
    let seadex_match = seadex_entry.and_then(|entry| match_release_to_seadex(entry, None, &parsed));
    let quality_tier_override = f
        .quality_tier
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|tier| {
            profile
                .qualities
                .iter()
                .find(|q| q.name.eq_ignore_ascii_case(tier))
                .map(|q| q.name.as_str())
        });
    let ctx = ScoreContext {
        size_bytes: override_size_bytes
            .or_else(|| u64::try_from(f.size_bytes).ok().filter(|&s| s > 0)),
        runtime_mins,
        indexer_flags: &[],
        original_language,
        release_year,
        community_bad_groups,
        seadex_match: seadex_match.as_ref(),
        seadex_best_bonus,
        seadex_preferred_bonus,
        skip_unscored_cfs: true,
        quality_tier_override,
        is_anime_content: is_mapped_anime
            || seadex_match.is_some()
            || profile.media_type.eq_ignore_ascii_case("anime")
            || profile
                .simple_config
                .as_ref()
                .is_some_and(|c| c.archetype.starts_with("anime")),
        is_daily_series: is_daily_series
            || profile
                .simple_config
                .as_ref()
                .is_some_and(|c| c.enabled && c.archetype.eq_ignore_ascii_case("tv_daily")),
        languages_explicit: !extract_explicit_audio_languages(f.audio_languages.as_deref()).is_empty(),
    };
    score_parsed_release_with_context(name, &parsed, profile, ruleset, &ctx)
}

fn pick_best_eval<'a>(
    evals: impl Iterator<Item = &'a ReleaseEvaluation>,
) -> Option<&'a ReleaseEvaluation> {
    let mut best: Option<&ReleaseEvaluation> = None;
    for eval in evals {
        let better = match best {
            None => true,
            Some(prev) => {
                let r_new = eval.quality_rank.unwrap_or(usize::MAX);
                let r_old = prev.quality_rank.unwrap_or(usize::MAX);
                r_new < r_old
                    || (r_new == r_old && eval.custom_format_score > prev.custom_format_score)
            }
        };
        if better {
            best = Some(eval);
        }
    }
    best
}

pub(crate) struct UpgradeTargetContext<'a> {
    pub matched_ep_ids: &'a [EpisodeId],
    pub existing_files: &'a [media_files::Model],
    pub file_ep_map: &'a HashMap<i64, Vec<i64>>,
    pub target_ep_mon: &'a HashMap<i64, bool>,
    pub runtime_mins: Option<i32>,
    pub ep_runtime_by_id: &'a HashMap<i64, i32>,
    pub original_language: Option<&'a str>,
    pub release_year: Option<i32>,
    pub community_bad_groups: &'a [String],
    pub seadex_entry: Option<&'a SeaDexEntry>,
    pub seadex_best_bonus: Option<i32>,
    pub seadex_preferred_bonus: Option<i32>,
    pub is_mapped_anime: bool,
    pub is_daily_series: bool,
    pub profile: &'a QualityProfile,
    pub ruleset: &'a marquee_domain::quality::CompiledRuleset,
    pub propers_repacks_policy: PropersRepacksPolicy,
}

pub(crate) fn evaluate_upgrade_over_target(
    cand_eval: &ReleaseEvaluation,
    target_ctx: &UpgradeTargetContext<'_>,
) -> (bool, bool, Option<String>) {
    let matched_ep_ids = target_ctx.matched_ep_ids;
    let existing_files = target_ctx.existing_files;
    let file_ep_map = target_ctx.file_ep_map;
    let target_ep_mon = target_ctx.target_ep_mon;
    let runtime_mins = target_ctx.runtime_mins;
    let original_language = target_ctx.original_language;
    let release_year = target_ctx.release_year;
    let community_bad_groups = target_ctx.community_bad_groups;
    let seadex_entry = target_ctx.seadex_entry;
    let seadex_best_bonus = target_ctx.seadex_best_bonus;
    let seadex_preferred_bonus = target_ctx.seadex_preferred_bonus;
    let profile = target_ctx.profile;
    let ruleset = target_ctx.ruleset;
    let propers_repacks_policy = target_ctx.propers_repacks_policy;
    if matched_ep_ids.is_empty() {
        if existing_files.is_empty() {
            return (true, false, None);
        }
        let combined_movie_bytes = if existing_files.len() > 1
            && existing_files.iter().all(|f| f.part_number.is_some())
        {
            let total: u64 = existing_files
                .iter()
                .filter_map(|f| u64::try_from(f.size_bytes).ok().filter(|&b| b > 0))
                .sum();
            (total > 0).then_some(total)
        } else {
            None
        };
        let evals: Vec<ReleaseEvaluation> = existing_files
            .iter()
            .map(|f| {
                score_media_file(
                    f,
                    combined_movie_bytes,
                    runtime_mins,
                    original_language,
                    release_year,
                    community_bad_groups,
                    seadex_entry,
                    seadex_best_bonus,
                    seadex_preferred_bonus,
                    target_ctx.is_mapped_anime,
                    target_ctx.is_daily_series,
                    profile,
                    ruleset,
                )
            })
            .collect();
        if let Some(best_cur) = pick_best_eval(evals.iter()) {
            let decision =
                is_upgrade_with_policy(best_cur, cand_eval, profile, propers_repacks_policy);
            if decision.should_upgrade {
                return (true, true, None);
            }
            return (false, false, Some(decision.reason));
        }
        return (true, false, None);
    }

    let monitored_matched: Vec<i64> = matched_ep_ids
        .iter()
        .map(|e| e.as_i64())
        .filter(|eid| target_ep_mon.get(eid).copied().unwrap_or(true))
        .collect();
    let check_eps: Vec<i64> = if monitored_matched.is_empty() {
        matched_ep_ids.iter().map(|e| e.as_i64()).collect()
    } else {
        monitored_matched
    };

    let matched_set: HashSet<i64> = check_eps.iter().copied().collect();
    let mut file_evals: HashMap<i64, ReleaseEvaluation> = HashMap::new();
    let mut ep_files: HashMap<i64, Vec<i64>> = HashMap::new();
    for f in existing_files {
        if let Some(f_eps) = file_ep_map.get(&f.id) {
            let overlaps = f_eps.iter().any(|eid| matched_set.contains(eid));
            if overlaps {
                let per_ep_size = if f_eps.len() > 1 {
                    normalize_candidate_size_bytes(u64::try_from(f.size_bytes).ok(), f_eps.len())
                } else {
                    None
                };
                let file_runtime = resolve_episodes_runtime_mins(
                    f_eps,
                    target_ctx.ep_runtime_by_id,
                    runtime_mins,
                );
                file_evals.insert(
                    f.id,
                    score_media_file(
                        f,
                        per_ep_size,
                        file_runtime,
                        original_language,
                        release_year,
                        community_bad_groups,
                        seadex_entry,
                        seadex_best_bonus,
                        seadex_preferred_bonus,
                        target_ctx.is_mapped_anime,
                        target_ctx.is_daily_series,
                        profile,
                        ruleset,
                    ),
                );
                for &eid in f_eps {
                    if matched_set.contains(&eid) {
                        ep_files.entry(eid).or_default().push(f.id);
                    }
                }
            }
        }
    }

    let cand_rank = cand_eval.quality_rank.unwrap_or(usize::MAX);
    let mut any_missing = false;
    let mut any_upgraded = false;
    let mut last_reason: Option<String> = None;

    for eid in check_eps {
        let Some(fids) = ep_files.get(&eid) else {
            any_missing = true;
            continue;
        };
        let Some(best_cur) = pick_best_eval(fids.iter().filter_map(|fid| file_evals.get(fid)))
        else {
            any_missing = true;
            continue;
        };
        let decision =
            is_upgrade_with_policy(best_cur, cand_eval, profile, propers_repacks_policy);
        if decision.should_upgrade {
            any_upgraded = true;
            continue;
        }
        let cur_rank = best_cur.quality_rank.unwrap_or(usize::MAX);
        let revision_downgrade = cand_rank == cur_rank
            && cand_eval.custom_format_score == best_cur.custom_format_score
            && propers_repacks_policy == PropersRepacksPolicy::PreferAndUpgrade
            && best_cur
                .parsed
                .revision
                .outranks(&cand_eval.parsed.revision);
        let is_downgrade = cand_rank > cur_rank
            || (cand_rank == cur_rank
                && cand_eval.custom_format_score < best_cur.custom_format_score)
            || revision_downgrade;
        if is_downgrade {
            return (
                false,
                false,
                Some(format!(
                    "Would downgrade existing episode: {}",
                    decision.reason
                )),
            );
        }
        last_reason = Some(decision.reason);
    }

    if any_missing || any_upgraded {
        (true, any_upgraded, None)
    } else {
        (
            false,
            false,
            last_reason.or_else(|| Some("Existing episode files already meet target".to_string())),
        )
    }
}

pub(crate) fn is_candidate_upgrade_over_target(
    cand_eval: &ReleaseEvaluation,
    target_ctx: &UpgradeTargetContext<'_>,
) -> bool {
    evaluate_upgrade_over_target(cand_eval, target_ctx).0
}

pub(in crate::acquisition::search) fn looks_like_tv_release(
    parsed: &ParsedRelease,
    categories: &[i32],
) -> bool {
    if parsed.season.is_some()
        || parsed.episode.is_some()
        || !parsed.episodes.is_empty()
        || parsed.absolute_episode.is_some()
        || parsed.air_date.is_some()
        || parsed.is_batch
    {
        return true;
    }
    if !categories.is_empty() {
        let has_tv = categories.iter().any(|c| (5000..6000).contains(c));
        let has_movie = categories.iter().any(|c| (2000..3000).contains(c));
        if has_tv && !has_movie {
            return true;
        }
    }
    false
}
