//! Step-by-step Upgrade Journey timeline builder for Quality Profile simulations.
//!
//! Owns `SimulatedJourneyStep` and `build_upgrade_journey`, projecting ranked simulation verdicts
//! into a plain-English 2–3 step story (*Initial Grab → Upgrade → Final Cutoff Met*).

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::quality::QualityProfile;

use super::SimulatedReleaseVerdict;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ToSchema)]
pub struct SimulatedJourneyStep {
    pub step: usize,
    pub phase_label: String,
    pub release_label: String,
    pub raw_title: String,
    pub quality_label: String,
    pub size_gb: f64,
    pub reason: String,
}

pub(super) fn build_upgrade_journey(
    profile: &QualityProfile,
    releases: &[SimulatedReleaseVerdict],
    is_daily_scenario: bool,
) -> Vec<SimulatedJourneyStep> {
    let accepted: Vec<&SimulatedReleaseVerdict> = releases.iter().filter(|r| r.accepted).collect();
    let Some(best) = accepted.first().copied() else {
        return Vec::new();
    };

    if is_daily_scenario || !profile.upgrade_allowed {
        return vec![
            SimulatedJourneyStep {
                step: 1,
                phase_label: "Initial Grab".to_string(),
                release_label: best.label.clone(),
                raw_title: best.raw_title.clone(),
                quality_label: best.quality_label.clone(),
                size_gb: best.size_gb,
                reason: if is_daily_scenario {
                    "0m quality-wait delay: grabs the first clean Fast HD broadcast/WEB release."
                        .to_string()
                } else {
                    "Upgrades disabled: grabs the best available release once.".to_string()
                },
            },
            SimulatedJourneyStep {
                step: 2,
                phase_label: "Final Cutoff Met".to_string(),
                release_label: best.label.clone(),
                raw_title: best.raw_title.clone(),
                quality_label: best.quality_label.clone(),
                size_gb: best.size_gb,
                reason: "Stops immediately — no re-download churn.".to_string(),
            },
        ];
    }

    let mut steps = Vec::new();
    let earliest = accepted.last().copied().unwrap_or(best);

    if earliest.raw_title != best.raw_title {
        steps.push(SimulatedJourneyStep {
            step: 1,
            phase_label: "Initial Grab".to_string(),
            release_label: earliest.label.clone(),
            raw_title: earliest.raw_title.clone(),
            quality_label: earliest.quality_label.clone(),
            size_gb: earliest.size_gb,
            reason: "Grabs this acceptable release right away if it lands first.".to_string(),
        });
        steps.push(SimulatedJourneyStep {
            step: 2,
            phase_label: "Upgrade".to_string(),
            release_label: best.label.clone(),
            raw_title: best.raw_title.clone(),
            quality_label: best.quality_label.clone(),
            size_gb: best.size_gb,
            reason: format!(
                "Replaces it with your #1 match (score {:+}).",
                best.custom_format_score
            ),
        });
    } else {
        steps.push(SimulatedJourneyStep {
            step: 1,
            phase_label: "Initial Grab".to_string(),
            release_label: best.label.clone(),
            raw_title: best.raw_title.clone(),
            quality_label: best.quality_label.clone(),
            size_gb: best.size_gb,
            reason: "Only this matching tier is allowed — grabs directly.".to_string(),
        });
    }

    let tiebreak_only = profile
        .simple_config
        .as_ref()
        .is_some_and(|c| c.enabled && c.preference_upgrade_mode.eq_ignore_ascii_case("tiebreak_only"));
    steps.push(SimulatedJourneyStep {
        step: steps.len() + 1,
        phase_label: "Final Cutoff Met".to_string(),
        release_label: best.label.clone(),
        raw_title: best.raw_title.clone(),
        quality_label: best.quality_label.clone(),
        size_gb: best.size_gb,
        reason: if tiebreak_only {
            "Stops once target quality is met (PROPER/REPACK fixes only).".to_string()
        } else {
            "Stops once target quality & major feature preferences are satisfied.".to_string()
        },
    });

    steps
}
