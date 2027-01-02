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
    effective_quality_rank, is_cutoff_allowed, simple_stage_group_for_profile,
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
    input.default_label = match input.default_label.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(lbl) => {
            if lbl.chars().count() > 64 || lbl.chars().any(char::is_control) {
                return Err(CoreError::validation(
                    "Default version label must be at most 64 non-control characters",
                    Some("default_label"),
                ));
            }
            Some(lbl.to_string())
        }
    };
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
        let cfg = input
            .simple_config
            .get_or_insert_with(SimpleProfileConfig::default);
        cfg.enabled = true;
        validate_and_normalize_simple_config(cfg)?;
        let media_type = input.media_type.as_str();
        for tier in &mut input.qualities {
            tier.group = simple_stage_group_for_profile(media_type, Some(cfg), &tier.name)
                .map(str::to_string);
        }
        input.qualities.sort_by_key(|tier| {
            CANONICAL_QUALITIES
                .iter()
                .position(|c| c.eq_ignore_ascii_case(&tier.name))
                .unwrap_or(CANONICAL_QUALITIES.len())
        });
    } else {
        input.simple_config = None;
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
    cfg.archetype = cfg.archetype.trim().to_ascii_lowercase();
    if !matches!(
        cfg.archetype.as_str(),
        "movie" | "anime_movie" | "tv_weekly" | "tv_daily" | "anime_series" | "kids_family"
    ) {
        return Err(CoreError::validation(
            "simple_config.archetype must be 'movie', 'anime_movie', 'tv_weekly', 'tv_daily', 'anime_series', or 'kids_family'",
            Some("simple_config.archetype"),
        ));
    }
    cfg.size_strategy = cfg.size_strategy.trim().to_ascii_lowercase();
    if !matches!(
        cfg.size_strategy.as_str(),
        "trash" | "balanced" | "compact" | "relaxed" | "inherit"
    ) {
        return Err(CoreError::validation(
            "simple_config.size_strategy must be 'trash', 'balanced', 'compact', 'relaxed', or 'inherit'",
            Some("simple_config.size_strategy"),
        ));
    }
    cfg.preference_upgrade_mode = cfg.preference_upgrade_mode.trim().to_ascii_lowercase();
    if !matches!(
        cfg.preference_upgrade_mode.as_str(),
        "major_improvements" | "tiebreak_only"
    ) {
        return Err(CoreError::validation(
            "simple_config.preference_upgrade_mode must be 'major_improvements' or 'tiebreak_only'",
            Some("simple_config.preference_upgrade_mode"),
        ));
    }
    cfg.codec = cfg.codec.trim().to_ascii_lowercase();
    if !matches!(
        cfg.codec.as_str(),
        "smart" | "any" | "h264" | "h265" | "h264_only"
    ) {
        return Err(CoreError::validation(
            "simple_config.codec must be 'smart', 'any', 'h264', 'h265', or 'h264_only'",
            Some("simple_config.codec"),
        ));
    }
    cfg.hdr_mode = cfg.hdr_mode.trim().to_ascii_lowercase();
    if !matches!(
        cfg.hdr_mode.as_str(),
        "prefer_dv_hdr10_fallback" | "prefer_any_hdr" | "neutral" | "sdr_only"
    ) {
        return Err(CoreError::validation(
            "simple_config.hdr_mode must be 'prefer_dv_hdr10_fallback', 'prefer_any_hdr', 'neutral', or 'sdr_only'",
            Some("simple_config.hdr_mode"),
        ));
    }
    cfg.audio_mode = cfg.audio_mode.trim().to_ascii_lowercase();
    if !matches!(
        cfg.audio_mode.as_str(),
        "any" | "streaming_surround" | "home_theater_lossless" | "stereo_safe"
    ) {
        return Err(CoreError::validation(
            "simple_config.audio_mode must be 'any', 'streaming_surround', 'home_theater_lossless', or 'stereo_safe'",
            Some("simple_config.audio_mode"),
        ));
    }
    cfg.primary_language = cfg.primary_language.trim().to_string();
    if cfg.primary_language.is_empty()
        || cfg.primary_language.len() > 64
        || cfg.primary_language.chars().any(char::is_control)
    {
        return Err(CoreError::validation(
            "simple_config.primary_language must be between 1 and 64 characters without control characters",
            Some("simple_config.primary_language"),
        ));
    }
    if let Some(canon) = marquee_domain::quality::normalize_language_code_or_name(&cfg.primary_language) {
        cfg.primary_language = canon.to_string();
    }
    cfg.foreign_audio_policy = cfg.foreign_audio_policy.trim().to_ascii_lowercase();
    if !matches!(
        cfg.foreign_audio_policy.as_str(),
        "original_with_subs" | "prefer_dub" | "require_primary" | "any"
    ) {
        return Err(CoreError::validation(
            "simple_config.foreign_audio_policy must be 'original_with_subs', 'prefer_dub', 'require_primary', or 'any'",
            Some("simple_config.foreign_audio_policy"),
        ));
    }
    cfg.edition_preference = cfg.edition_preference.trim().to_ascii_lowercase();
    if !matches!(
        cfg.edition_preference.as_str(),
        "any" | "prefer_special" | "prefer_theatrical"
    ) {
        return Err(CoreError::validation(
            "simple_config.edition_preference must be 'any', 'prefer_special', or 'prefer_theatrical'",
            Some("simple_config.edition_preference"),
        ));
    }
    cfg.anime_preset = cfg
        .anime_preset
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    if let Some(ref preset) = cfg.anime_preset
        && !matches!(
            preset.as_str(),
            "subbed_fast" | "dual_audio" | "dub_only" | "archival_bd"
        )
    {
        return Err(CoreError::validation(
            "simple_config.anime_preset must be 'subbed_fast', 'dual_audio', 'dub_only', or 'archival_bd'",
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
