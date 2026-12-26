//! Pure quality-profile live simulator scoring representative sample releases and optional custom titles.
//!
//! Owns `SimulatedReleaseVerdict`, `SimulationResponse`, `simulate_profile`,
//! `simulate_profile_with_bad_groups`, and `simulate_profile_with_ruleset`. Does *not* query
//! indexers (`marquee-integrations`) or persist profiles (`marquee-core::quality`).
//! Invariant: applies `GlobalSizeLimits`, selects default runtimes by media type (24m anime / 45m TV / 120m movie), and ranks accepted candidates deterministically.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::categories::quality_display_label;
use super::compiled::CompiledRuleset;
use super::scorer::{MatchedFormat, ScoreContext, score_release_with_context};
use super::simple::FALLBACK_BAD_GROUPS;
use super::summary::{ProfileOutcomeSummary, build_profile_summary};
use super::types::{
    CustomFormat, GlobalSizeLimits, QualityProfile, SeaDexMatch, effective_cutoff_rank,
};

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

struct SampleRelease {
    label: String,
    title: String,
    size_gb: f64,
    original_language: Option<&'static str>,
    seadex_match: Option<SeaDexMatch>,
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
    let effective = profile.with_global_size_limits(global_limits);
    let summary = build_profile_summary(&effective, formats);

    let is_anime = profile.media_type.eq_ignore_ascii_case("anime");
    let is_series = profile.media_type.eq_ignore_ascii_case("tv")
        || profile.media_type.eq_ignore_ascii_case("series");
    // Only apply media-type default runtimes when caller omits runtime (`<= 0`).
    let effective_runtime = if runtime_mins <= 0 {
        if is_anime {
            24
        } else if is_series {
            45
        } else {
            120
        }
    } else {
        runtime_mins
    };

    let sample_orig_lang = if is_anime { Some("ja") } else { Some("en") };

    let mut samples: Vec<SampleRelease> = if is_anime {
        vec![
            SampleRelease {
                label: "1080p Blu-ray (SeaDex Best · 10-bit FLAC · Dual Audio)".to_string(),
                title: "[Judas] Frieren - 01 [1080p][BluRay][10bit][FLAC][Dual-Audio].mkv"
                    .to_string(),
                size_gb: 1.45,
                original_language: Some("ja"),
                seadex_match: Some(SeaDexMatch {
                    is_best: true,
                    dual_audio: true,
                    release_group: Some("Judas".to_string()),
                    matched_by: "group".to_string(),
                    notes: Some("Simulated SeaDex Best release".to_string()),
                }),
            },
            SampleRelease {
                label: "1080p Blu-ray (Archival 10-bit FLAC · Subbed)".to_string(),
                title: "[EMBER] Frieren - 01 [1080p][BluRay][10bit][FLAC].mkv".to_string(),
                size_gb: 1.35,
                original_language: Some("ja"),
                seadex_match: None,
            },
            SampleRelease {
                label: "1080p WEB-DL (Weekly Simulcast · SubsPlease)".to_string(),
                title: "[SubsPlease] Frieren - 01 (1080p) [ABC12345].mkv".to_string(),
                size_gb: 0.72,
                original_language: Some("ja"),
                seadex_match: None,
            },
            SampleRelease {
                label: "1080p WEB-DL (Weekly Simulcast · Erai-raws)".to_string(),
                title: "[Erai-raws] Frieren - 01 [1080p][Multiple Subtitle].mkv".to_string(),
                size_gb: 0.78,
                original_language: Some("ja"),
                seadex_match: None,
            },
            SampleRelease {
                label: "1080p WEBRip (Dual Audio · Compact x265)".to_string(),
                title: "[ASW] Frieren - 01 [1080p WEBRip HEVC Dual Audio].mkv".to_string(),
                size_gb: 0.48,
                original_language: Some("ja"),
                seadex_match: None,
            },
            SampleRelease {
                label: "1080p WEB-DL (AV1 Encode)".to_string(),
                title: "[Group] Frieren - 01 [1080p WEB-DL AV1].mkv".to_string(),
                size_gb: 0.42,
                original_language: Some("ja"),
                seadex_match: None,
            },
            SampleRelease {
                label: "1080p WEB-DL (Unsubbed RAW)".to_string(),
                title: "[Leopard-Raws] Frieren - 01 [1080p][RAW].mkv".to_string(),
                size_gb: 0.85,
                original_language: Some("ja"),
                seadex_match: None,
            },
            SampleRelease {
                label: "720p WEB-DL (Low-Quality Group)".to_string(),
                title: "[MeGusta] Frieren - 01 [720p WEB-DL].mkv".to_string(),
                size_gb: 0.35,
                original_language: Some("ja"),
                seadex_match: None,
            },
        ]
    } else if is_series {
        vec![
            SampleRelease {
                label: "4K Blu-ray + DV/HDR10 + Atmos".to_string(),
                title: "Severance.S02E01.2160p.UHD.BluRay.DV.HDR10.TrueHD.Atmos.x265-DON"
                    .to_string(),
                size_gb: 9.8,
                original_language: Some("en"),
                seadex_match: None,
            },
            SampleRelease {
                label: "4K WEB-DL + DV/HDR10 (Apple TV+)".to_string(),
                title: "Severance.S02E01.2160p.ATVP.WEB-DL.DDP5.1.Atmos.DV.HDR10.H.265-FLUX"
                    .to_string(),
                size_gb: 6.2,
                original_language: Some("en"),
                seadex_match: None,
            },
            SampleRelease {
                label: "4K WEB-DL (Dolby Vision only, no HDR10)".to_string(),
                title: "Severance.S02E01.2160p.ATVP.WEB-DL.DDP5.1.DV.H.265-NTb".to_string(),
                size_gb: 5.9,
                original_language: Some("en"),
                seadex_match: None,
            },
            SampleRelease {
                label: "1080p Blu-ray (Season Boxset)".to_string(),
                title: "Severance.S02E01.1080p.BluRay.DDP5.1.x264-SPARKS".to_string(),
                size_gb: 4.4,
                original_language: Some("en"),
                seadex_match: None,
            },
            SampleRelease {
                label: "1080p WEB-DL (Apple TV+, H.264)".to_string(),
                title: "Severance.S02E01.1080p.ATVP.WEB-DL.DDP5.1.H.264-NTb".to_string(),
                size_gb: 2.8,
                original_language: Some("en"),
                seadex_match: None,
            },
            SampleRelease {
                label: "1080p WEBRip (Compact x265)".to_string(),
                title: "Severance.S02E01.1080p.WEBRip.x265.10bit.AAC5.1-QxR".to_string(),
                size_gb: 1.4,
                original_language: Some("en"),
                seadex_match: None,
            },
            SampleRelease {
                label: "1080p WEB-DL (AV1 Encode)".to_string(),
                title: "Severance.S02E01.1080p.WEB-DL.AV1.DDP5.1-GRP".to_string(),
                size_gb: 1.1,
                original_language: Some("en"),
                seadex_match: None,
            },
            SampleRelease {
                label: "1080p WEB-DL (Hardcoded Subs / Junk)".to_string(),
                title: "Severance.S02E01.1080p.WEB-DL.HC.x264-GRP".to_string(),
                size_gb: 1.8,
                original_language: Some("en"),
                seadex_match: None,
            },
            SampleRelease {
                label: "1080p WEB-DL (Foreign Only · French)".to_string(),
                title: "Severance.S02E01.FRENCH.1080p.WEB-DL.DDP5.1.H.264-GRP".to_string(),
                size_gb: 2.4,
                original_language: Some("en"),
                seadex_match: None,
            },
            SampleRelease {
                label: "1080p HDTV (Air-Night Broadcast)".to_string(),
                title: "Severance.S02E01.1080p.HDTV.x264-KILLERS".to_string(),
                size_gb: 2.1,
                original_language: Some("en"),
                seadex_match: None,
            },
            SampleRelease {
                label: "720p WEB-DL (Low-Quality Group)".to_string(),
                title: "Severance.S02E01.720p.WEB-DL.x264-MeGusta".to_string(),
                size_gb: 0.7,
                original_language: Some("en"),
                seadex_match: None,
            },
            SampleRelease {
                label: "720p HDTV Broadcast".to_string(),
                title: "Severance.S02E01.720p.HDTV.x264-SYNCOPY".to_string(),
                size_gb: 0.9,
                original_language: Some("en"),
                seadex_match: None,
            },
        ]
    } else {
        vec![
            SampleRelease {
                label: "4K Remux + DV/HDR10 + TrueHD Atmos".to_string(),
                title: "Dune.Part.Two.2024.2160p.UHD.BluRay.REMUX.DV.HDR10.TrueHD.Atmos.7.1.HEVC-FraMeSToR"
                    .to_string(),
                size_gb: 68.5,
                original_language: Some("en"),
                seadex_match: None,
            },
            SampleRelease {
                label: "4K Blu-ray + DV/HDR10 + Atmos".to_string(),
                title: "Dune.Part.Two.2024.2160p.UHD.BluRay.DV.HDR10.TrueHD.Atmos.x265-DON"
                    .to_string(),
                size_gb: 26.2,
                original_language: Some("en"),
                seadex_match: None,
            },
            SampleRelease {
                label: "4K WEB-DL + DV/HDR10 (Safe Hybrid)".to_string(),
                title: "Dune.Part.Two.2024.2160p.MA.WEB-DL.DDP5.1.Atmos.DV.HDR10.H.265-FLUX"
                    .to_string(),
                size_gb: 17.8,
                original_language: Some("en"),
                seadex_match: None,
            },
            SampleRelease {
                label: "4K WEB-DL (Dolby Vision only, no HDR10)".to_string(),
                title: "Dune.Part.Two.2024.2160p.ATVP.WEB-DL.DDP5.1.DV.H.265-NTb".to_string(),
                size_gb: 15.6,
                original_language: Some("en"),
                seadex_match: None,
            },
            SampleRelease {
                label: "1080p Blu-ray (IMAX, Trusted Group)".to_string(),
                title: "Dune.Part.Two.2024.IMAX.1080p.BluRay.DDP5.1.x264-SPARKS".to_string(),
                size_gb: 14.5,
                original_language: Some("en"),
                seadex_match: None,
            },
            SampleRelease {
                label: "1080p Blu-ray (Compact x265)".to_string(),
                title: "Dune.Part.Two.2024.1080p.BluRay.x265.10bit.AAC5.1-QxR".to_string(),
                size_gb: 4.8,
                original_language: Some("en"),
                seadex_match: None,
            },
            SampleRelease {
                label: "1080p WEB-DL (Amazon, Repack)".to_string(),
                title: "Dune.Part.Two.2024.1080p.AMZN.WEB-DL.DDP5.1.H.264-NTb.REPACK".to_string(),
                size_gb: 9.2,
                original_language: Some("en"),
                seadex_match: None,
            },
            SampleRelease {
                label: "1080p WEB-DL (AV1 Encode)".to_string(),
                title: "Dune.Part.Two.2024.1080p.WEB-DL.AV1.DDP5.1-GRP".to_string(),
                size_gb: 3.8,
                original_language: Some("en"),
                seadex_match: None,
            },
            SampleRelease {
                label: "1080p Blu-ray (3D HSBS / Hardcoded Subs)".to_string(),
                title: "Dune.Part.Two.2024.1080p.BluRay.3D.HSBS.HC.x264-GRP".to_string(),
                size_gb: 9.5,
                original_language: Some("en"),
                seadex_match: None,
            },
            SampleRelease {
                label: "1080p WEB-DL (Foreign Only · French)".to_string(),
                title: "Dune.Part.Two.2024.FRENCH.1080p.WEB-DL.DDP5.1.H.264-GRP".to_string(),
                size_gb: 8.4,
                original_language: Some("en"),
                seadex_match: None,
            },
            SampleRelease {
                label: "1080p WEBRip (Micro-encode / YTS)".to_string(),
                title: "Dune.Part.Two.2024.1080p.WEBRip.x264-YTS".to_string(),
                size_gb: 1.6,
                original_language: Some("en"),
                seadex_match: None,
            },
            SampleRelease {
                label: "720p HDTV Broadcast".to_string(),
                title: "Dune.Part.Two.2024.720p.HDTV.x264-KILLERS".to_string(),
                size_gb: 2.4,
                original_language: Some("en"),
                seadex_match: None,
            },
            SampleRelease {
                label: "Telesync / Screener".to_string(),
                title: "Dune.Part.Two.2024.HDTS.x264-COLLECTiVE".to_string(),
                size_gb: 1.8,
                original_language: Some("en"),
                seadex_match: None,
            },
            SampleRelease {
                label: "CAM / Workprint".to_string(),
                title: "Dune.Part.Two.2024.HDCAM.x264-COLLECTiVE".to_string(),
                size_gb: 1.3,
                original_language: Some("en"),
                seadex_match: None,
            },
        ]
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
                size_gb: sanitized_size.unwrap_or(if is_anime {
                    0.8
                } else if is_series {
                    2.5
                } else {
                    12.0
                }),
                original_language: sample_orig_lang,
                seadex_match: None,
            },
        );
    }

    let cutoff_rank = effective_cutoff_rank(&effective.qualities, &effective.cutoff_quality);
    // Match `upgrade.rs` semantics uniformly across the simulation so non-SeaDex releases
    // accurately show `meets_cutoff = false` when a SeaDex Best target is active in the profile.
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
                ..Default::default()
            };
            let eval = score_release_with_context(&sample.title, &effective, ruleset, &ctx);
            let effective_cf_cutoff =
                effective.effective_cutoff_format_score_with_seadex(sim_seadex_active);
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

    SimulationResponse {
        summary,
        best_pick,
        releases,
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
        assert!(
            best.matched_formats.iter().any(|m| m.id == "simple:seadex_best"),
            "anime simulator must include mock SeaDex Best bonus"
        );
        let raw_sample = res
            .releases
            .iter()
            .find(|r| r.raw_title.contains("Leopard-Raws"))
            .expect("anime simulator must include RAW sample");
        assert!(!raw_sample.accepted, "RAW anime sample must be rejected");
    }

    #[test]
    fn movie_and_series_simulators_exercise_av1_junk_and_foreign_rules() {
        let profile = QualityProfile {
            id: QualityProfileId::new(902),
            name: "1080p Movie".to_string(),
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
            simple_config: Some(SimpleProfileConfig {
                language: "english_only".to_string(),
                ..SimpleProfileConfig::default()
            }),
        };

        let res = simulate_profile(&profile, &[], &preset_size_limits("trash"), None, None, 0);
        assert!(res.releases.iter().any(|r| r.raw_title.contains(".AV1.") && !r.accepted));
        assert!(res.releases.iter().any(|r| r.raw_title.contains("3D.HSBS") && !r.accepted));
        assert!(res.releases.iter().any(|r| r.raw_title.contains(".FRENCH.") && !r.accepted));
    }

    #[test]
    fn simulator_distinguishes_accepted_upgrade_wanted_from_cutoff_met_and_heals_disallowed_cutoff() {
        let mut tiers = default_all_tiers(false);
        for t in &mut tiers {
            if matches!(t.name.as_str(), "WEBDL-1080p" | "Bluray-1080p") {
                t.allowed = true;
            }
        }
        let profile = QualityProfile {
            id: QualityProfileId::new(903),
            name: "1080p WEB -> Blu-ray".to_string(),
            media_type: "movie".to_string(),
            language: "any".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "Bluray-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: tiers.clone(),
            format_scores: BTreeMap::new(),
            source: "simple".to_string(),
            external_id: None,
            simple_config: Some(SimpleProfileConfig::default()),
        };

        let res = simulate_profile(
            &profile,
            &[],
            &preset_size_limits("trash"),
            Some("Movie.2024.1080p.WEB-DL.HEVC.AAC5.1-GRP"),
            Some(4.5),
            120,
        );
        let custom_web = res
            .releases
            .iter()
            .find(|r| r.label == "Your Custom Release")
            .expect("custom release must be present");
        assert!(custom_web.accepted, "1080p WEB-DL must be accepted");
        assert!(
            !custom_web.meets_cutoff,
            "1080p WEB-DL must NOT meet cutoff when Bluray-1080p is allowed & target"
        );
        let bluray = res
            .releases
            .iter()
            .find(|r| r.quality == "Bluray-1080p" && r.accepted)
            .expect("accepted Blu-ray sample must be present");
        assert!(bluray.meets_cutoff, "1080p Blu-ray must meet cutoff");

        // Now disallow Bluray-1080p while keeping stale cutoff_quality = "Bluray-1080p"
        let mut web_only_tiers = tiers;
        for t in &mut web_only_tiers {
            if t.name == "Bluray-1080p" {
                t.allowed = false;
            }
        }
        let stale_profile = QualityProfile {
            qualities: web_only_tiers,
            ..profile
        };
        let healed = simulate_profile(
            &stale_profile,
            &[],
            &preset_size_limits("trash"),
            Some("Movie.2024.1080p.WEB-DL.HEVC.AAC5.1-GRP"),
            Some(4.5),
            120,
        );
        let healed_web = healed
            .releases
            .iter()
            .find(|r| r.label == "Your Custom Release")
            .expect("custom release must be present");
        assert!(healed_web.accepted);
        assert!(
            healed_web.meets_cutoff,
            "stale disallowed Bluray-1080p cutoff must self-heal to WEBDL-1080p"
        );
        assert!(
            healed.summary.upgrade_story.contains("1080p WEB-DL")
                && healed.summary.upgrade_story.contains("PROPER/REPACK"),
            "summary must reflect healed single-stage cutoff: {}",
            healed.summary.upgrade_story
        );
    }
}
