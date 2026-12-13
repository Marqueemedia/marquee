use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::categories::quality_display_label;
use super::compiled::CompiledRuleset;
use super::scorer::{MatchedFormat, score_release_with_bad_groups};
use super::simple::FALLBACK_BAD_GROUPS;
use super::summary::{ProfileOutcomeSummary, build_profile_summary};
use super::types::{CustomFormat, GlobalSizeLimits, QualityProfile};

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SimulatedReleaseVerdict {
    pub label: String,
    pub raw_title: String,
    pub quality: String,
    pub quality_label: String,
    pub size_gb: f64,
    pub accepted: bool,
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

    let is_tv = profile.media_type.eq_ignore_ascii_case("tv")
        || profile.media_type.eq_ignore_ascii_case("series")
        || profile.media_type.eq_ignore_ascii_case("anime");
    let effective_runtime = if is_tv && runtime_mins == 120 {
        50
    } else {
        runtime_mins.max(1)
    };

    let mut samples: Vec<(String, String, f64)> = if is_tv {
        vec![
            (
                "4K Blu-ray + DV/HDR10 + Atmos".to_string(),
                "Severance.S02E01.2160p.UHD.BluRay.DV.HDR10.TrueHD.Atmos.x265-DON".to_string(),
                9.8,
            ),
            (
                "4K WEB-DL + DV/HDR10 (Apple TV+)".to_string(),
                "Severance.S02E01.2160p.ATVP.WEB-DL.DDP5.1.Atmos.DV.HDR10.H.265-FLUX".to_string(),
                6.2,
            ),
            (
                "4K WEB-DL (Dolby Vision only, no HDR10)".to_string(),
                "Severance.S02E01.2160p.ATVP.WEB-DL.DDP5.1.DV.H.265-NTb".to_string(),
                5.9,
            ),
            (
                "1080p Blu-ray (Season Boxset)".to_string(),
                "Severance.S02E01.1080p.BluRay.DDP5.1.x264-SPARKS".to_string(),
                4.4,
            ),
            (
                "1080p WEB-DL (Apple TV+, H.264)".to_string(),
                "Severance.S02E01.1080p.ATVP.WEB-DL.DDP5.1.H.264-NTb".to_string(),
                2.8,
            ),
            (
                "1080p WEB-DL (Compact x265)".to_string(),
                "Severance.S02E01.1080p.WEB-DL.x265.10bit.AAC5.1-QxR".to_string(),
                1.4,
            ),
            (
                "1080p HDTV (Air-Night Broadcast)".to_string(),
                "Severance.S02E01.1080p.HDTV.x264-KILLERS".to_string(),
                2.1,
            ),
            (
                "720p WEB-DL (Low-Quality Group)".to_string(),
                "Severance.S02E01.720p.WEB-DL.x264-MeGusta".to_string(),
                0.7,
            ),
            (
                "720p HDTV Broadcast".to_string(),
                "Severance.S02E01.720p.HDTV.x264-SYNCOPY".to_string(),
                0.9,
            ),
        ]
    } else {
        vec![
            (
                "4K Remux + DV/HDR10 + TrueHD Atmos".to_string(),
                "Dune.Part.Two.2024.2160p.UHD.BluRay.REMUX.DV.HDR10.TrueHD.Atmos.7.1.HEVC-FraMeSToR"
                    .to_string(),
                68.5,
            ),
            (
                "4K Blu-ray + DV/HDR10 + Atmos".to_string(),
                "Dune.Part.Two.2024.2160p.UHD.BluRay.DV.HDR10.TrueHD.Atmos.x265-DON".to_string(),
                26.2,
            ),
            (
                "4K WEB-DL + DV/HDR10 (Safe Hybrid)".to_string(),
                "Dune.Part.Two.2024.2160p.MA.WEB-DL.DDP5.1.Atmos.DV.HDR10.H.265-FLUX".to_string(),
                17.8,
            ),
            (
                "4K WEB-DL (Dolby Vision only, no HDR10)".to_string(),
                "Dune.Part.Two.2024.2160p.ATVP.WEB-DL.DDP5.1.DV.H.265-NTb".to_string(),
                15.6,
            ),
            (
                "1080p Blu-ray (IMAX, Trusted Group)".to_string(),
                "Dune.Part.Two.2024.IMAX.1080p.BluRay.DDP5.1.x264-SPARKS".to_string(),
                14.5,
            ),
            (
                "1080p Blu-ray (Compact x265)".to_string(),
                "Dune.Part.Two.2024.1080p.BluRay.x265.10bit.AAC5.1-QxR".to_string(),
                4.8,
            ),
            (
                "1080p WEB-DL (Amazon, Repack)".to_string(),
                "Dune.Part.Two.2024.1080p.AMZN.WEB-DL.DDP5.1.H.264-NTb.REPACK".to_string(),
                9.2,
            ),
            (
                "1080p WEBRip (Micro-encode / YTS)".to_string(),
                "Dune.Part.Two.2024.1080p.WEBRip.x264-YTS".to_string(),
                1.6,
            ),
            (
                "720p HDTV Broadcast".to_string(),
                "Dune.Part.Two.2024.720p.HDTV.x264-KILLERS".to_string(),
                2.4,
            ),
            (
                "Telesync / Screener".to_string(),
                "Dune.Part.Two.2024.HDTS.x264-COLLECTiVE".to_string(),
                1.8,
            ),
            (
                "CAM / Workprint".to_string(),
                "Dune.Part.Two.2024.HDCAM.x264-COLLECTiVE".to_string(),
                1.3,
            ),
        ]
    };

    if let Some(custom) = extra_title.map(str::trim).filter(|s| !s.is_empty()) {
        samples.insert(
            0,
            (
                "Your Custom Release".to_string(),
                custom.to_string(),
                extra_size_gb.unwrap_or(12.0),
            ),
        );
    }

    let mut evaluated: Vec<(Option<usize>, SimulatedReleaseVerdict)> = samples
        .into_iter()
        .map(|(label, title, size_gb)| {
            let size_bytes = (size_gb.is_finite() && size_gb > 0.0)
                .then_some((size_gb * 1024.0 * 1024.0 * 1024.0) as u64);
            let eval = score_release_with_bad_groups(
                &title,
                size_bytes,
                Some(effective_runtime),
                &effective,
                ruleset,
                community_bad_groups,
            );
            let verdict = SimulatedReleaseVerdict {
                label,
                raw_title: title,
                quality_label: quality_display_label(&eval.quality),
                quality: eval.quality,
                size_gb,
                accepted: eval.accepted,
                custom_format_score: eval.custom_format_score,
                matched_formats: eval.matched_formats,
                rejection_reasons: eval.rejection_reasons,
                rank: None,
                is_best_pick: false,
            };
            (eval.quality_rank, verdict)
        })
        .collect();

    evaluated.sort_by(|a, b| {
        b.1.accepted
            .cmp(&a.1.accepted)
            .then_with(|| a.0.unwrap_or(usize::MAX).cmp(&b.0.unwrap_or(usize::MAX)))
            .then_with(|| b.1.custom_format_score.cmp(&a.1.custom_format_score))
    });

    let mut releases: Vec<SimulatedReleaseVerdict> = Vec::with_capacity(evaluated.len());
    let mut accepted_rank = 0usize;
    let mut best_pick = None;

    for (_, mut v) in evaluated {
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
