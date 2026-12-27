//! Quality profile validation, contiguous group checks, Simple-mode normalization, and tier hygiene.
//!
//! Owns `validate_profile_input`, `validate_contiguous_groups`, `validate_and_normalize_simple_config`,
//! `serialize_simple_config`, and `sanitize_tiers`. Does *not* own custom format, release/delay
//! profile, or DB FK checks (`validation::rules`).
//! Invariants: strips control characters from tier/group names in `sanitize_tiers` and rejects
//! non-contiguous groups and disallowed cutoffs in Advanced mode.

use std::collections::BTreeSet;

use marquee_domain::ProfileMode;
use marquee_domain::quality::{
    CANONICAL_QUALITIES, QualityTierConfig, SimpleProfileConfig, effective_cutoff_quality_name,
    effective_quality_rank, is_cutoff_allowed, simple_stage_group_for_tier,
};

use super::super::types::SaveQualityProfileInput;
use crate::error::CoreError;

const MAX_SIMPLE_GROUP_CHIPS: usize = 64;
const MAX_SIMPLE_GROUP_CHIP_LEN: usize = 64;

pub(in crate::quality) fn validate_profile_input(
    mut input: SaveQualityProfileInput,
) -> Result<SaveQualityProfileInput, CoreError> {
    input.name = input.name.trim().to_string();
    if input.name.is_empty() || input.name.len() > 128 {
        return Err(CoreError::validation(
            "Quality profile name must be between 1 and 128 characters",
            Some("name"),
        ));
    }
    input.language = {
        let trimmed = input.language.trim();
        if trimmed.is_empty() {
            "any".to_string()
        } else if trimmed.len() > 64 || trimmed.chars().any(char::is_control) {
            return Err(CoreError::validation(
                "Profile language must not exceed 64 characters",
                Some("language"),
            ));
        } else {
            trimmed.to_string()
        }
    };
    input.cutoff_quality = input.cutoff_quality.trim().to_string();
    if input.cutoff_quality.is_empty() || input.cutoff_quality.len() > 64 {
        return Err(CoreError::validation(
            "cutoff_quality must be between 1 and 64 characters",
            Some("cutoff_quality"),
        ));
    }
    if input.min_upgrade_increment < 1 {
        return Err(CoreError::validation(
            "min_upgrade_increment must be at least 1",
            Some("min_upgrade_increment"),
        ));
    }

    if input.qualities.len() > 64 {
        return Err(CoreError::validation(
            "qualities cannot exceed 64 entries",
            Some("qualities"),
        ));
    }
    if input.format_scores.len() > 500 {
        return Err(CoreError::validation(
            "format_scores cannot exceed 500 entries",
            Some("format_scores"),
        ));
    }
    let mut seen_tiers = BTreeSet::new();
    let mut clean_qualities = Vec::with_capacity(input.qualities.len());
    for mut tier in input.qualities {
        tier.name = tier.name.trim().to_string();
        if tier.name.is_empty() || tier.name.len() > 64 || tier.name.chars().any(char::is_control) {
            return Err(CoreError::validation(
                "Quality tier name must be between 1 and 64 characters without control characters",
                Some("qualities"),
            ));
        }
        if !CANONICAL_QUALITIES
            .iter()
            .any(|c| c.eq_ignore_ascii_case(&tier.name))
        {
            return Err(CoreError::validation(
                format!("Unknown quality tier '{}'", tier.name),
                Some("qualities"),
            ));
        }
        if !seen_tiers.insert(tier.name.to_ascii_lowercase()) {
            return Err(CoreError::validation(
                format!("Duplicate quality tier '{}'", tier.name),
                Some("qualities"),
            ));
        }
        if let Some(min) = tier.min_mb_per_min
            && (!min.is_finite() || min < 0.0)
        {
            return Err(CoreError::validation(
                "Quality tier min_mb_per_min must be finite and >= 0",
                Some("qualities"),
            ));
        }
        if let Some(max) = tier.max_mb_per_min {
            if !max.is_finite() || max < 0.0 {
                return Err(CoreError::validation(
                    "Quality tier max_mb_per_min must be finite and >= 0",
                    Some("qualities"),
                ));
            }
            if let Some(min) = tier.min_mb_per_min
                && max < min
            {
                return Err(CoreError::validation(
                    "Quality tier max_mb_per_min must be >= min_mb_per_min",
                    Some("qualities"),
                ));
            }
        }
        if let Some(pref) = tier.preferred_mb_per_min {
            if !pref.is_finite() || pref < 0.0 {
                return Err(CoreError::validation(
                    "Quality tier preferred_mb_per_min must be finite and >= 0",
                    Some("qualities"),
                ));
            }
            if let Some(min) = tier.min_mb_per_min
                && pref < min
            {
                return Err(CoreError::validation(
                    "Quality tier preferred_mb_per_min must be >= min_mb_per_min",
                    Some("qualities"),
                ));
            }
            if let Some(max) = tier.max_mb_per_min
                && pref > max
            {
                return Err(CoreError::validation(
                    "Quality tier preferred_mb_per_min must be <= max_mb_per_min",
                    Some("qualities"),
                ));
            }
        }
        tier.group = tier
            .group
            .as_deref()
            .map(str::trim)
            .filter(|g| !g.is_empty())
            .map(|g| {
                if g.len() > 64 || g.chars().any(char::is_control) {
                    Err(CoreError::validation(
                        "Quality group name must not exceed 64 characters or contain control characters",
                        Some("qualities"),
                    ))
                } else {
                    Ok(g.to_string())
                }
            })
            .transpose()?;
        clean_qualities.push(tier);
    }
    input.qualities = clean_qualities;

    if input.mode == ProfileMode::Simple {
        let media_type = input.media_type.as_str();
        for tier in &mut input.qualities {
            tier.group = simple_stage_group_for_tier(media_type, &tier.name).map(str::to_string);
        }
        input.qualities.sort_by_key(|tier| {
            CANONICAL_QUALITIES
                .iter()
                .position(|c| c.eq_ignore_ascii_case(&tier.name))
                .unwrap_or(CANONICAL_QUALITIES.len())
        });
    }

    validate_contiguous_groups(&input.qualities)?;

    if effective_quality_rank(&input.qualities, &input.cutoff_quality).is_none() {
        return Err(CoreError::validation(
            "cutoff_quality must match one of the configured quality tiers or groups",
            Some("cutoff_quality"),
        ));
    }

    if !is_cutoff_allowed(&input.qualities, &input.cutoff_quality) {
        match effective_cutoff_quality_name(&input.qualities, &input.cutoff_quality)
            .map(str::to_string)
        {
            Some(resolved) if input.mode == ProfileMode::Simple => {
                input.cutoff_quality = resolved;
            }
            _ => {
                return Err(CoreError::validation(
                    "cutoff_quality must match an allowed quality tier or group",
                    Some("cutoff_quality"),
                ));
            }
        }
    }

    if input.mode == ProfileMode::Simple {
        let cfg = input
            .simple_config
            .get_or_insert_with(SimpleProfileConfig::default);
        cfg.enabled = true;
        validate_and_normalize_simple_config(cfg)?;
    } else {
        input.simple_config = None;
    }

    Ok(input)
}

pub(in crate::quality) fn validate_contiguous_groups(qualities: &[QualityTierConfig]) -> Result<(), CoreError> {
    let mut closed_groups: BTreeSet<String> = BTreeSet::new();
    let mut current_group: Option<String> = None;

    for tier in qualities {
        match tier
            .group
            .as_deref()
            .map(str::trim)
            .filter(|g| !g.is_empty())
        {
            Some(group_raw) => {
                let norm = group_raw.to_ascii_lowercase();
                if current_group.as_deref() != Some(norm.as_str()) {
                    if closed_groups.contains(&norm) {
                        return Err(CoreError::validation(
                            format!(
                                "Quality group '{group_raw}' must only contain adjacent/contiguous tiers"
                            ),
                            Some("qualities"),
                        ));
                    }
                    if let Some(prev) = current_group.take() {
                        closed_groups.insert(prev);
                    }
                    current_group = Some(norm);
                }
            }
            None => {
                if let Some(prev) = current_group.take() {
                    closed_groups.insert(prev);
                }
            }
        }
    }
    Ok(())
}

fn normalize_group_chips(raw: Vec<String>, field: &str) -> Result<Vec<String>, CoreError> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for entry in raw {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.chars().count() > MAX_SIMPLE_GROUP_CHIP_LEN {
            return Err(CoreError::validation(
                format!(
                    "{field} entry '{trimmed}' exceeds maximum length of {MAX_SIMPLE_GROUP_CHIP_LEN} characters"
                ),
                Some(field),
            ));
        }
        if seen.insert(trimmed.to_ascii_lowercase()) {
            out.push(trimmed.to_string());
        }
        if out.len() > MAX_SIMPLE_GROUP_CHIPS {
            return Err(CoreError::validation(
                format!("{field} must contain at most {MAX_SIMPLE_GROUP_CHIPS} entries"),
                Some(field),
            ));
        }
    }
    Ok(out)
}

pub(in crate::quality) fn validate_and_normalize_simple_config(
    cfg: &mut SimpleProfileConfig,
) -> Result<(), CoreError> {
    cfg.codec = cfg.codec.trim().to_ascii_lowercase();
    if !matches!(cfg.codec.as_str(), "any" | "h264" | "h265" | "h264_only") {
        return Err(CoreError::validation(
            "simple_config.codec must be 'any', 'h264', 'h265', or 'h264_only'",
            Some("simple_config.codec"),
        ));
    }
    cfg.language = cfg.language.trim().to_ascii_lowercase();
    if !matches!(
        cfg.language.as_str(),
        "english_prefer" | "english_only" | "original" | "any"
    ) {
        return Err(CoreError::validation(
            "simple_config.language must be 'english_prefer', 'english_only', 'original', or 'any'",
            Some("simple_config.language"),
        ));
    }
    cfg.anime_preset = cfg
        .anime_preset
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    if let Some(ref preset) = cfg.anime_preset
        && !matches!(preset.as_str(), "subbed_fast" | "dual_audio" | "archival_bd")
    {
        return Err(CoreError::validation(
            "simple_config.anime_preset must be 'subbed_fast', 'dual_audio', or 'archival_bd'",
            Some("simple_config.anime_preset"),
        ));
    }
    cfg.prefer_groups = normalize_group_chips(
        std::mem::take(&mut cfg.prefer_groups),
        "simple_config.prefer_groups",
    )?;
    cfg.avoid_groups = normalize_group_chips(
        std::mem::take(&mut cfg.avoid_groups),
        "simple_config.avoid_groups",
    )?;
    Ok(())
}

pub(in crate::quality) fn serialize_simple_config(
    cfg: Option<&SimpleProfileConfig>,
) -> Result<Option<String>, CoreError> {
    cfg.map(serde_json::to_string)
        .transpose()
        .map_err(|e| CoreError::Internal(e.into()))
}

fn strip_control_chars(raw: &str) -> String {
    raw.chars().filter(|c| !c.is_control()).collect()
}

pub(in crate::quality) fn sanitize_tiers(raw: Vec<QualityTierConfig>) -> Vec<QualityTierConfig> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(raw.len());
    for mut tier in raw {
        tier.name = strip_control_chars(tier.name.trim()).trim().to_string();
        if tier.name.is_empty() || !seen.insert(tier.name.to_ascii_lowercase()) {
            continue;
        }
        tier.min_mb_per_min = tier.min_mb_per_min.filter(|v| v.is_finite() && *v >= 0.0);
        tier.max_mb_per_min = tier.max_mb_per_min.filter(|v| v.is_finite() && *v >= 0.0);
        tier.preferred_mb_per_min = tier
            .preferred_mb_per_min
            .filter(|v| v.is_finite() && *v >= 0.0);
        if let (Some(mn), Some(mx)) = (tier.min_mb_per_min, tier.max_mb_per_min)
            && mx < mn
        {
            tier.max_mb_per_min = None;
        }
        if let Some(pref) = tier.preferred_mb_per_min {
            let mut clamped = pref;
            if let Some(mn) = tier.min_mb_per_min {
                clamped = clamped.max(mn);
            }
            if let Some(mx) = tier.max_mb_per_min {
                clamped = clamped.min(mx);
            }
            tier.preferred_mb_per_min = Some(clamped);
        }
        tier.group = tier
            .group
            .as_deref()
            .map(|s| strip_control_chars(s.trim()))
            .map(|s| s.trim().chars().take(64).collect::<String>())
            .filter(|s| !s.is_empty());
        out.push(tier);
    }
    out
}
