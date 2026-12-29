//! Shared release-vs-target evaluation pipeline for `target_search`, `rss_sync`, and `push`.
//!
//! Owns `TargetReleaseEvalInput`, `TargetReleaseEvalOutput`, and `evaluate_release_for_target`
//! (scoring, blocklist, seeder/freeleech gates, delay-profile protocol enablement, release
//! profiles, target language/edition enforcement, SeaDex matching, and symmetric upgrade checks).
//! Does *not* own indexer querying (`target_search`), feed polling (`rss_sync`), or grabs (`grab/`).
//! Invariants: pure deterministic evaluation with zero DB or HTTP I/O; strips transient indexer
//! flags during upgrade comparison while scoring `release_year` and SeaDex symmetrically.

use std::collections::HashMap;

use marquee_db::entities::{media_files, media_items, version_targets};
use marquee_domain::parser::{
    ParsedRelease, release_matches_target_edition, release_matches_target_language,
};
use marquee_domain::quality::release_profiles::evaluate_release_profiles_for_media_type;
use marquee_domain::quality::{
    CompiledRuleset, QualityProfile, ReleaseEvaluation, ScoreContext,
    effective_profile_for_target_language, resolve_quality_name, score_release_with_context,
};
use marquee_domain::{
    DownloadProtocol, EpisodeId, FreeleechMode, IndexerId, MediaType, PropersRepacksPolicy, TagId,
};
use marquee_integrations::quality_sync::{SeaDexEntry, match_release_to_seadex};

use crate::quality::DelayProfileView;

use super::matching::{
    UpgradeTargetContext, candidate_eval_for_upgrade, evaluate_upgrade_over_target,
    normalize_candidate_size_bytes, resolve_episodes_runtime_mins,
};

pub(super) struct TargetReleaseEvalInput<'a> {
    pub(super) release_title: &'a str,
    pub(super) parsed: &'a ParsedRelease,
    pub(super) protocol: DownloadProtocol,
    pub(super) size_bytes: Option<u64>,
    pub(super) seeders: Option<i32>,
    pub(super) info_hash: Option<&'a str>,
    pub(super) is_freeleech: bool,
    pub(super) flags: &'a [String],
    pub(super) indexer_id: Option<IndexerId>,
    pub(super) indexer_min_seeders: i32,
    pub(super) indexer_freeleech_mode: FreeleechMode,
    pub(super) is_blocklisted: bool,
    pub(super) item: &'a media_items::Model,
    pub(super) target: &'a version_targets::Model,
    pub(super) tag_ids: &'a [TagId],
    pub(super) target_media_type: Option<MediaType>,
    pub(super) matched_ep_ids: &'a [EpisodeId],
    pub(super) ep_runtime_by_id: &'a HashMap<i64, i32>,
    pub(super) existing_files: &'a [media_files::Model],
    pub(super) file_ep_map: &'a HashMap<i64, Vec<i64>>,
    pub(super) target_ep_mon: &'a HashMap<i64, bool>,
    pub(super) profile: Option<&'a QualityProfile>,
    pub(super) ruleset: &'a CompiledRuleset,
    pub(super) delay_profile: Option<&'a DelayProfileView>,
    pub(super) bad_groups: &'a [String],
    pub(super) seadex_entry: Option<&'a SeaDexEntry>,
    pub(super) seadex_best_bonus: Option<i32>,
    pub(super) seadex_preferred_bonus: Option<i32>,
    pub(super) is_mapped_anime: bool,
    pub(super) is_daily_series: bool,
    pub(super) propers_repacks_policy: PropersRepacksPolicy,
    pub(super) require_profile: bool,
}

pub(super) struct TargetReleaseEvalOutput {
    pub(super) eval: ReleaseEvaluation,
    pub(super) rejections: Vec<String>,
    pub(super) is_upgrade: bool,
}

pub(super) fn evaluate_release_for_target(
    input: &TargetReleaseEvalInput<'_>,
) -> TargetReleaseEvalOutput {
    let normalized_size =
        normalize_candidate_size_bytes(input.size_bytes, input.matched_ep_ids.len());
    let effective_runtime = if input.item.media_type == "movie" || input.matched_ep_ids.is_empty() {
        input.item.runtime_mins
    } else {
        let matched_raw: Vec<i64> = input.matched_ep_ids.iter().map(|e| e.as_i64()).collect();
        resolve_episodes_runtime_mins(
            &matched_raw,
            input.ep_runtime_by_id,
            input.item.runtime_mins,
        )
    };
    let seadex_match = input
        .seadex_entry
        .and_then(|entry| match_release_to_seadex(entry, input.info_hash, input.parsed));

    let effective_profile = input.profile.map(|prof| {
        effective_profile_for_target_language(prof, input.target.preferred_language.as_deref())
    });
    let is_anime_content = input.is_mapped_anime
        || input.item.media_type == MediaType::Anime.as_str()
        || input.target_media_type == Some(MediaType::Anime)
        || input.seadex_entry.is_some()
        || effective_profile.as_deref().is_some_and(|p| {
            p.media_type.eq_ignore_ascii_case("anime")
                || p.simple_config.as_ref().is_some_and(|c| {
                    matches!(
                        c.archetype.trim().to_ascii_lowercase().as_str(),
                        "anime_series" | "anime_movie"
                    )
                })
        });
    let is_daily_series = input.is_daily_series
        || effective_profile.as_deref().is_some_and(|p| {
            p.simple_config
                .as_ref()
                .is_some_and(|c| c.enabled && c.archetype.eq_ignore_ascii_case("tv_daily"))
        });

    let (eval, mut rejections) = if let Some(ref eff_prof) = effective_profile {
        let score_ctx = ScoreContext {
            size_bytes: normalized_size,
            runtime_mins: effective_runtime,
            indexer_flags: input.flags,
            original_language: input.item.original_language.as_deref(),
            release_year: input.item.year,
            community_bad_groups: input.bad_groups,
            seadex_match: seadex_match.as_ref(),
            seadex_best_bonus: input.seadex_best_bonus,
            seadex_preferred_bonus: input.seadex_preferred_bonus,
            skip_unscored_cfs: true,
            quality_tier_override: None,
            is_anime_content,
            is_daily_series,
            languages_explicit: false,
        };
        let mut e =
            score_release_with_context(input.release_title, eff_prof.as_ref(), input.ruleset, &score_ctx);
        let r = std::mem::take(&mut e.rejection_reasons);
        (e, r)
    } else {
        let quality = resolve_quality_name(input.parsed);
        let mut r = Vec::new();
        if input.require_profile {
            r.push("Target has no quality profile assigned".to_string());
        }
        (
            ReleaseEvaluation {
                raw_title: input.release_title.to_string(),
                parsed: input.parsed.clone(),
                quality,
                quality_rank: None,
                quality_allowed: !input.require_profile,
                matched_formats: Vec::new(),
                custom_format_score: 0,
                accepted: !input.require_profile,
                rejection_reasons: Vec::new(),
                preferred_size_delta_tenths: None,
            },
            r,
        )
    };

    if input.is_blocklisted {
        rejections.push("Release is on the download blocklist".to_string());
    }
    if input.protocol == DownloadProtocol::Torrent
        && input.indexer_min_seeders > 0
        && input.seeders.unwrap_or(0) < input.indexer_min_seeders
    {
        rejections.push(format!(
            "Insufficient seeders ({} < minimum {})",
            input.seeders.unwrap_or(0),
            input.indexer_min_seeders
        ));
    }
    if input.indexer_freeleech_mode == FreeleechMode::Only && !input.is_freeleech {
        rejections.push("Indexer requires freeleech releases only".to_string());
    }

    if let Some(dp) = input.delay_profile
        && ((input.protocol == DownloadProtocol::Usenet && !dp.enable_usenet)
            || (input.protocol == DownloadProtocol::Torrent && !dp.enable_torrent))
    {
        rejections.push(format!(
            "Delay profile '{}' disables {} downloads",
            dp.name, input.protocol
        ));
    }

    rejections.extend(evaluate_release_profiles_for_media_type(
        input.release_title,
        input.indexer_id,
        input.tag_ids,
        input.target_media_type,
        input.ruleset,
    ));

    if let Some(req_lang) = input
        .target
        .preferred_language
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && !release_matches_target_language(input.release_title, &eval.parsed, req_lang)
    {
        rejections.push(format!("Target requires language '{req_lang}'"));
    }
    if let Some(req_ed) = input
        .target
        .edition
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && !release_matches_target_edition(input.release_title, &eval.parsed, req_ed)
    {
        rejections.push(format!("Target requires edition '{req_ed}'"));
    }

    let mut is_upgrade = false;
    if let Some(ref eff_prof) = effective_profile
        && (input.item.media_type == "movie" || !input.matched_ep_ids.is_empty())
    {
        let upgrade_eval = candidate_eval_for_upgrade(
            input.release_title,
            &eval,
            input.flags,
            normalized_size,
            effective_runtime,
            input.item.original_language.as_deref(),
            input.item.year,
            input.bad_groups,
            seadex_match.as_ref(),
            input.seadex_best_bonus,
            input.seadex_preferred_bonus,
            is_anime_content,
            is_daily_series,
            eff_prof.as_ref(),
            input.ruleset,
        );
        let (upgrade_ok, upg, upgrade_reason) = evaluate_upgrade_over_target(
            &upgrade_eval,
            &UpgradeTargetContext {
                matched_ep_ids: input.matched_ep_ids,
                existing_files: input.existing_files,
                file_ep_map: input.file_ep_map,
                target_ep_mon: input.target_ep_mon,
                runtime_mins: input.item.runtime_mins,
                ep_runtime_by_id: input.ep_runtime_by_id,
                original_language: input.item.original_language.as_deref(),
                release_year: input.item.year,
                community_bad_groups: input.bad_groups,
                seadex_entry: input.seadex_entry,
                seadex_best_bonus: input.seadex_best_bonus,
                seadex_preferred_bonus: input.seadex_preferred_bonus,
                is_mapped_anime: is_anime_content,
                is_daily_series,
                profile: eff_prof.as_ref(),
                ruleset: input.ruleset,
                propers_repacks_policy: input.propers_repacks_policy,
            },
        );
        is_upgrade = upg;
        if !upgrade_ok && let Some(reason) = upgrade_reason {
            rejections.push(reason);
        }
    }

    TargetReleaseEvalOutput {
        eval,
        rejections,
        is_upgrade,
    }
}
