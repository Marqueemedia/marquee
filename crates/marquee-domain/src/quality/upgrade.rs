//! Release upgrade decision logic and best-matching Simple profile selection for library scans.
//!
//! Owns `UpgradeDecision`, `ProfileMatchFile`, `normalize_release_stem`, `is_upgrade`, and
//! `select_best_matching_simple_profile`. Does *not* score individual releases (`scorer.rs`) or
//! trigger download grabs (`marquee-core::acquisition`).
//! Invariants: prevents same-release churn via normalized stem guard, honors quality/CF cutoffs, and replaces disallowed/rejected files first.

use std::cmp::Reverse;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{PropersRepacksPolicy, QualityProfileId};
use crate::parser::{ParsedRelease, parse_release_name};

use super::compiled::CompiledRuleset;
use super::scorer::ReleaseEvaluation;
use super::simple::evaluate_simple_rules;
use super::{
    QualityProfile, effective_cutoff_quality_name, effective_cutoff_rank, effective_quality_rank,
    resolve_quality_name,
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct UpgradeDecision {
    pub should_upgrade: bool,
    pub reason: String,
}

/// Normalize a release title or filename to a case-insensitive trimmed stem without container
/// extension or leading directory path so identical releases can never trigger upgrade loops.
pub fn normalize_release_stem(raw: &str) -> String {
    let base = raw
        .trim()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .trim();
    let lower = base.to_ascii_lowercase();
    for ext in [
        ".mkv", ".mp4", ".avi", ".m4v", ".ts", ".m2ts", ".mov", ".wmv", ".webm", ".flv", ".mpg",
        ".mpeg", ".iso",
    ] {
        if let Some(stripped) = lower.strip_suffix(ext) {
            return stripped.trim().to_string();
        }
    }
    lower
}

/// Decide whether `candidate` should upgrade `current` under `profile` using the default
/// [`PropersRepacksPolicy::PreferAndUpgrade`] behavior.
pub fn is_upgrade(
    current: &ReleaseEvaluation,
    candidate: &ReleaseEvaluation,
    profile: &QualityProfile,
) -> UpgradeDecision {
    is_upgrade_with_policy(
        current,
        candidate,
        profile,
        PropersRepacksPolicy::PreferAndUpgrade,
    )
}

/// Decide whether `candidate` should upgrade `current` under `profile` honoring `propers_policy`.
pub fn is_upgrade_with_policy(
    current: &ReleaseEvaluation,
    candidate: &ReleaseEvaluation,
    profile: &QualityProfile,
    propers_policy: PropersRepacksPolicy,
) -> UpgradeDecision {
    if !candidate.accepted {
        return UpgradeDecision {
            should_upgrade: false,
            reason: format!(
                "Candidate rejected: {}",
                candidate.rejection_reasons.join("; ")
            ),
        };
    }

    if !profile.upgrade_allowed {
        return UpgradeDecision {
            should_upgrade: false,
            reason: "Upgrades are disabled for this quality profile".to_string(),
        };
    }

    // If the currently held file is rejected or belongs to a disallowed quality tier
    // (e.g., after a profile change or bad-group rule update), any accepted candidate
    // is an upgrade regardless of raw tier ordering or cutoff checks.
    if !current.accepted || !current.quality_allowed {
        return UpgradeDecision {
            should_upgrade: true,
            reason: format!(
                "Replacing rejected or disallowed current release '{}' with '{}'",
                current.quality, candidate.quality
            ),
        };
    }

    let cutoff_rank = effective_cutoff_rank(&profile.qualities, &profile.cutoff_quality);
    let effective_cutoff_label =
        effective_cutoff_quality_name(&profile.qualities, &profile.cutoff_quality)
            .unwrap_or(&profile.cutoff_quality);

    let cur_rank = current.quality_rank.unwrap_or(usize::MAX);
    let cand_rank = candidate.quality_rank.unwrap_or(usize::MAX);

    // Exact-same-release guard: if the currently held file already matches the candidate's
    // normalized release stem at the same or better quality/revision, never treat it as an
    // upgrade (prevents churn from non-persisted signals or scoring drift).
    let cur_stem = normalize_release_stem(&current.raw_title);
    let cand_stem = normalize_release_stem(&candidate.raw_title);
    let revision_outranks = propers_policy == PropersRepacksPolicy::PreferAndUpgrade
        && candidate.parsed.revision.outranks(&current.parsed.revision);
    if !cur_stem.is_empty()
        && cur_stem == cand_stem
        && cur_rank <= cand_rank
        && !revision_outranks
    {
        return UpgradeDecision {
            should_upgrade: false,
            reason: "Candidate matches existing release already in library".to_string(),
        };
    }

    // Lower rank index = higher quality.
    let current_meets_quality_cutoff = cutoff_rank.is_some_and(|c| cur_rank <= c);

    // 1. Candidate has strictly higher quality tier
    if cand_rank < cur_rank {
        if current_meets_quality_cutoff {
            return UpgradeDecision {
                should_upgrade: false,
                reason: format!(
                    "Current quality '{}' already meets cutoff '{}'",
                    current.quality, effective_cutoff_label
                ),
            };
        }
        return UpgradeDecision {
            should_upgrade: true,
            reason: format!(
                "Higher quality tier: '{}' -> '{}'",
                current.quality, candidate.quality
            ),
        };
    }

    // 2. Same quality tier (or same Quality Group) -> compare Revisions and Custom Format scores
    if cand_rank == cur_rank {
        // Revision upgrade (PROPER / REPACK / REAL / v2) when CF score is equal or better
        if propers_policy == PropersRepacksPolicy::PreferAndUpgrade
            && candidate.parsed.revision.outranks(&current.parsed.revision)
            && candidate.custom_format_score >= current.custom_format_score
        {
            let label = candidate.parsed.revision.label().unwrap_or("PROPER");
            return UpgradeDecision {
                should_upgrade: true,
                reason: format!("Revision upgrade ({label})"),
            };
        }

        let seadex_best_bonus = current
            .matched_formats
            .iter()
            .chain(candidate.matched_formats.iter())
            .find(|m| m.id == "simple:seadex_best" || m.id == "seadex:best")
            .map(|m| m.score);
        let seadex_active = current
            .matched_formats
            .iter()
            .chain(candidate.matched_formats.iter())
            .any(|m| {
                matches!(
                    m.id.as_str(),
                    "simple:seadex_best" | "simple:seadex_alt" | "seadex:best" | "seadex:alt"
                )
            });
        let effective_cf_cutoff = profile
            .effective_cutoff_format_score_with_seadex_bonus(seadex_active, seadex_best_bonus);
        if current.custom_format_score >= effective_cf_cutoff {
            return UpgradeDecision {
                should_upgrade: false,
                reason: format!(
                    "Current CF score ({}) already meets cutoff ({effective_cf_cutoff})",
                    current.custom_format_score
                ),
            };
        }

        let min_inc = profile.effective_min_upgrade_increment();
        let delta = candidate
            .custom_format_score
            .saturating_sub(current.custom_format_score);
        if delta >= min_inc {
            return UpgradeDecision {
                should_upgrade: true,
                reason: format!(
                    "Higher CF score (+{delta}): {} -> {}",
                    current.custom_format_score, candidate.custom_format_score
                ),
            };
        }
        return UpgradeDecision {
            should_upgrade: false,
            reason: format!(
                "CF score delta ({delta}) is below minimum upgrade increment ({min_inc})"
            ),
        };
    }

    UpgradeDecision {
        should_upgrade: false,
        reason: format!(
            "Candidate quality '{}' is lower than current '{}'",
            candidate.quality, current.quality
        ),
    }
}

/// Lightweight file descriptor used to match a scanned target's files to the best Simple profile.
#[derive(Debug, Clone)]
pub struct ProfileMatchFile<'a> {
    pub release_name: &'a str,
    /// Optional probed/stored canonical quality tier (takes precedence over filename-parsed tier).
    pub quality_tier: Option<&'a str>,
    pub size_bytes: Option<u64>,
    pub runtime_mins: Option<i32>,
    pub original_language: Option<&'a str>,
}

/// Select the best-matching **Simple** quality profile for a scanned target's files.
///
/// Only profiles matching `media_type` (or `"any"` as a lower-specificity fallback) with an
/// **enabled** `simple_config` are considered.
/// Candidates must accept at least one file (allowed quality tier, within tier size bounds,
/// and zero Simple rule rejections), and are ranked by:
/// 1. Most accepted files
/// 2. Exact `media_type` match preferred over `"any"` fallback
/// 3. Most files meeting the profile's cutoff
/// 4. Most files sitting directly at the profile's cutoff tier/group
/// 5. Smallest total rank distance from cutoff across accepted files
/// 6. Highest total format / Simple rule score across accepted files
/// 7. Fewest allowed quality tiers (more specific profile preferred over catch-all)
/// 8. Library default preference (`preferred_default_id`)
/// 9. Lowest profile ID (deterministic tie-breaker)
///
/// Returns `preferred_default_id` if no files are provided or no Simple profile accepts any file.
pub fn select_best_matching_simple_profile(
    media_type: &str,
    files: &[ProfileMatchFile<'_>],
    profiles: &[QualityProfile],
    _ruleset: &CompiledRuleset,
    bad_groups: &[String],
    preferred_default_id: Option<QualityProfileId>,
) -> Option<QualityProfileId> {
    if files.is_empty() {
        return preferred_default_id;
    }

    let parsed_files: Vec<(ParsedRelease, String)> = files
        .iter()
        .map(|f| {
            let parsed = parse_release_name(f.release_name);
            let tier = f
                .quality_tier
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| resolve_quality_name(&parsed));
            (parsed, tier)
        })
        .collect();

    type ProfileMatchRank = (
        usize,
        bool,
        usize,
        usize,
        Reverse<usize>,
        Reverse<usize>,
        i64,
        bool,
        Reverse<i64>,
    );
    let mut best: Option<(ProfileMatchRank, QualityProfileId)> = None;

    for profile in profiles {
        let is_exact_media_type = profile.media_type.eq_ignore_ascii_case(media_type);
        let is_any_media_type = profile.media_type.eq_ignore_ascii_case("any");
        if !is_exact_media_type && !is_any_media_type {
            continue;
        }
        let Some(simple_cfg) = profile.simple_config.as_ref().filter(|c| c.enabled) else {
            continue;
        };

        let cutoff_rank = effective_cutoff_rank(&profile.qualities, &profile.cutoff_quality);
        let cutoff_cf = profile.effective_cutoff_format_score_with_seadex(false);

        let mut accepted_count: usize = 0;
        let mut cutoff_met_count: usize = 0;
        let mut exact_cutoff_count: usize = 0;
        let mut total_cutoff_distance: usize = 0;
        let mut total_cf_score: i64 = 0;

        for (file, (parsed, tier)) in files.iter().zip(parsed_files.iter()) {
            let Some(tier_cfg) = profile
                .qualities
                .iter()
                .find(|q| q.name.eq_ignore_ascii_case(tier))
            else {
                continue;
            };
            if !tier_cfg.allowed {
                continue;
            }
            if let (Some(bytes), Some(mins)) = (file.size_bytes, file.runtime_mins)
                && mins > 0
            {
                let mb_per_min = (bytes as f64 / (1024.0 * 1024.0)) / (mins as f64);
                if let Some(min_mb) = tier_cfg.min_mb_per_min
                    && min_mb.is_finite()
                    && mb_per_min < min_mb
                {
                    continue;
                }
                if let Some(max_mb) = tier_cfg.max_mb_per_min
                    && max_mb.is_finite()
                    && max_mb > 0.0
                    && mb_per_min > max_mb
                {
                    continue;
                }
            }
            let Some(file_rank) = effective_quality_rank(&profile.qualities, tier) else {
                continue;
            };

            let (s_score, _s_matched, s_rejections) = evaluate_simple_rules(
                file.release_name,
                parsed,
                simple_cfg,
                bad_groups,
                file.original_language,
                None,
            );
            if !s_rejections.is_empty() {
                continue;
            }

            accepted_count += 1;
            total_cf_score += i64::from(s_score);

            let meets_cutoff = if !profile.upgrade_allowed {
                true
            } else if let Some(cr) = cutoff_rank {
                file_rank <= cr && s_score >= cutoff_cf
            } else {
                false
            };
            if meets_cutoff {
                cutoff_met_count += 1;
            }

            if let Some(cr) = cutoff_rank {
                if file_rank == cr {
                    exact_cutoff_count += 1;
                }
                total_cutoff_distance =
                    total_cutoff_distance.saturating_add(file_rank.abs_diff(cr));
            } else {
                total_cutoff_distance =
                    total_cutoff_distance.saturating_add(usize::from(u16::MAX));
            }
        }

        if accepted_count == 0 {
            continue;
        }

        let allowed_tier_count = profile.qualities.iter().filter(|q| q.allowed).count();
        let is_preferred = preferred_default_id == Some(profile.id);
        let key = (
            accepted_count,
            is_exact_media_type,
            cutoff_met_count,
            exact_cutoff_count,
            Reverse(total_cutoff_distance),
            Reverse(allowed_tier_count),
            total_cf_score,
            is_preferred,
            Reverse(profile.id.as_i64()),
        );

        if best.as_ref().is_none_or(|(best_key, _)| key > *best_key) {
            best = Some((key, profile.id));
        }
    }

    best.map(|(_, id)| id).or(preferred_default_id)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::quality::{ScoreContext, default_all_tiers, score_release_with_context};

    #[test]
    fn exact_same_release_stem_is_never_treated_as_upgrade() {
        let mut profile = QualityProfile {
            id: QualityProfileId::new(501),
            name: "CF Profile".to_string(),
            media_type: "movie".to_string(),
            language: "any".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "Bluray-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 500,
            min_upgrade_increment: 1,
            qualities: default_all_tiers(true),
            format_scores: BTreeMap::from([(crate::CustomFormatId::new(1), 50)]),
            source: "custom".to_string(),
            external_id: None,
            simple_config: None,
        };
        let ruleset = CompiledRuleset::default();
        let mut cur = score_release_with_context(
            "Dune.Part.Two.2024.1080p.BluRay.x264-GRP.mkv",
            &profile,
            &ruleset,
            &ScoreContext::default(),
        );
        let mut cand = score_release_with_context(
            "Dune.Part.Two.2024.1080p.BluRay.x264-GRP",
            &profile,
            &ruleset,
            &ScoreContext::default(),
        );
        // Simulate a transient non-persisted score bump on the identical release
        cur.custom_format_score = 0;
        cand.custom_format_score = 100;
        let dec = is_upgrade(&cur, &cand, &profile);
        assert!(!dec.should_upgrade, "identical stem must not upgrade: {}", dec.reason);

        // Even with a directory prefix on the existing file
        cur.raw_title = "Season 01/Dune.Part.Two.2024.1080p.BluRay.x264-GRP.MKV".to_string();
        assert!(!is_upgrade(&cur, &cand, &profile).should_upgrade);

        // Revision upgrade (REPACK) has a different stem and still upgrades
        let repack = score_release_with_context(
            "Dune.Part.Two.2024.REPACK.1080p.BluRay.x264-GRP",
            &profile,
            &ruleset,
            &ScoreContext::default(),
        );
        profile.cutoff_format_score = 0;
        assert!(is_upgrade(&cur, &repack, &profile).should_upgrade);
        assert!(
            !is_upgrade_with_policy(
                &cur,
                &repack,
                &profile,
                PropersRepacksPolicy::DoNotUpgrade,
            )
            .should_upgrade
        );
        assert!(
            !is_upgrade_with_policy(
                &cur,
                &repack,
                &profile,
                PropersRepacksPolicy::DoNotPrefer,
            )
            .should_upgrade
        );
    }

    #[test]
    fn archival_bd_without_live_seadex_does_not_loop_and_respects_prefer_seadex_false() {
        let mut archival_cfg = crate::quality::SimpleProfileConfig::for_anime_preset("archival_bd").unwrap();
        let archival_prof = QualityProfile {
            id: QualityProfileId::new(502),
            name: "Anime Archival".to_string(),
            media_type: "anime".to_string(),
            language: "any".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "Bluray-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: default_all_tiers(true),
            format_scores: BTreeMap::new(),
            source: "simple".to_string(),
            external_id: None,
            simple_config: Some(archival_cfg.clone()),
        };
        assert_eq!(archival_prof.effective_cutoff_format_score_with_seadex(false), 0);
        assert_eq!(archival_prof.effective_cutoff_format_score_with_seadex(true), 3000);

        let ruleset = CompiledRuleset::default();
        let bd_a = score_release_with_context(
            "[GroupA] Frieren - 01 [1080p BluRay 10bit].mkv",
            &archival_prof,
            &ruleset,
            &ScoreContext::default(),
        );
        let bd_b = score_release_with_context(
            "[GroupB] Frieren - 01 [1080p BluRay 10bit FLAC].mkv",
            &archival_prof,
            &ruleset,
            &ScoreContext::default(),
        );
        assert!(
            !is_upgrade(&bd_a, &bd_b, &archival_prof).should_upgrade,
            "without live SeaDex match, Bluray-1080p should meet cutoff and avoid endless churn"
        );

        // When user explicitly disables prefer_seadex on archival_bd, even seadex_active=true returns 0
        archival_cfg.prefer_seadex = false;
        let archival_no_seadex = QualityProfile {
            simple_config: Some(archival_cfg),
            ..archival_prof
        };
        assert_eq!(archival_no_seadex.effective_cutoff_format_score(), 0);
    }

    #[test]
    fn select_best_matching_simple_profile_supports_any_as_lower_specificity_fallback() {
        let make = |id: i64, media_type: &str, cutoff: &str| QualityProfile {
            id: QualityProfileId::new(id),
            name: format!("P-{id}"),
            media_type: media_type.to_string(),
            language: "any".to_string(),
            upgrade_allowed: true,
            cutoff_quality: cutoff.to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: default_all_tiers(true),
            format_scores: BTreeMap::new(),
            source: "simple".to_string(),
            external_id: None,
            simple_config: Some(crate::quality::SimpleProfileConfig::default()),
        };

        let ruleset = CompiledRuleset::default();
        let files = [ProfileMatchFile {
            release_name: "Movie.2024.1080p.WEB-DL.x264-GRP.mkv",
            quality_tier: Some("WEBDL-1080p"),
            size_bytes: None,
            runtime_mins: None,
            original_language: None,
        }];

        // Fallback to "any" when no exact media_type profile exists
        let any_only = vec![make(10, "any", "WEBDL-1080p")];
        assert_eq!(
            select_best_matching_simple_profile("movie", &files, &any_only, &ruleset, &[], None),
            Some(QualityProfileId::new(10))
        );

        // Exact media_type wins over "any" even if "any" has a lower ID
        let mixed = vec![
            make(10, "any", "WEBDL-1080p"),
            make(20, "movie", "WEBDL-1080p"),
        ];
        assert_eq!(
            select_best_matching_simple_profile("movie", &files, &mixed, &ruleset, &[], None),
            Some(QualityProfileId::new(20))
        );
    }

    #[test]
    fn select_best_matching_simple_profile_prefers_tight_tier_set_over_catch_all() {
        let mut watch_asap_tiers = default_all_tiers(false);
        for t in &mut watch_asap_tiers {
            if matches!(
                t.name.as_str(),
                "WEBDL-1080p"
                    | "WEBRip-1080p"
                    | "Bluray-720p"
                    | "WEBDL-720p"
                    | "WEBRip-720p"
                    | "HDTV-720p"
                    | "SD"
                    | "Telesync"
                    | "CAM"
            ) {
                t.allowed = true;
            }
        }
        let watch_asap = QualityProfile {
            id: QualityProfileId::new(3),
            name: "Watch ASAP (Movies)".to_string(),
            media_type: "movie".to_string(),
            language: "any".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: watch_asap_tiers,
            format_scores: BTreeMap::new(),
            source: "simple".to_string(),
            external_id: None,
            simple_config: crate::quality::SimpleProfileConfig::for_starter_preset("movie_asap"),
        };

        let mut tight_tiers = default_all_tiers(false);
        for t in &mut tight_tiers {
            if matches!(
                t.name.as_str(),
                "WEBDL-1080p" | "WEBRip-1080p" | "WEBDL-720p" | "WEBRip-720p"
            ) {
                t.allowed = true;
            }
        }
        let tight = QualityProfile {
            id: QualityProfileId::new(6),
            name: "Simple 1080p WEB".to_string(),
            media_type: "movie".to_string(),
            language: "any".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: tight_tiers,
            format_scores: BTreeMap::new(),
            source: "simple".to_string(),
            external_id: None,
            simple_config: Some(crate::quality::SimpleProfileConfig::default()),
        };

        let ruleset = CompiledRuleset::default();
        let files = [ProfileMatchFile {
            release_name: "Dune.2021.1080p.WEBRip.DDP5.1.H.264-GRP.mkv",
            quality_tier: Some("WEBRip-1080p"),
            size_bytes: None,
            runtime_mins: None,
            original_language: None,
        }];
        assert_eq!(
            select_best_matching_simple_profile(
                "movie",
                &files,
                &[watch_asap, tight],
                &ruleset,
                &[],
                None,
            ),
            Some(QualityProfileId::new(6))
        );
    }
}
