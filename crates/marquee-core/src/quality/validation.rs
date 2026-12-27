//! Input normalization, validation, and foreign-key checks for `QualityService` mutations.
//!
//! Owns validation of quality profiles (contiguous groups, cutoff allowlist, Simple mode config),
//! custom formats, release/delay profiles, sync source URLs, and referenced tag/CF existence.
//! Does *not* own DB persistence (`quality::{profiles,custom_formats,release_profiles,delay_profiles}`).
//! Invariants: pure input checks run before `write_tx`; FK existence checks execute inside `tx`.

use std::collections::{BTreeMap, BTreeSet};

use marquee_db::entities::{custom_formats, tags};
use marquee_domain::quality::{
    CANONICAL_QUALITIES, QualityTierConfig, SimpleProfileConfig, effective_cutoff_quality_name,
    effective_quality_rank, is_cutoff_allowed, release_profiles as rp_domain,
    simple_stage_group_for_tier,
};
use marquee_domain::{CustomFormatId, ProfileMode, TagId};
use sea_orm::{ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter};

use super::types::{
    SaveCustomFormatInput, SaveDelayProfileInput, SaveQualityProfileInput, SaveReleaseProfileInput,
};
use super::MAX_DELAY_MINS;
use crate::error::CoreError;

pub(super) fn validate_profile_input(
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
        return Err(CoreError::validation("qualities cannot exceed 64 entries", Some("qualities")));
    }
    if input.format_scores.len() > 500 {
        return Err(CoreError::validation("format_scores cannot exceed 500 entries", Some("format_scores")));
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
            tier.group =
                simple_stage_group_for_tier(media_type, &tier.name).map(str::to_string);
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
        let cfg = input.simple_config.get_or_insert_with(SimpleProfileConfig::default);
        cfg.enabled = true;
        validate_and_normalize_simple_config(cfg)?;
    } else {
        input.simple_config = None;
    }

    Ok(input)
}

pub(super) fn validate_contiguous_groups(qualities: &[QualityTierConfig]) -> Result<(), CoreError> {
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

const MAX_SIMPLE_GROUP_CHIPS: usize = 64;
const MAX_SIMPLE_GROUP_CHIP_LEN: usize = 64;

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

pub(super) fn validate_and_normalize_simple_config(
    cfg: &mut SimpleProfileConfig,
) -> Result<(), CoreError> {
    cfg.codec = cfg.codec.trim().to_ascii_lowercase();
    if !matches!(
        cfg.codec.as_str(),
        "any" | "h264" | "h265" | "h264_only"
    ) {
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

pub(super) fn serialize_simple_config(
    cfg: Option<&SimpleProfileConfig>,
) -> Result<Option<String>, CoreError> {
    cfg.map(serde_json::to_string)
        .transpose()
        .map_err(|e| CoreError::Internal(e.into()))
}

pub(super) fn sanitize_tiers(raw: Vec<QualityTierConfig>) -> Vec<QualityTierConfig> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(raw.len());
    for mut tier in raw {
        tier.name = tier.name.trim().to_string();
        if tier.name.is_empty() || !seen.insert(tier.name.to_ascii_lowercase()) {
            continue;
        }
        tier.min_mb_per_min = tier.min_mb_per_min.filter(|v| v.is_finite() && *v >= 0.0);
        tier.max_mb_per_min = tier.max_mb_per_min.filter(|v| v.is_finite() && *v >= 0.0);
        tier.preferred_mb_per_min = tier.preferred_mb_per_min.filter(|v| v.is_finite() && *v >= 0.0);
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
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(64).collect());
        out.push(tier);
    }
    out
}

pub(super) fn validate_custom_format_input(
    mut input: SaveCustomFormatInput,
) -> Result<SaveCustomFormatInput, CoreError> {
    input.name = input.name.trim().to_string();
    if input.name.is_empty() || input.name.len() > 128 {
        return Err(CoreError::validation(
            "Custom format name must be between 1 and 128 characters",
            Some("name"),
        ));
    }
    input.description = input
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if input
        .description
        .as_deref()
        .is_some_and(|d| d.chars().count() > 2_048)
    {
        return Err(CoreError::validation(
            "Custom format description must not exceed 2048 characters",
            Some("description"),
        ));
    }

    if input.conditions.is_empty() || input.conditions.len() > 64 {
        return Err(CoreError::validation(
            "Custom format must define between 1 and 64 conditions",
            Some("conditions"),
        ));
    }

    for cond in &mut input.conditions {
        cond.name = cond.name.trim().to_string();
        if cond.name.chars().count() > 128 {
            return Err(CoreError::validation(
                "Custom format condition name must not exceed 128 characters",
                Some("conditions"),
            ));
        }
        cond.condition_type = cond.condition_type.trim().to_string();
        cond.pattern = cond.pattern.trim().to_string();
        if cond.condition_type.is_empty() {
            return Err(CoreError::validation(
                "Custom format condition_type cannot be empty",
                Some("conditions"),
            ));
        }
        if cond.pattern.is_empty() {
            return Err(CoreError::validation(
                "Custom format condition pattern cannot be empty",
                Some("conditions"),
            ));
        }
        if cond.pattern.len() > marquee_domain::quality::compiled::MAX_REGEX_PATTERN_BYTES {
            return Err(CoreError::validation(
                format!(
                    "Custom format condition pattern exceeds {} bytes",
                    marquee_domain::quality::compiled::MAX_REGEX_PATTERN_BYTES
                ),
                Some("conditions"),
            ));
        }
        use marquee_domain::quality::compiled::{
            CompiledPattern, ConditionKind, parse_release_type_spec, parse_size_spec,
            parse_year_spec,
        };
        let kind = ConditionKind::from_str_lossy(&cond.condition_type);
        match kind {
            ConditionKind::Other(unknown) => {
                return Err(CoreError::validation(
                    format!("Unsupported custom format condition_type '{unknown}'"),
                    Some("conditions"),
                ));
            }
            ConditionKind::Size if parse_size_spec(&cond.pattern).is_none() => {
                return Err(CoreError::validation(
                    format!("Invalid size specification pattern '{}'", cond.pattern),
                    Some("conditions"),
                ));
            }
            ConditionKind::Year if parse_year_spec(&cond.pattern).is_none() => {
                return Err(CoreError::validation(
                    format!("Invalid year specification pattern '{}'", cond.pattern),
                    Some("conditions"),
                ));
            }
            ConditionKind::ReleaseType if parse_release_type_spec(&cond.pattern).is_none() => {
                return Err(CoreError::validation(
                    format!(
                        "Invalid release_type specification pattern '{}' (expected single_episode, multi_episode, or season_pack)",
                        cond.pattern
                    ),
                    Some("conditions"),
                ));
            }
            _ if kind.uses_regex() => {
                let compiled = CompiledPattern::compile_case_insensitive(&cond.pattern);
                if let Some(err) = compiled.error() {
                    return Err(CoreError::validation(
                        format!("Invalid custom format regex pattern: {err}"),
                        Some("conditions"),
                    ));
                }
            }
            _ => {}
        }
    }
    Ok(input)
}

pub(super) fn validate_release_profile_input(
    mut input: SaveReleaseProfileInput,
) -> Result<SaveReleaseProfileInput, CoreError> {
    input.name = input.name.trim().to_string();
    if input.name.is_empty() || input.name.len() > 128 {
        return Err(CoreError::validation(
            "Release profile name must be between 1 and 128 characters",
            Some("name"),
        ));
    }
    if input.required.len() > 128 || input.ignored.len() > 128 {
        return Err(CoreError::validation(
            "Release profile terms cannot exceed 128 entries",
            Some("required"),
        ));
    }
    input.required = rp_domain::normalize_terms(&input.required);
    input.ignored = rp_domain::normalize_terms(&input.ignored);
    for term in &input.required {
        if rp_domain::parse_regex_literal(term).is_none() && term.chars().count() > 512 {
            return Err(CoreError::validation(
                "Release profile plain-text term cannot exceed 512 characters",
                Some("required"),
            ));
        }
        rp_domain::validate_term(term)
            .map_err(|msg| CoreError::validation(msg, Some("required")))?;
    }
    for term in &input.ignored {
        if rp_domain::parse_regex_literal(term).is_none() && term.chars().count() > 512 {
            return Err(CoreError::validation(
                "Release profile plain-text term cannot exceed 512 characters",
                Some("ignored"),
            ));
        }
        rp_domain::validate_term(term)
            .map_err(|msg| CoreError::validation(msg, Some("ignored")))?;
    }
    input.tag_ids = dedup_tag_ids(input.tag_ids);
    if input.tag_ids.len() > 128 {
        return Err(CoreError::validation("tag_ids cannot exceed 128 entries", Some("tag_ids")));
    }
    Ok(input)
}

pub(super) fn validate_delay_profile_input(
    mut input: SaveDelayProfileInput,
) -> Result<SaveDelayProfileInput, CoreError> {
    input.name = input.name.trim().to_string();
    if input.name.is_empty() || input.name.len() > 128 {
        return Err(CoreError::validation(
            "Delay profile name must be between 1 and 128 characters",
            Some("name"),
        ));
    }
    for (val, field) in [
        (input.usenet_delay_mins, "usenet_delay_mins"),
        (input.torrent_delay_mins, "torrent_delay_mins"),
        (input.fallback_protocol_delay_mins, "fallback_protocol_delay_mins"),
        (input.min_usenet_age_mins, "min_usenet_age_mins"),
    ] {
        if !(0..=MAX_DELAY_MINS).contains(&val) {
            return Err(CoreError::validation(
                format!("{field} must be between 0 and {MAX_DELAY_MINS} minutes"),
                Some(field),
            ));
        }
    }
    if !input.enable_usenet && !input.enable_torrent {
        return Err(CoreError::validation(
            "At least one protocol (enable_usenet or enable_torrent) must be enabled",
            Some("enable_usenet"),
        ));
    }
    if (input.preferred_protocol == super::types::PreferredProtocol::Usenet && !input.enable_usenet)
        || (input.preferred_protocol == super::types::PreferredProtocol::Torrent
            && !input.enable_torrent)
    {
        return Err(CoreError::validation(
            "preferred_protocol must be an enabled protocol",
            Some("preferred_protocol"),
        ));
    }
    input.tag_ids = dedup_tag_ids(input.tag_ids);
    if input.tag_ids.len() > 128 {
        return Err(CoreError::validation("tag_ids cannot exceed 128 entries", Some("tag_ids")));
    }
    if input.is_default {
        if input.media_type == marquee_domain::RuleMediaScope::Any && !input.enabled {
            return Err(CoreError::validation(
                "The global 'any' default delay profile must remain enabled",
                Some("enabled"),
            ));
        }
        if !input.tag_ids.is_empty() {
            return Err(CoreError::validation(
                "Default delay profiles cannot be scoped to tags",
                Some("tag_ids"),
            ));
        }
    }
    Ok(input)
}

pub(super) fn dedup_tag_ids(raw: Vec<TagId>) -> Vec<TagId> {
    raw.into_iter()
        .map(TagId::as_i64)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(TagId::new)
        .collect()
}

pub(super) async fn verify_tags_exist(tx: &DatabaseTransaction, tag_ids: &[TagId]) -> Result<(), CoreError> {
    if tag_ids.is_empty() {
        return Ok(());
    }
    let raw: Vec<i64> = tag_ids.iter().map(|t| t.as_i64()).collect();
    let mut found = 0usize;
    for chunk in raw.chunks(500) {
        found += tags::Entity::find()
            .filter(tags::Column::Id.is_in(chunk.to_vec()))
            .all(tx)
            .await?
            .len();
    }
    if found != raw.len() {
        return Err(CoreError::validation(
            "One or more referenced tag IDs do not exist",
            Some("tag_ids"),
        ));
    }
    Ok(())
}

pub(super) async fn verify_custom_formats_exist(
    tx: &DatabaseTransaction,
    scores: &BTreeMap<CustomFormatId, i32>,
) -> Result<(), CoreError> {
    if scores.is_empty() {
        return Ok(());
    }
    let raw: Vec<i64> = scores.keys().map(|id| id.as_i64()).collect();
    let mut found = 0usize;
    for chunk in raw.chunks(500) {
        found += custom_formats::Entity::find()
            .filter(custom_formats::Column::Id.is_in(chunk.to_vec()))
            .all(tx)
            .await?
            .len();
    }
    if found != raw.len() {
        return Err(CoreError::validation(
            "One or more referenced custom_format_id entries do not exist",
            Some("format_scores"),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use marquee_domain::VirtualMediaType;

    fn tier(name: &str, allowed: bool, group: Option<&str>) -> QualityTierConfig {
        QualityTierConfig {
            name: name.to_string(),
            allowed,
            min_mb_per_min: None,
            max_mb_per_min: None,
            preferred_mb_per_min: None,
            group: group.map(str::to_string),
        }
    }

    #[test]
    fn simple_profile_preserves_per_tier_toggles_and_normalizes_group_chips() {
        let input = SaveQualityProfileInput {
            name: "WEBDL Only".to_string(),
            media_type: VirtualMediaType::Movie,
            language: "any".to_string(),
            mode: ProfileMode::Simple,
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: vec![
                tier("WEBDL-1080p", true, Some("WEB 1080p")),
                tier("WEBRip-1080p", false, Some("WEB 1080p")),
            ],
            format_scores: BTreeMap::new(),
            simple_config: Some(SimpleProfileConfig {
                prefer_groups: vec![
                    "  FLUX ".to_string(),
                    "flux".to_string(),
                    "".to_string(),
                    "NTb".to_string(),
                ],
                avoid_groups: vec![" YTS ".to_string(), "yts".to_string()],
                anime_preset: Some("   ".to_string()),
                ..SimpleProfileConfig::default()
            }),
        };

        let clean = validate_profile_input(input).unwrap();
        assert!(clean.qualities[0].allowed);
        assert!(
            !clean.qualities[1].allowed,
            "validation must preserve user-unchecked WEBRip-1080p"
        );
        let cfg = clean.simple_config.unwrap();
        assert_eq!(cfg.prefer_groups, vec!["FLUX", "NTb"]);
        assert_eq!(cfg.avoid_groups, vec!["YTS"]);
        assert_eq!(cfg.anime_preset, None);
    }

    #[test]
    fn simple_profile_repairs_stale_hdtv_720p_group_and_out_of_order_tiers_while_preserving_allowed()
    {
        // Legacy pre-Wave-3 Movie Simple profile: HDTV-720p carried stale group "720p HD"
        // (separated by HDTV-1080p) and WEBRip-720p was appended at the end.
        let input = SaveQualityProfileInput {
            name: "Legacy Movie Simple".to_string(),
            media_type: VirtualMediaType::Movie,
            language: "any".to_string(),
            mode: ProfileMode::Simple,
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: vec![
                tier("WEBDL-1080p", true, Some("WEB 1080p")),
                tier("WEBRip-1080p", false, Some("WEB 1080p")),
                tier("Bluray-720p", true, Some("720p HD")),
                tier("WEBDL-720p", true, Some("720p HD")),
                tier("HDTV-1080p", false, None),
                tier("HDTV-720p", false, Some("720p HD")),
                tier("SD", false, None),
                tier("WEBRip-720p", false, Some("720p HD")),
            ],
            format_scores: BTreeMap::new(),
            simple_config: Some(SimpleProfileConfig::default()),
        };

        let clean = validate_profile_input(input).unwrap();
        let hdtv_720 = clean
            .qualities
            .iter()
            .find(|q| q.name == "HDTV-720p")
            .unwrap();
        assert_eq!(hdtv_720.group, None);
        let webrip_1080 = clean
            .qualities
            .iter()
            .find(|q| q.name == "WEBRip-1080p")
            .unwrap();
        assert!(!webrip_1080.allowed);
        let webrip_720 = clean
            .qualities
            .iter()
            .find(|q| q.name == "WEBRip-720p")
            .unwrap();
        assert!(!webrip_720.allowed);
        assert_eq!(webrip_720.group.as_deref(), Some("720p HD"));
    }

    #[test]
    fn rejects_non_contiguous_quality_groups() {
        let input = SaveQualityProfileInput {
            name: "Split Group".to_string(),
            media_type: VirtualMediaType::Movie,
            language: "any".to_string(),
            mode: ProfileMode::Advanced,
            upgrade_allowed: true,
            cutoff_quality: "Bluray-2160p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: vec![
                tier("Bluray-2160p", true, Some("Disc")),
                tier("WEBDL-2160p", true, None),
                tier("Bluray-1080p", true, Some("Disc")),
            ],
            format_scores: BTreeMap::new(),
            simple_config: None,
        };
        assert!(validate_profile_input(input).is_err());
    }

    #[test]
    fn simple_profile_snaps_disallowed_cutoff_and_advanced_rejects_it() {
        let simple_input = SaveQualityProfileInput {
            name: "1080p WEB Only".to_string(),
            media_type: VirtualMediaType::Movie,
            language: "any".to_string(),
            mode: ProfileMode::Simple,
            upgrade_allowed: true,
            cutoff_quality: "Bluray-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: vec![
                tier("Bluray-1080p", false, Some("Bluray 1080p")),
                tier("WEBDL-1080p", true, Some("WEB 1080p")),
                tier("WEBRip-1080p", true, Some("WEB 1080p")),
            ],
            format_scores: BTreeMap::new(),
            simple_config: Some(SimpleProfileConfig::default()),
        };
        let clean = validate_profile_input(simple_input).unwrap();
        assert_eq!(clean.cutoff_quality, "WEBDL-1080p");

        let adv_input = SaveQualityProfileInput {
            name: "Advanced Bad Cutoff".to_string(),
            media_type: VirtualMediaType::Movie,
            language: "any".to_string(),
            mode: ProfileMode::Advanced,
            upgrade_allowed: true,
            cutoff_quality: "Bluray-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: vec![
                tier("Bluray-1080p", false, None),
                tier("WEBDL-1080p", true, None),
            ],
            format_scores: BTreeMap::new(),
            simple_config: None,
        };
        assert!(validate_profile_input(adv_input).is_err());
    }
}

