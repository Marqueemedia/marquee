//! Episode matching, per-episode size normalization, and symmetric on-disk upgrade evaluation.
//!
//! Owns `match_release_to_item_episodes`, `score_media_file`, `UpgradeTargetContext`,
//! `evaluate_upgrade_over_target`, `is_candidate_upgrade_over_target`, and `looks_like_tv_release`.
//! Does *not* own catalog title/external-ID indexing (`matching::catalog_index`).
//! Invariants: strips transient `indexer_flags` during upgrade comparison, sums multi-part movie
//! sizes, and guards against proper/repack downgrades under `PreferAndUpgrade`.

use std::collections::{BTreeSet, HashMap, HashSet};

use marquee_db::entities::{episodes, media_files};
use marquee_domain::parser::{ParsedRelease, parse_release_name};
use marquee_domain::quality::{
    QualityProfile, ReleaseEvaluation, ScoreContext, is_upgrade_with_policy,
    score_release_with_context,
};
use marquee_domain::{EpisodeId, PropersRepacksPolicy};
use marquee_integrations::quality_sync::{SeaDexEntry, match_release_to_seadex};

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
            // Strict scene-first precedence: if ANY episode matches via
            // (scene_season_number, scene_episode_number), use ONLY scene matches
            // so offset shows never double-match canonical & scene episodes.
            let mut scene_matched = BTreeSet::new();
            for &ep_num in &ep_nums {
                for ep in item_episodes {
                    if ep.scene_season_number == Some(s) && ep.scene_episode_number == Some(ep_num)
                    {
                        scene_matched.insert(ep.id);
                    }
                }
            }
            if !scene_matched.is_empty() {
                matched = scene_matched;
            } else {
                for &ep_num in &ep_nums {
                    for ep in item_episodes {
                        if ep.season_number == s && ep.episode_number == ep_num {
                            matched.insert(ep.id);
                        }
                    }
                }
            }
        } else if parsed.is_batch {
            // Strict scene-first precedence for season packs
            let mut scene_matched = BTreeSet::new();
            for ep in item_episodes {
                if ep.scene_season_number == Some(s) {
                    scene_matched.insert(ep.id);
                }
            }
            if !scene_matched.is_empty() {
                matched = scene_matched;
            } else {
                for ep in item_episodes {
                    if ep.season_number == s {
                        matched.insert(ep.id);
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
        let abs_end = parsed
            .absolute_episode_end
            .filter(|&end| end >= abs_start && end - abs_start <= 50)
            .unwrap_or(abs_start);
        if abs_end > abs_start || parsed.is_batch {
            is_season_pack = true;
        }
        let mut scene_matched = BTreeSet::new();
        for abs_num in abs_start..=abs_end {
            for ep in item_episodes {
                if ep.scene_absolute_number == Some(abs_num) {
                    scene_matched.insert(ep.id);
                }
            }
        }
        if !scene_matched.is_empty() {
            matched = scene_matched;
        } else {
            for abs_num in abs_start..=abs_end {
                for ep in item_episodes {
                    if ep.absolute_number == Some(abs_num) {
                        matched.insert(ep.id);
                    }
                }
            }
        }
    }

    (matched.into_iter().map(EpisodeId::new).collect(), is_season_pack)
}

/// Normalize a candidate release's total byte size to a per-episode byte size when the release
/// covers multiple episodes (e.g., a season pack or multi-episode release), so MB/min and
/// `SizeSpecification` rules compare apples-to-apples with single-episode `media_files`.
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

/// Score a candidate release for upgrade comparison against on-disk `media_files` without
/// non-persisted `indexer_flags` (e.g. `G_Freeleech`, `Internal`) so transient indexer flags
/// cannot trigger infinite upgrade loops while still contributing to acceptance and ranking.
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
    profile: &QualityProfile,
    ruleset: &marquee_domain::quality::CompiledRuleset,
) -> ReleaseEvaluation {
    let name = f
        .original_filename
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&f.relative_path);
    let seadex_match = seadex_entry.and_then(|entry| {
        let parsed = parse_release_name(name);
        match_release_to_seadex(entry, None, &parsed)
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
    };
    score_release_with_context(name, profile, ruleset, &ctx)
}

fn pick_best_eval<'a>(evals: impl Iterator<Item = &'a ReleaseEvaluation>) -> Option<&'a ReleaseEvaluation> {
    let mut best: Option<&ReleaseEvaluation> = None;
    for eval in evals {
        let better = match best {
            None => true,
            Some(prev) => {
                let r_new = eval.quality_rank.unwrap_or(usize::MAX);
                let r_old = prev.quality_rank.unwrap_or(usize::MAX);
                r_new < r_old || (r_new == r_old && eval.custom_format_score > prev.custom_format_score)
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
    pub original_language: Option<&'a str>,
    pub release_year: Option<i32>,
    pub community_bad_groups: &'a [String],
    pub seadex_entry: Option<&'a SeaDexEntry>,
    pub seadex_best_bonus: Option<i32>,
    pub seadex_preferred_bonus: Option<i32>,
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
        // Multi-part movie splits (CD1/CD2) share the total movie runtime/size budget.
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
                file_evals.insert(
                    f.id,
                    score_media_file(
                        f,
                        None,
                        runtime_mins,
                        original_language,
                        release_year,
                        community_bad_groups,
                        seadex_entry,
                        seadex_best_bonus,
                        seadex_preferred_bonus,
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
        let Some(best_cur) = pick_best_eval(fids.iter().filter_map(|fid| file_evals.get(fid))) else {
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
            && best_cur.parsed.revision.outranks(&cand_eval.parsed.revision);
        let is_downgrade = cand_rank > cur_rank
            || (cand_rank == cur_rank
                && cand_eval.custom_format_score < best_cur.custom_format_score)
            || revision_downgrade;
        if is_downgrade {
            return (
                false,
                false,
                Some(format!("Would downgrade existing episode: {}", decision.reason)),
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

pub(in crate::acquisition::search) fn looks_like_tv_release(parsed: &ParsedRelease, categories: &[i32]) -> bool {
    if parsed.season.is_some()
        || parsed.episode.is_some()
        || !parsed.episodes.is_empty()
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


#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashMap};

    use chrono::Utc;
    use marquee_db::entities::media_files;
    use marquee_domain::quality::{
        CompiledRuleset, CustomFormat, FormatCondition, QualityProfile, ScoreContext,
        SimpleProfileConfig, default_all_tiers, score_release_with_context,
    };
    use marquee_domain::{CustomFormatId, QualityProfileId};

    use super::{
        UpgradeTargetContext, candidate_eval_for_upgrade, evaluate_upgrade_over_target,
        normalize_candidate_size_bytes,
    };

    fn make_media_file(id: i64, original_filename: &str, size_bytes: i64) -> media_files::Model {
        let now = Utc::now().fixed_offset();
        media_files::Model {
            id,
            version_target_id: 1,
            relative_path: original_filename.to_string(),
            size_bytes,
            part_number: None,
            resolution: Some("1080p".to_string()),
            video_codec: Some("x264".to_string()),
            hdr_format: None,
            audio_codec: None,
            audio_channels: None,
            audio_languages: None,
            subtitle_languages: None,
            release_group: None,
            quality_source: Some("WEB-DL".to_string()),
            quality_tier: Some("WEBDL-1080p".to_string()),
            custom_format_score: Some(0),
            edition: None,
            original_filename: Some(original_filename.to_string()),
            indexer_flags_json: None,
            revision: None,
            media_info_json: None,
            discovered_at: now,
        }
    }

    #[test]
    fn season_pack_size_is_normalized_per_episode() {
        assert_eq!(normalize_candidate_size_bytes(Some(12_000_000_000), 12), Some(1_000_000_000));
        assert_eq!(normalize_candidate_size_bytes(Some(2_000_000_000), 1), Some(2_000_000_000));
        assert_eq!(normalize_candidate_size_bytes(Some(2_000_000_000), 0), Some(2_000_000_000));
        assert_eq!(normalize_candidate_size_bytes(Some(0), 10), None);
        assert_eq!(normalize_candidate_size_bytes(None, 10), None);
    }

    #[test]
    fn indexer_flag_points_do_not_cause_infinite_upgrade_loop_against_on_disk_file() {
        let fl_cf = CustomFormat {
            id: CustomFormatId::new(11),
            name: "Freeleech".to_string(),
            description: None,
            category: "other".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "Freeleech Flag".to_string(),
                condition_type: "indexer_flag".to_string(),
                pattern: "G_Freeleech".to_string(),
                negate: false,
                required: true,
            }],
            source: "trash".to_string(),
            external_id: None,
        };
        let profile = QualityProfile {
            id: QualityProfileId::new(1),
            name: "CF Freeleech".to_string(),
            media_type: "movie".to_string(),
            language: "any".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 100,
            min_upgrade_increment: 1,
            qualities: default_all_tiers(true),
            format_scores: BTreeMap::from([(CustomFormatId::new(11), 50)]),
            source: "custom".to_string(),
            external_id: None,
            simple_config: None,
        };
        let ruleset = CompiledRuleset::from_custom_formats(&[fl_cf]);
        let flags = vec!["G_Freeleech".to_string()];

        let title = "Dune.Part.Two.2024.1080p.WEB-DL.x264-GRP";
        let full_eval = score_release_with_context(
            title,
            &profile,
            &ruleset,
            &ScoreContext {
                indexer_flags: &flags,
                ..Default::default()
            },
        );
        // Full score keeps +50 for ranking/tie-breaking
        assert_eq!(full_eval.custom_format_score, 50);

        // Upgrade eval strips non-persisted indexer flags
        let upgrade_eval = candidate_eval_for_upgrade(
            title,
            &full_eval,
            &flags,
            None,
            Some(120),
            Some("en"),
            Some(2024),
            &[],
            None,
            None,
            None,
            &profile,
            &ruleset,
        );
        assert_eq!(upgrade_eval.custom_format_score, 0);

        let on_disk = make_media_file(1, "Dune.Part.Two.2024.1080p.WEB-DL.x264-OTHER.mkv", 4_000_000_000);
        let (ok, is_upg, _reason) = evaluate_upgrade_over_target(
            &upgrade_eval,
            &UpgradeTargetContext {
                matched_ep_ids: &[],
                existing_files: &[on_disk],
                file_ep_map: &HashMap::new(),
                target_ep_mon: &HashMap::new(),
                runtime_mins: Some(120),
                original_language: Some("en"),
                release_year: Some(2024),
                community_bad_groups: &[],
                seadex_entry: None,
                seadex_best_bonus: None,
                seadex_preferred_bonus: None,
                profile: &profile,
                ruleset: &ruleset,
                propers_repacks_policy: marquee_domain::PropersRepacksPolicy::PreferAndUpgrade,
            },
        );
        assert!(!ok && !is_upg, "Freeleech flag alone must not trigger upgrade loop");
    }

    #[test]
    fn bad_group_existing_file_is_upgraded_symmetrically_in_simple_mode() {
        let profile = QualityProfile {
            id: QualityProfileId::new(2),
            name: "Simple 1080p".to_string(),
            media_type: "movie".to_string(),
            language: "any".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: default_all_tiers(true),
            format_scores: BTreeMap::new(),
            source: "simple".to_string(),
            external_id: None,
            simple_config: Some(SimpleProfileConfig::default()),
        };
        let ruleset = CompiledRuleset::default();
        let bad_groups = vec!["YTS".to_string()];

        let cand = score_release_with_context(
            "Movie.2024.1080p.WEB-DL.x264-NTb",
            &profile,
            &ruleset,
            &ScoreContext {
                community_bad_groups: &bad_groups,
                ..Default::default()
            },
        );
        assert!(cand.accepted);

        let existing_yts = make_media_file(1, "Movie.2024.1080p.WEB-DL.x264-YTS.mkv", 2_000_000_000);
        let (ok, is_upg, _) = evaluate_upgrade_over_target(
            &cand,
            &UpgradeTargetContext {
                matched_ep_ids: &[],
                existing_files: &[existing_yts],
                file_ep_map: &HashMap::new(),
                target_ep_mon: &HashMap::new(),
                runtime_mins: Some(120),
                original_language: Some("en"),
                release_year: Some(2024),
                community_bad_groups: &bad_groups,
                seadex_entry: None,
                seadex_best_bonus: None,
                seadex_preferred_bonus: None,
                profile: &profile,
                ruleset: &ruleset,
                propers_repacks_policy: marquee_domain::PropersRepacksPolicy::PreferAndUpgrade,
            },
        );
        assert!(
            ok && is_upg,
            "existing bad-group YTS file must be rejected symmetrically so good NTb release upgrades it"
        );
    }

    #[test]
    fn seadex_best_on_disk_does_not_loop_and_year_cf_and_proper_downgrade_are_symmetric() {
        use marquee_domain::quality::SeaDexMatch;
        use marquee_integrations::quality_sync::SeaDexRelease;

        // 1. SeaDex Best symmetry: on-disk release from Best group must NOT trigger upgrade loop.
        let profile = QualityProfile {
            id: QualityProfileId::new(3),
            name: "Anime Best".to_string(),
            media_type: "anime".to_string(),
            language: "any".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "Bluray-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 2000,
            min_upgrade_increment: 1,
            qualities: default_all_tiers(true),
            format_scores: BTreeMap::new(),
            source: "custom".to_string(),
            external_id: None,
            simple_config: None,
        };
        let ruleset = CompiledRuleset::default();
        let seadex_entry = marquee_integrations::quality_sync::SeaDexEntry {
            anilist_id: 12345,
            notes: None,
            releases: vec![SeaDexRelease {
                id: "sd-1".to_string(),
                release_group: "SubsPlease".to_string(),
                info_hash: None,
                url: None,
                is_best: true,
                dual_audio: false,
                tracker: None,
            }],
        };
        let sd_match = SeaDexMatch {
            is_best: true,
            dual_audio: false,
            release_group: Some("SubsPlease".to_string()),
            matched_by: "group".to_string(),
            notes: None,
        };
        let cand = score_release_with_context(
            "[SubsPlease] Show - 01 (1080p) [WEB].mkv",
            &profile,
            &ruleset,
            &ScoreContext {
                seadex_match: Some(&sd_match),
                seadex_best_bonus: Some(1000),
                seadex_preferred_bonus: Some(500),
                release_year: Some(2024),
                ..Default::default()
            },
        );
        let on_disk = make_media_file(1, "[SubsPlease] Show - 01 (1080p) [WEB].mkv", 1_000_000_000);
        let ep_map = HashMap::from([(1i64, vec![10i64])]);
        let (ok, is_upg, _) = evaluate_upgrade_over_target(
            &cand,
            &UpgradeTargetContext {
                matched_ep_ids: &[marquee_domain::EpisodeId::new(10)],
                existing_files: &[on_disk],
                file_ep_map: &ep_map,
                target_ep_mon: &HashMap::new(),
                runtime_mins: Some(24),
                original_language: Some("ja"),
                release_year: Some(2024),
                community_bad_groups: &[],
                seadex_entry: Some(&seadex_entry),
                seadex_best_bonus: Some(1000),
                seadex_preferred_bonus: Some(500),
                profile: &profile,
                ruleset: &ruleset,
                propers_repacks_policy: marquee_domain::PropersRepacksPolicy::PreferAndUpgrade,
            },
        );
        assert!(!ok && !is_upg, "matching SeaDex Best file on disk must not loop");

        // 2. Non-Proper season pack cannot downgrade an existing Proper episode under PreferAndUpgrade.
        let proper_disk = make_media_file(2, "Show.S01E01.PROPER.1080p.WEB-DL.x264-GRP.mkv", 2_000_000_000);
        let non_proper_cand = score_release_with_context(
            "Show.S01.1080p.WEB-DL.x264-GRP",
            &profile,
            &ruleset,
            &ScoreContext {
                release_year: Some(2024),
                ..Default::default()
            },
        );
        let ep_map_proper = HashMap::from([(2i64, vec![20i64])]);
        let (ok_downgrade, _, reason) = evaluate_upgrade_over_target(
            &non_proper_cand,
            &UpgradeTargetContext {
                matched_ep_ids: &[
                    marquee_domain::EpisodeId::new(20),
                    marquee_domain::EpisodeId::new(21),
                ],
                existing_files: &[proper_disk],
                file_ep_map: &ep_map_proper,
                target_ep_mon: &HashMap::new(),
                runtime_mins: Some(45),
                original_language: Some("en"),
                release_year: Some(2024),
                community_bad_groups: &[],
                seadex_entry: None,
                seadex_best_bonus: None,
                seadex_preferred_bonus: None,
                profile: &profile,
                ruleset: &ruleset,
                propers_repacks_policy: marquee_domain::PropersRepacksPolicy::PreferAndUpgrade,
            },
        );
        assert!(
            !ok_downgrade && reason.as_deref().is_some_and(|r| r.contains("downgrade")),
            "expected downgrade rejection for non-Proper over Proper, got ok={ok_downgrade}, reason={reason:?}"
        );
    }

    fn make_episode(
        id: i64,
        season: i32,
        episode: i32,
        abs: Option<i32>,
        scene_s: Option<i32>,
        scene_e: Option<i32>,
        scene_abs: Option<i32>,
    ) -> marquee_db::entities::episodes::Model {
        marquee_db::entities::episodes::Model {
            id,
            media_item_id: 1,
            season_id: season as i64,
            season_number: season,
            episode_number: episode,
            absolute_number: abs,
            scene_season_number: scene_s,
            scene_episode_number: scene_e,
            scene_absolute_number: scene_abs,
            title: None,
            overview: None,
            air_date: None,
            air_timestamp: None,
            runtime_mins: None,
        }
    }

    #[test]
    fn scene_episode_matching_uses_strict_scene_first_precedence() {
        use super::match_release_to_item_episodes;
        use marquee_domain::EpisodeId;
        use marquee_domain::parser::parse_release_name;

        // Offset show: canonical S01E13 has scene S02E01, while canonical S02E01 also exists
        let eps = vec![
            make_episode(101, 1, 13, Some(13), Some(2), Some(1), Some(14)),
            make_episode(201, 2, 1, Some(14), Some(3), Some(1), Some(26)),
        ];

        // 1. Single episode S02E01 -> MUST match ONLY scene S02E01 (id=101), NOT canonical S02E01 (id=201)
        let parsed = parse_release_name("Offset.Show.S02E01.1080p.WEB-DL.mkv");
        let (matched, is_pack) = match_release_to_item_episodes("series", &parsed, &eps);
        assert_eq!(matched, vec![EpisodeId::new(101)]);
        assert!(!is_pack);

        // 2. Season pack S02 -> MUST match ONLY scene season 2 (id=101), NOT canonical season 2 (id=201)
        let parsed_pack = parse_release_name("Offset.Show.S02.Complete.1080p.WEB-DL");
        let (matched_pack, is_pack) = match_release_to_item_episodes("series", &parsed_pack, &eps);
        assert_eq!(matched_pack, vec![EpisodeId::new(101)]);
        assert!(is_pack);

        // 3. Absolute #14 -> MUST match ONLY scene_absolute=14 (id=101), NOT canonical absolute=14 (id=201)
        let parsed_abs = parse_release_name("[SubsPlease] Offset Show - 14 (1080p).mkv");
        let (matched_abs, _) = match_release_to_item_episodes("anime", &parsed_abs, &eps);
        assert_eq!(matched_abs, vec![EpisodeId::new(101)]);

        // 4. Fallback to canonical when no scene match exists (S01E13 has no scene S01E13)
        let parsed_canon = parse_release_name("Offset.Show.S01E13.1080p.WEB-DL.mkv");
        let (matched_canon, _) = match_release_to_item_episodes("series", &parsed_canon, &eps);
        assert_eq!(matched_canon, vec![EpisodeId::new(101)]);
    }

}
