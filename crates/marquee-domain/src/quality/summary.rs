//! Plain-English quality-profile outcome narrative generator for UI summaries and simulations.
//!
//! Owns `ProfileOutcomeSummary` and `build_profile_summary`, translating allowed/blocked tiers,
//! Simple Mode toggles, or Custom Format scores into readable download/block/upgrade stories.
//! Does *not* score releases (`scorer.rs`) or simulate sample batches (`simulator.rs`).
//! Invariant: read-only projection over `QualityProfile` and `CustomFormat` slices with deterministic ordering.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::categories::quality_display_label;
use super::types::{
    CustomFormat, QualityProfile, QualityTierConfig, effective_cutoff_quality_name,
    effective_cutoff_rank, effective_quality_rank,
};

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ProfileOutcomeSummary {
    pub narrative: String,
    pub will_download: Vec<String>,
    pub will_block: Vec<String>,
    pub upgrade_story: String,
}

pub fn build_profile_summary(
    profile: &QualityProfile,
    formats: &[CustomFormat],
) -> ProfileOutcomeSummary {
    let allowed: Vec<&QualityTierConfig> = profile.qualities.iter().filter(|q| q.allowed).collect();
    let blocked: Vec<&QualityTierConfig> =
        profile.qualities.iter().filter(|q| !q.allowed).collect();

    let will_download: Vec<String> = allowed
        .iter()
        .map(|q| quality_display_label(&q.name))
        .collect();

    let mut will_block: Vec<String> = Vec::new();
    for key in [
        "SD",
        "HDTV-720p",
        "Remux-2160p",
        "Bluray-2160p",
        "WEBDL-2160p",
        "Bluray-1080p",
    ] {
        if blocked.iter().any(|q| q.name == key) && will_block.len() < 4 {
            will_block.push(quality_display_label(key));
        }
    }

    let mut preferred: Vec<(i32, String)> = Vec::new();
    let mut hard_blocked: Vec<(i32, String)> = Vec::new();
    if let Some(simple_cfg) = profile.simple_config.as_ref().filter(|c| c.enabled) {
        match simple_cfg.hdr_mode.trim().to_ascii_lowercase().as_str() {
            "prefer_dv_hdr10_fallback" => {
                preferred.push((250, "Hybrid DV/HDR10+".to_string()));
                hard_blocked.push((-10000, "DV-only (no HDR10 fallback)".to_string()));
            }
            "prefer_any_hdr" => preferred.push((250, "HDR / DV".to_string())),
            "sdr_only" => hard_blocked.push((-10000, "HDR & Dolby Vision".to_string())),
            _ => {}
        }
        match simple_cfg.audio_mode.trim().to_ascii_lowercase().as_str() {
            "streaming_surround" => preferred.push((180, "Surround / DD+ Atmos".to_string())),
            "home_theater_lossless" => preferred.push((250, "TrueHD Atmos / DTS:X".to_string())),
            "stereo_safe" => preferred.push((100, "Direct-Play Safe Audio".to_string())),
            _ => {}
        }
        match simple_cfg.codec.trim().to_ascii_lowercase().as_str() {
            "smart" => preferred.push((150, "Smart Codec (H.264 ≤1080p, HEVC 4K)".to_string())),
            "h264" => preferred.push((150, "H.264".to_string())),
            "h265" => preferred.push((150, "H.265 / HEVC".to_string())),
            "h264_only" => {
                preferred.push((150, "H.264".to_string()));
                hard_blocked.push((-10000, "H.265 / HEVC".to_string()));
            }
            _ => {}
        }
        if simple_cfg.block_av1 {
            hard_blocked.push((-10000, "AV1".to_string()));
        }
        if simple_cfg.block_junk {
            hard_blocked.push((-10000, "Hardcoded subs & 3D".to_string()));
        }
        if simple_cfg.block_known_bad_groups {
            hard_blocked.push((-10000, "Community bad groups".to_string()));
        }
        if !simple_cfg.avoid_groups.is_empty() {
            hard_blocked.push((
                -10000,
                format!("{} custom avoided group(s)", simple_cfg.avoid_groups.len()),
            ));
        }
        match simple_cfg
            .foreign_audio_policy
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "require_primary" => {
                hard_blocked.push((
                    -10000,
                    format!("Non-{} audio", simple_cfg.primary_language),
                ));
            }
            "original_with_subs" => {
                preferred.push((150, "Original Language / Dual Audio".to_string()));
                hard_blocked.push((-10000, "3rd-language dubs".to_string()));
            }
            "prefer_dub" => {
                preferred.push((
                    250,
                    format!("{} Dub / Multi-Audio", simple_cfg.primary_language),
                ));
                hard_blocked.push((-10000, "3rd-language dubs".to_string()));
            }
            _ => {}
        }
        if !simple_cfg.prefer_groups.is_empty() {
            preferred.push((
                300,
                format!("{} favorite group(s)", simple_cfg.prefer_groups.len()),
            ));
        }
        if simple_cfg.prefer_seadex {
            preferred.push((3000, "SeaDex Best".to_string()));
        }
        if let Some(preset) = simple_cfg
            .anime_preset
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            match preset.to_ascii_lowercase().as_str() {
                "dual_audio" => preferred.push((2000, "Anime Dual Audio".to_string())),
                "dub_only" => hard_blocked.push((-10000, "JP-only simulcasts".to_string())),
                "archival_bd" => preferred.push((250, "10-bit & Archival BD".to_string())),
                "subbed_fast" => {
                    preferred.push((100, "10-bit Subbed".to_string()));
                    hard_blocked.push((-10000, "Dub-only releases".to_string()));
                }
                _ => {}
            }
        }
    } else {
        for cf in formats {
            let score = profile.format_scores.get(&cf.id).copied().unwrap_or(0);
            if score <= -5000 {
                hard_blocked.push((score, cf.name.clone()));
            } else if score > 0 {
                preferred.push((score, cf.name.clone()));
            }
        }
    }
    preferred.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    hard_blocked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let hard_blocked_count = hard_blocked.len();
    for (_, name) in hard_blocked {
        if will_block.len() < 8 {
            will_block.push(name);
        }
    }
    let preferred_names: Vec<String> = preferred
        .into_iter()
        .take(3)
        .map(|(_, name)| name)
        .collect();

    let narrative = if allowed.is_empty() {
        "No qualities are currently enabled — Marquee will not download anything with this profile."
            .to_string()
    } else {
        let highest = quality_display_label(&allowed[0].name);
        let lowest = quality_display_label(&allowed[allowed.len() - 1].name);
        let range = if allowed.len() == 1 {
            highest
        } else {
            format!("{lowest} up to {highest}")
        };
        let pref = if preferred_names.is_empty() {
            String::new()
        } else {
            format!(" Top picks: {}.", preferred_names.join(" · "))
        };
        let blk = if hard_blocked_count > 0 {
            format!(
                " Blocks {hard_blocked_count} unwanted rule{}.",
                if hard_blocked_count == 1 { "" } else { "s" }
            )
        } else {
            String::new()
        };
        format!("Accepts {range}.{pref}{blk}")
    };

    let upgrade_story = if !profile.upgrade_allowed || allowed.is_empty() {
        "Downloads the first acceptable release and never upgrades.".to_string()
    } else {
        let is_simple = profile.simple_config.as_ref().is_some_and(|c| c.enabled);
        let eff_cf_cutoff = profile.effective_cutoff_format_score();
        let highest = quality_display_label(&allowed[0].name);
        let entry = quality_display_label(&allowed[allowed.len() - 1].name);
        let effective_cutoff =
            effective_cutoff_quality_name(&profile.qualities, &profile.cutoff_quality)
                .unwrap_or(&profile.cutoff_quality);
        let target = allowed
            .iter()
            .find(|q| {
                q.name.eq_ignore_ascii_case(effective_cutoff)
                    || q.group
                        .as_deref()
                        .map(str::trim)
                        .is_some_and(|g| g.eq_ignore_ascii_case(effective_cutoff))
            })
            .map(|q| {
                q.group
                    .as_deref()
                    .map(str::trim)
                    .filter(|g| !g.is_empty() && g.eq_ignore_ascii_case(effective_cutoff))
                    .map(str::to_string)
                    .unwrap_or_else(|| quality_display_label(&q.name))
            })
            .unwrap_or_else(|| highest.clone());
        let highest_rank = effective_quality_rank(&profile.qualities, &allowed[0].name);
        let entry_rank = effective_quality_rank(&profile.qualities, &allowed[allowed.len() - 1].name);
        let target_rank = effective_cutoff_rank(&profile.qualities, &profile.cutoff_quality);
        let single_stage = entry == target || (entry_rank.is_some() && entry_rank == target_rank);
        let all_same_rank = highest_rank.is_some() && highest_rank == entry_rank;

        if single_stage && is_simple && eff_cf_cutoff <= 0 {
            format!(
                "Grabs {target}. Your preferences rank competing releases during search/grab; once {target} is met, only PROPER/REPACK upgrades fire."
            )
        } else if all_same_rank && allowed.len() > 1 && !is_simple && eff_cf_cutoff > 0 {
            format!(
                "Score-driven upgrades: accepts releases up to {highest} and automatically upgrades whenever a better-matching release appears."
            )
        } else if single_stage && eff_cf_cutoff > 0 {
            format!(
                "Grabs {target} and upgrades if a higher-scoring release appears (up to score {eff_cf_cutoff})."
            )
        } else if single_stage {
            format!(
                "Grabs {target}. Format scores rank competing releases during search/grab; once met, only PROPER/REPACK upgrades fire."
            )
        } else if is_simple && eff_cf_cutoff <= 0 {
            format!(
                "Grabs {entry} as soon as it's available, then automatically upgrades up to {target}. Preferences rank competing releases during search/grab, and once {target} is met only PROPER/REPACK upgrades fire."
            )
        } else {
            format!(
                "Grabs {entry} as soon as it's available, then automatically upgrades up to {target} and stops once your target quality & preferred formats are met."
            )
        }
    };

    ProfileOutcomeSummary {
        narrative,
        will_download,
        will_block,
        upgrade_story,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::QualityProfileId;
    use crate::quality::{SimpleProfileConfig, apply_simple_stage_groups, default_all_tiers};

    #[test]
    fn single_stage_simple_profile_upgrade_story_reflects_proper_repack_only_behavior() {
        let mut tiers = default_all_tiers(false);
        for t in &mut tiers {
            if matches!(t.name.as_str(), "WEBDL-1080p" | "WEBRip-1080p") {
                t.allowed = true;
            }
        }
        apply_simple_stage_groups("movie", &mut tiers);

        let profile = QualityProfile {
            id: QualityProfileId::new(1),
            name: "1080p WEB Only".to_string(),
            media_type: "movie".to_string(),
            language: "any".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: tiers,
            format_scores: BTreeMap::new(),
            source: "simple".to_string(),
            external_id: None,
            simple_config: Some(SimpleProfileConfig::default()),
        };

        let summary = build_profile_summary(&profile, &[]);
        assert!(
            summary.upgrade_story.contains("PROPER/REPACK"),
            "single-stage Simple profile must explain PROPER/REPACK-only behavior: {}",
            summary.upgrade_story
        );
        assert!(
            summary.upgrade_story.contains("rank competing releases"),
            "single-stage Simple profile must explain search/grab ranking: {}",
            summary.upgrade_story
        );
    }
}
