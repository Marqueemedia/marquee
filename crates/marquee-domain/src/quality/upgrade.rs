use std::cmp::Reverse;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::QualityProfileId;
use crate::parser::{ParsedRelease, parse_release_name};

use super::compiled::CompiledRuleset;
use super::scorer::ReleaseEvaluation;
use super::simple::evaluate_simple_rules;
use super::{QualityProfile, effective_quality_rank, resolve_quality_name};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct UpgradeDecision {
    pub should_upgrade: bool,
    pub reason: String,
}

/// Decide whether `candidate` should upgrade `current` under `profile`.
pub fn is_upgrade(
    current: &ReleaseEvaluation,
    candidate: &ReleaseEvaluation,
    profile: &QualityProfile,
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

    let cutoff_rank = effective_quality_rank(&profile.qualities, &profile.cutoff_quality);

    let cur_rank = current.quality_rank.unwrap_or(usize::MAX);
    let cand_rank = candidate.quality_rank.unwrap_or(usize::MAX);

    // Lower rank index = higher quality.
    let current_meets_quality_cutoff = cutoff_rank.is_some_and(|c| cur_rank <= c);

    // 1. Candidate has strictly higher quality tier
    if cand_rank < cur_rank {
        if current_meets_quality_cutoff {
            return UpgradeDecision {
                should_upgrade: false,
                reason: format!(
                    "Current quality '{}' already meets cutoff '{}'",
                    current.quality, profile.cutoff_quality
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
        if candidate.parsed.revision.outranks(&current.parsed.revision)
            && candidate.custom_format_score >= current.custom_format_score
        {
            let label = candidate.parsed.revision.label().unwrap_or("PROPER");
            return UpgradeDecision {
                should_upgrade: true,
                reason: format!("Revision upgrade ({label})"),
            };
        }

        let effective_cf_cutoff = profile.effective_cutoff_format_score();
        if current.custom_format_score >= effective_cf_cutoff {
            return UpgradeDecision {
                should_upgrade: false,
                reason: format!(
                    "Current CF score ({}) already meets cutoff ({effective_cf_cutoff})",
                    current.custom_format_score
                ),
            };
        }

        let min_inc = profile.min_upgrade_increment.max(1);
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
/// Only profiles matching `media_type` with an **enabled** `simple_config` are considered.
/// Candidates must accept at least one file (allowed quality tier, within tier size bounds,
/// and zero Simple rule rejections), and are ranked by:
/// 1. Most accepted files
/// 2. Most files meeting the profile's cutoff
/// 3. Most files sitting directly at the profile's cutoff tier/group
/// 4. Smallest total rank distance from cutoff across accepted files
/// 5. Highest total format / Simple rule score across accepted files
/// 6. Fewest allowed quality tiers (more specific profile preferred over catch-all)
/// 7. Library default preference (`preferred_default_id`)
/// 8. Lowest profile ID (deterministic tie-breaker)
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
        usize,
        usize,
        Reverse<usize>,
        i64,
        Reverse<usize>,
        bool,
        Reverse<i64>,
    );
    let mut best: Option<(ProfileMatchRank, QualityProfileId)> = None;

    for profile in profiles {
        if !profile.media_type.eq_ignore_ascii_case(media_type) {
            continue;
        }
        let Some(simple_cfg) = profile.simple_config.as_ref().filter(|c| c.enabled) else {
            continue;
        };

        let cutoff_rank = effective_quality_rank(&profile.qualities, &profile.cutoff_quality);
        let cutoff_cf = profile.effective_cutoff_format_score();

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
            cutoff_met_count,
            exact_cutoff_count,
            Reverse(total_cutoff_distance),
            total_cf_score,
            Reverse(allowed_tier_count),
            is_preferred,
            Reverse(profile.id.as_i64()),
        );

        if best.as_ref().is_none_or(|(best_key, _)| key > *best_key) {
            best = Some((key, profile.id));
        }
    }

    best.map(|(_, id)| id).or(preferred_default_id)
}
