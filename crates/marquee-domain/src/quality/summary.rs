use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::categories::quality_display_label;
use super::types::{CustomFormat, QualityProfile, QualityTierConfig};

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
        if simple_cfg.prefer_hdr {
            preferred.push((200, "HDR".to_string()));
        }
        if simple_cfg.prefer_surround {
            preferred.push((150, "Surround / Atmos".to_string()));
        }
        match simple_cfg.codec.as_str() {
            "h264" => preferred.push((150, "H.264".to_string())),
            "h265" => preferred.push((150, "H.265 / HEVC".to_string())),
            "h264_only" => {
                preferred.push((150, "H.264".to_string()));
                hard_blocked.push((-10000, "H.265 / HEVC".to_string()));
            }
            _ => {}
        }
        if simple_cfg.avoid_incompatible {
            hard_blocked.push((-10000, "AV1 & DV-only".to_string()));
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
        if simple_cfg.language.eq_ignore_ascii_case("english_only") {
            hard_blocked.push((-10000, "Foreign-only releases".to_string()));
        } else if simple_cfg.language.eq_ignore_ascii_case("original") {
            preferred.push((150, "Original Language / Dual Audio".to_string()));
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
                "archival_bd" => preferred.push((250, "10-bit & Archival BD".to_string())),
                "subbed_fast" => preferred.push((100, "10-bit Subbed".to_string())),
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
        let highest = quality_display_label(&allowed[0].name);
        let entry = quality_display_label(&allowed[allowed.len() - 1].name);
        let target = allowed
            .iter()
            .find(|q| {
                q.name.eq_ignore_ascii_case(&profile.cutoff_quality)
                    || q.group
                        .as_deref()
                        .map(str::trim)
                        .is_some_and(|g| g.eq_ignore_ascii_case(&profile.cutoff_quality))
            })
            .map(|q| {
                q.group
                    .as_deref()
                    .map(str::trim)
                    .filter(|g| !g.is_empty() && g.eq_ignore_ascii_case(&profile.cutoff_quality))
                    .map(str::to_string)
                    .unwrap_or_else(|| quality_display_label(&q.name))
            })
            .unwrap_or_else(|| highest.clone());
        if entry == target && allowed.len() > 1 && profile.effective_cutoff_format_score() > 0 {
            format!(
                "Score-driven upgrades: accepts releases up to {highest} and automatically upgrades whenever a better-matching release appears."
            )
        } else if entry == target {
            format!(
                "Grabs {target} and upgrades if a better-matching release (e.g. better audio, HDR, or trusted group) appears."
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
