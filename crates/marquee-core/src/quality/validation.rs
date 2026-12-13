use std::collections::{BTreeMap, BTreeSet};

use marquee_db::entities::{custom_formats, tags};
use marquee_domain::quality::{
    QualityTierConfig, SimpleProfileConfig, apply_simple_stage_groups, effective_quality_rank,
    release_profiles as rp_domain,
};
use marquee_domain::{CustomFormatId, ProfileMode, TagId};
use marquee_integrations::http::validate_base_url;
use marquee_integrations::quality_sync::CatalogKind;
use sea_orm::{ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter};

use super::types::{
    SaveCustomFormatInput, SaveDelayProfileInput, SaveProfileSyncSourceInput,
    SaveQualityProfileInput, SaveReleaseProfileInput,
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

    let mut seen_tiers = BTreeSet::new();
    let mut clean_qualities = Vec::with_capacity(input.qualities.len());
    for mut tier in input.qualities {
        tier.name = tier.name.trim().to_string();
        if tier.name.is_empty() || tier.name.len() > 64 {
            return Err(CoreError::validation(
                "Quality tier name must be between 1 and 64 characters",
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
        tier.group = tier
            .group
            .as_deref()
            .map(str::trim)
            .filter(|g| !g.is_empty())
            .map(|g| {
                if g.len() > 64 {
                    Err(CoreError::validation(
                        "Quality group name must not exceed 64 characters",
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

    if effective_quality_rank(&input.qualities, &input.cutoff_quality).is_none() {
        return Err(CoreError::validation(
            "cutoff_quality must match one of the configured quality tiers or groups",
            Some("cutoff_quality"),
        ));
    }

    if input.mode == ProfileMode::Simple {
        apply_simple_stage_groups(input.media_type.as_str(), &mut input.qualities);
        let cfg = input.simple_config.get_or_insert_with(SimpleProfileConfig::default);
        cfg.enabled = true;
        validate_simple_config(cfg)?;
    } else {
        input.simple_config = None;
    }

    Ok(input)
}

pub(super) fn validate_simple_config(cfg: &SimpleProfileConfig) -> Result<(), CoreError> {
    if !matches!(
        cfg.codec.trim().to_ascii_lowercase().as_str(),
        "any" | "h264" | "h265" | "h264_only"
    ) {
        return Err(CoreError::validation(
            "simple_config.codec must be 'any', 'h264', 'h265', or 'h264_only'",
            Some("simple_config.codec"),
        ));
    }
    if !matches!(
        cfg.language.trim().to_ascii_lowercase().as_str(),
        "english_prefer" | "english_only" | "original" | "any"
    ) {
        return Err(CoreError::validation(
            "simple_config.language must be 'english_prefer', 'english_only', 'original', or 'any'",
            Some("simple_config.language"),
        ));
    }
    if let Some(ref preset) = cfg.anime_preset
        && !preset.trim().is_empty()
        && !matches!(
            preset.trim().to_ascii_lowercase().as_str(),
            "subbed_fast" | "dual_audio" | "archival_bd"
        )
    {
        return Err(CoreError::validation(
            "simple_config.anime_preset must be 'subbed_fast', 'dual_audio', or 'archival_bd'",
            Some("simple_config.anime_preset"),
        ));
    }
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
        if let (Some(mn), Some(mx)) = (tier.min_mb_per_min, tier.max_mb_per_min)
            && mx < mn
        {
            tier.max_mb_per_min = None;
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

    for cond in &mut input.conditions {
        cond.name = cond.name.trim().to_string();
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
        let kind = marquee_domain::quality::compiled::ConditionKind::from_str_lossy(
            &cond.condition_type,
        );
        if kind.uses_regex() {
            let compiled = marquee_domain::quality::compiled::CompiledPattern::compile_case_insensitive(
                &cond.pattern,
            );
            if let Some(err) = compiled.error() {
                return Err(CoreError::validation(
                    format!("Invalid custom format regex pattern: {err}"),
                    Some("conditions"),
                ));
            }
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
    input.required = rp_domain::normalize_terms(&input.required);
    input.ignored = rp_domain::normalize_terms(&input.ignored);
    for term in &input.required {
        rp_domain::validate_term(term)
            .map_err(|msg| CoreError::validation(msg, Some("required")))?;
    }
    for term in &input.ignored {
        rp_domain::validate_term(term)
            .map_err(|msg| CoreError::validation(msg, Some("ignored")))?;
    }
    input.tag_ids = dedup_tag_ids(input.tag_ids);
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
    input.tag_ids = dedup_tag_ids(input.tag_ids);
    Ok(input)
}

pub(super) fn validate_sync_source_input(
    mut input: SaveProfileSyncSourceInput,
) -> Result<SaveProfileSyncSourceInput, CoreError> {
    input.name = input.name.trim().to_string();
    if input.name.is_empty() || input.name.len() > 128 {
        return Err(CoreError::validation(
            "Sync source name must be between 1 and 128 characters",
            Some("name"),
        ));
    }
    let kind = CatalogKind::parse(&input.kind)
        .map_err(|e| CoreError::validation(e.to_string(), Some("kind")))?;
    input.kind = kind.as_str().to_string();

    let trimmed_url = input.repo_url.trim();
    if trimmed_url.is_empty() || trimmed_url.len() > 512 {
        return Err(CoreError::validation(
            "repo_url must be between 1 and 512 characters",
            Some("repo_url"),
        ));
    }
    input.repo_url = validate_base_url(trimmed_url, trimmed_url)
        .map_err(|e| CoreError::validation(e.to_string(), Some("repo_url")))?;
    if let Ok(parsed) = url::Url::parse(&input.repo_url)
        && (!parsed.username().is_empty() || parsed.password().is_some())
    {
        return Err(CoreError::validation(
            "repo_url must not contain embedded credentials",
            Some("repo_url"),
        ));
    }
    if input.repo_url.len() > 512 {
        return Err(CoreError::validation(
            "Normalized repo_url exceeds 512 characters",
            Some("repo_url"),
        ));
    }

    input.branch = input.branch.trim().to_string();
    if input.branch.is_empty() || input.branch.len() > 64 {
        return Err(CoreError::validation(
            "branch must be between 1 and 64 characters",
            Some("branch"),
        ));
    }

    let media = match input.media_type.trim().to_ascii_lowercase().as_str() {
        "movie" | "movies" => "movie",
        "series" | "tv" => "series",
        "anime" => "anime",
        _ => {
            return Err(CoreError::validation(
                "media_type must be 'movie', 'series', or 'anime'",
                Some("media_type"),
            ));
        }
    };
    input.media_type = media.to_string();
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
    let count = tags::Entity::find()
        .filter(tags::Column::Id.is_in(raw.clone()))
        .all(tx)
        .await?
        .len();
    if count != raw.len() {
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
    let found = custom_formats::Entity::find()
        .filter(custom_formats::Column::Id.is_in(raw.clone()))
        .all(tx)
        .await?
        .len();
    if found != raw.len() {
        return Err(CoreError::validation(
            "One or more referenced custom_format_id entries do not exist",
            Some("format_scores"),
        ));
    }
    Ok(())
}

