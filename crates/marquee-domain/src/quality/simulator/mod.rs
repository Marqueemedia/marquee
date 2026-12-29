//! Pure quality-profile live simulator coordinator scoring scenario sample packs and upgrade journeys.
//!
//! Owns `SimulatedReleaseVerdict`, `SimulationResponse`, `simulate_profile*`, and
//! `simulate_profile_with_scenario`. Delegates sample packs to `simulator::samples` and the
//! step-by-step lifecycle timeline to `simulator::journey`. Does *not* query indexers or persist profiles.

mod journey;
mod samples;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::categories::quality_display_label;
use super::compiled::CompiledRuleset;
use super::scorer::{MatchedFormat, ScoreContext, score_release_with_context};
use super::simple::FALLBACK_BAD_GROUPS;
use super::summary::{ProfileOutcomeSummary, build_profile_summary};
use super::types::{CustomFormat, GlobalSizeLimits, QualityProfile, effective_cutoff_rank};

pub use self::journey::SimulatedJourneyStep;
use self::samples::{SampleRelease, build_sample_pack};

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SimulatedReleaseVerdict {
    pub label: String,
    pub raw_title: String,
    pub quality: String,
    pub quality_label: String,
    pub size_gb: f64,
    pub accepted: bool,
    pub meets_cutoff: bool,
    pub custom_format_score: i32,
    pub matched_formats: Vec<MatchedFormat>,
    pub rejection_reasons: Vec<String>,
    pub rank: Option<usize>,
    pub is_best_pick: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SimulationResponse {
    pub summary: ProfileOutcomeSummary,
    pub best_pick: Option<SimulatedReleaseVerdict>,
    pub releases: Vec<SimulatedReleaseVerdict>,
    #[serde(default)]
    pub upgrade_journey: Vec<SimulatedJourneyStep>,
}

pub fn simulate_profile(
    profile: &QualityProfile,
    formats: &[CustomFormat],
    global_limits: &GlobalSizeLimits,
    extra_title: Option<&str>,
    extra_size_gb: Option<f64>,
    runtime_mins: i32,
) -> SimulationResponse {
    let default_bad_groups: Vec<String> = FALLBACK_BAD_GROUPS
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    simulate_profile_with_bad_groups(
        profile,
        formats,
        global_limits,
        extra_title,
        extra_size_gb,
        runtime_mins,
        &default_bad_groups,
    )
}

pub fn simulate_profile_with_bad_groups(
    profile: &QualityProfile,
    formats: &[CustomFormat],
    global_limits: &GlobalSizeLimits,
    extra_title: Option<&str>,
    extra_size_gb: Option<f64>,
    runtime_mins: i32,
    community_bad_groups: &[String],
) -> SimulationResponse {
    let ruleset = CompiledRuleset::from_custom_formats(formats);
    simulate_profile_with_ruleset(
        profile,
        formats,
        &ruleset,
        global_limits,
        extra_title,
        extra_size_gb,
        runtime_mins,
        community_bad_groups,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn simulate_profile_with_ruleset(
    profile: &QualityProfile,
    formats: &[CustomFormat],
    ruleset: &CompiledRuleset,
    global_limits: &GlobalSizeLimits,
    extra_title: Option<&str>,
    extra_size_gb: Option<f64>,
    runtime_mins: i32,
    community_bad_groups: &[String],
) -> SimulationResponse {
    simulate_profile_with_scenario(
        profile,
        formats,
        ruleset,
        global_limits,
        extra_title,
        extra_size_gb,
        runtime_mins,
        community_bad_groups,
        None,
        None,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn simulate_profile_with_scenario(
    profile: &QualityProfile,
    formats: &[CustomFormat],
    ruleset: &CompiledRuleset,
    global_limits: &GlobalSizeLimits,
    extra_title: Option<&str>,
    extra_size_gb: Option<f64>,
    runtime_mins: i32,
    community_bad_groups: &[String],
    scenario: Option<&str>,
    seadex_best_bonus: Option<i32>,
    seadex_preferred_bonus: Option<i32>,
) -> SimulationResponse {
    let effective = profile.with_resolved_size_limits(global_limits);
    let summary = build_profile_summary(&effective, formats);

    let scenario_norm = scenario
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .filter(|s| !s.is_empty());
    let is_daily_scenario = scenario_norm.as_deref() == Some("daily")
        || effective.simple_config.as_ref().is_some_and(|c| {
            c.enabled && c.archetype.trim().eq_ignore_ascii_case("tv_daily")
        });
    let is_anime_movie_scenario = scenario_norm.as_deref() == Some("anime_movie")
        || effective.simple_config.as_ref().is_some_and(|c| {
            c.enabled && c.archetype.trim().eq_ignore_ascii_case("anime_movie")
        });
    let is_anime = effective.media_type.eq_ignore_ascii_case("anime")
        || is_anime_movie_scenario;
    let is_series = effective.media_type.eq_ignore_ascii_case("tv")
        || effective.media_type.eq_ignore_ascii_case("series");

    let effective_runtime = if runtime_mins <= 0 {
        if is_anime_movie_scenario {
            120
        } else if is_daily_scenario || scenario_norm.as_deref() == Some("foreign") {
            45
        } else if effective.media_type.eq_ignore_ascii_case("anime") {
            24
        } else if is_series {
            45
        } else {
            120
        }
    } else {
        runtime_mins
    };

    let mut samples = build_sample_pack(&effective, scenario_norm.as_deref());
    let default_orig = if is_anime {
        Some("ja")
    } else if scenario_norm.as_deref() == Some("foreign") {
        Some("ko")
    } else {
        Some("en")
    };

    if let Some(custom) = extra_title.map(str::trim).filter(|s| !s.is_empty()) {
        let sanitized_size = extra_size_gb
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|v| v.min(100_000.0));
        samples.insert(
            0,
            SampleRelease {
                label: "Your Custom Release".to_string(),
                title: custom.to_string(),
                size_gb: sanitized_size.unwrap_or(if effective.media_type.eq_ignore_ascii_case("anime") {
                    0.8
                } else if is_series {
                    2.5
                } else {
                    12.0
                }),
                original_language: default_orig,
                seadex_match: None,
                is_anime_content: is_anime,
                is_daily_series: is_daily_scenario,
            },
        );
    }

    let cutoff_rank = effective_cutoff_rank(&effective.qualities, &effective.cutoff_quality);
    let sim_seadex_active = samples.iter().any(|s| s.seadex_match.is_some());

    let mut evaluated: Vec<(Option<usize>, Option<u32>, SimulatedReleaseVerdict)> = samples
        .into_iter()
        .map(|sample| {
            let size_bytes = (sample.size_gb.is_finite() && sample.size_gb > 0.0)
                .then_some((sample.size_gb.min(100_000.0) * 1024.0 * 1024.0 * 1024.0) as u64);
            let ctx = ScoreContext {
                size_bytes,
                runtime_mins: Some(effective_runtime),
                indexer_flags: &[],
                original_language: sample.original_language,
                community_bad_groups,
                seadex_match: sample.seadex_match.as_ref(),
                seadex_best_bonus,
                seadex_preferred_bonus,
                is_anime_content: sample.is_anime_content,
                is_daily_series: sample.is_daily_series,
                ..Default::default()
            };
            let eval = score_release_with_context(&sample.title, &effective, ruleset, &ctx);
            let effective_cf_cutoff = effective.effective_cutoff_format_score_with_seadex_bonus(
                sim_seadex_active,
                seadex_best_bonus,
            );
            let meets_cutoff = eval.accepted
                && (!effective.upgrade_allowed
                    || (cutoff_rank
                        .is_some_and(|cr| eval.quality_rank.is_some_and(|fr| fr <= cr))
                        && eval.custom_format_score >= effective_cf_cutoff));
            let verdict = SimulatedReleaseVerdict {
                label: sample.label,
                raw_title: sample.title,
                quality_label: quality_display_label(&eval.quality),
                quality: eval.quality,
                size_gb: sample.size_gb,
                accepted: eval.accepted,
                meets_cutoff,
                custom_format_score: eval.custom_format_score,
                matched_formats: eval.matched_formats,
                rejection_reasons: eval.rejection_reasons,
                rank: None,
                is_best_pick: false,
            };
            (eval.quality_rank, eval.preferred_size_delta_tenths, verdict)
        })
        .collect();

    evaluated.sort_by(|a, b| {
        b.2.accepted
            .cmp(&a.2.accepted)
            .then_with(|| a.0.unwrap_or(usize::MAX).cmp(&b.0.unwrap_or(usize::MAX)))
            .then_with(|| b.2.custom_format_score.cmp(&a.2.custom_format_score))
            .then_with(|| a.1.unwrap_or(u32::MAX).cmp(&b.1.unwrap_or(u32::MAX)))
    });

    let mut releases: Vec<SimulatedReleaseVerdict> = Vec::with_capacity(evaluated.len());
    let mut accepted_rank = 0usize;
    let mut best_pick = None;

    for (_, _, mut v) in evaluated {
        if v.accepted {
            accepted_rank += 1;
            v.rank = Some(accepted_rank);
            if accepted_rank == 1 {
                v.is_best_pick = true;
                best_pick = Some(v.clone());
            }
        }
        releases.push(v);
    }

    let upgrade_journey = journey::build_upgrade_journey(&effective, &releases, is_daily_scenario);

    SimulationResponse {
        summary,
        best_pick,
        releases,
        upgrade_journey,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::QualityProfileId;
    use crate::quality::{SimpleProfileConfig, default_all_tiers, preset_size_limits};

    #[test]
    fn anime_simulator_uses_anime_pack_24m_runtime_and_seadex_best() {
        let mut tiers = default_all_tiers(false);
        for t in &mut tiers {
            if matches!(t.name.as_str(), "WEBDL-1080p" | "WEBRip-1080p" | "Bluray-1080p") {
                t.allowed = true;
            }
        }
        let profile = QualityProfile {
            id: QualityProfileId::new(901),
            name: "Anime Archival".to_string(),
            media_type: "anime".to_string(),
            language: "any".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "Bluray-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: tiers,
            format_scores: BTreeMap::new(),
            source: "simple".to_string(),
            external_id: None,
            simple_config: SimpleProfileConfig::for_anime_preset("archival_bd"),
        };

        let res = simulate_profile(&profile, &[], &preset_size_limits("trash"), None, None, 0);
        let best = res.best_pick.expect("anime simulator must select SeaDex Best Blu-ray");
        assert!(best.raw_title.contains("Judas"));
        assert!(best.matched_formats.iter().any(|m| m.id == "simple:seadex_best"));
        let raw_sample = res
            .releases
            .iter()
            .find(|r| r.raw_title.contains("Leopard-Raws"))
            .expect("anime simulator must include RAW sample");
        assert!(!raw_sample.accepted);
        assert!(!res.upgrade_journey.is_empty());
    }

    #[test]
    fn daily_and_anime_movie_and_foreign_scenarios_work_accurately() {
        let daily_prof = QualityProfile {
            id: QualityProfileId::new(904),
            name: "TV — Daily & Broadcast".to_string(),
            media_type: "series".to_string(),
            language: "any".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: {
                let mut t = default_all_tiers(false);
                let cfg = SimpleProfileConfig::for_starter_preset("tv_daily").unwrap();
                for tier in &mut t {
                    if matches!(
                        tier.name.as_str(),
                        "WEBDL-1080p" | "WEBRip-1080p" | "Bluray-720p" | "WEBDL-720p" | "WEBRip-720p" | "HDTV-1080p" | "HDTV-720p"
                    ) {
                        tier.allowed = true;
                    }
                }
                crate::quality::apply_simple_stage_groups_for_profile("series", Some(&cfg), &mut t);
                t
            },
            format_scores: BTreeMap::new(),
            source: "simple".to_string(),
            external_id: None,
            simple_config: SimpleProfileConfig::for_starter_preset("tv_daily"),
        };
        let rs = CompiledRuleset::default();
        let daily_sim = simulate_profile_with_scenario(
            &daily_prof,
            &[],
            &rs,
            &preset_size_limits("trash"),
            None,
            None,
            0,
            FALLBACK_BAD_GROUPS
                .iter()
                .map(|s| (*s).to_string())
                .collect::<Vec<_>>()
                .as_slice(),
            Some("daily"),
            Some(3000),
            Some(1500),
        );
        let syncopy = daily_sim
            .releases
            .iter()
            .find(|r| r.raw_title.contains("SYNCOPY"))
            .expect("daily scenario must include SYNCOPY HDTV sample");
        assert!(syncopy.accepted, "Daily profile must exempt SYNCOPY: {:?}", syncopy.rejection_reasons);

        let movie_prof = QualityProfile {
            id: QualityProfileId::new(905),
            name: "Movies — 1080p".to_string(),
            media_type: "movie".to_string(),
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
            simple_config: SimpleProfileConfig::for_starter_preset("movie_1080p"),
        };
        let am_sim = simulate_profile_with_scenario(
            &movie_prof,
            &[],
            &rs,
            &preset_size_limits("trash"),
            None,
            None,
            0,
            &[],
            Some("anime_movie"),
            Some(3000),
            Some(1500),
        );
        assert!(
            am_sim
                .best_pick
                .as_ref()
                .is_some_and(|b| b.matched_formats.iter().any(|m| m.id == "simple:seadex_best")),
            "mapped anime movie must get SeaDex Best boost on standard movie profile"
        );
        assert!(
            am_sim
                .releases
                .iter()
                .any(|r| r.raw_title.contains("[RAW]") && !r.accepted),
            "mapped anime movie must block [RAW] releases"
        );

        // Regression (B7): an `anime` media_type profile simulated with `runtime_mins = 0` (`null`
        // from UI) must use 120m for `anime_movie` and 45m for `foreign` rather than 24m.
        let anime_prof = QualityProfile {
            id: QualityProfileId::new(906),
            name: "Anime — Archival".to_string(),
            media_type: "anime".to_string(),
            language: "any".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "Bluray-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: {
                let mut t = default_all_tiers(false);
                for tier in &mut t {
                    if matches!(
                        tier.name.as_str(),
                        "WEBDL-1080p" | "WEBRip-1080p" | "Bluray-1080p"
                    ) {
                        tier.allowed = true;
                    }
                }
                t
            },
            format_scores: BTreeMap::new(),
            source: "simple".to_string(),
            external_id: None,
            simple_config: SimpleProfileConfig::for_anime_preset("archival_bd"),
        };
        let anime_on_movie_scenario = simulate_profile_with_scenario(
            &anime_prof,
            &[],
            &rs,
            &preset_size_limits("trash"),
            None,
            None,
            0,
            &[],
            Some("anime_movie"),
            Some(3000),
            Some(1500),
        );
        let suzume_bd = anime_on_movie_scenario
            .releases
            .iter()
            .find(|r| r.raw_title.contains("Suzume") && r.quality == "Bluray-1080p")
            .expect("anime_movie scenario must include Suzume 1080p Blu-ray");
        assert!(
            suzume_bd.accepted,
            "14.2 GB anime movie Blu-ray must be evaluated at 120m, not 24m: {:?}",
            suzume_bd.rejection_reasons
        );

        let anime_on_foreign_scenario = simulate_profile_with_scenario(
            &anime_prof,
            &[],
            &rs,
            &preset_size_limits("trash"),
            None,
            None,
            0,
            &[],
            Some("foreign"),
            Some(3000),
            Some(1500),
        );
        let squid_ko = anime_on_foreign_scenario
            .releases
            .iter()
            .find(|r| r.raw_title.contains("Squid.Game") && r.raw_title.contains("KOREAN"))
            .expect("foreign scenario must include Korean Squid Game WEB-DL");
        assert!(
            squid_ko.accepted,
            "2.9 GB foreign 45m episode must not fail 24m anime size cap: {:?}",
            squid_ko.rejection_reasons
        );
    }
}
