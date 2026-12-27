//! Validation for custom formats, release profiles, delay profiles, and referenced FK IDs.
//!
//! Owns `validate_custom_format_input`, `validate_release_profile_input`,
//! `validate_delay_profile_input`, `dedup_tag_ids`, `verify_tags_exist`, and
//! `verify_custom_formats_exist`. Does *not* own quality profile validation (`validation::profiles`).
//! Invariants: caps release-profile term byte length before regex-literal parsing, rejects empty
//! canonical `IndexerFlag` tokens, and deduplicates IDs before `.count(tx)` FK checks.

use std::collections::{BTreeMap, BTreeSet};

use marquee_db::entities::{custom_formats, tags};
use marquee_domain::quality::compiled::{
    CompiledPattern, ConditionKind, MAX_REGEX_PATTERN_BYTES, canonicalize_flag_token,
    parse_release_type_spec, parse_size_spec, parse_year_spec,
};
use marquee_domain::quality::release_profiles as rp_domain;
use marquee_domain::{CustomFormatId, TagId};
use sea_orm::{ColumnTrait, DatabaseTransaction, EntityTrait, PaginatorTrait, QueryFilter};

use super::super::MAX_DELAY_MINS;
use super::super::types::{
    PreferredProtocol, SaveCustomFormatInput, SaveDelayProfileInput, SaveReleaseProfileInput,
};
use crate::error::CoreError;

const MAX_RELEASE_PROFILE_TERM_BYTES: usize = MAX_REGEX_PATTERN_BYTES + 16;

pub(in crate::quality) fn validate_custom_format_input(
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
        if cond.pattern.len() > MAX_REGEX_PATTERN_BYTES {
            return Err(CoreError::validation(
                format!("Custom format condition pattern exceeds {MAX_REGEX_PATTERN_BYTES} bytes"),
                Some("conditions"),
            ));
        }
        let kind = ConditionKind::from_str_lossy(&cond.condition_type);
        match kind {
            ConditionKind::Other(unknown) => {
                return Err(CoreError::validation(
                    format!("Unsupported custom format condition_type '{unknown}'"),
                    Some("conditions"),
                ));
            }
            ConditionKind::IndexerFlag if canonicalize_flag_token(&cond.pattern).is_empty() => {
                return Err(CoreError::validation(
                    format!("Invalid indexer_flag pattern '{}'", cond.pattern),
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

fn validate_release_profile_terms(terms: &[String], field: &str) -> Result<(), CoreError> {
    for term in terms {
        if term.len() > MAX_RELEASE_PROFILE_TERM_BYTES {
            return Err(CoreError::validation(
                format!("Release profile term exceeds {MAX_RELEASE_PROFILE_TERM_BYTES} bytes"),
                Some(field),
            ));
        }
        if rp_domain::parse_regex_literal(term).is_none() && term.chars().count() > 512 {
            return Err(CoreError::validation(
                "Release profile plain-text term cannot exceed 512 characters",
                Some(field),
            ));
        }
        rp_domain::validate_term(term).map_err(|msg| CoreError::validation(msg, Some(field)))?;
    }
    Ok(())
}

pub(in crate::quality) fn validate_release_profile_input(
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
    validate_release_profile_terms(&input.required, "required")?;
    validate_release_profile_terms(&input.ignored, "ignored")?;
    input.tag_ids = dedup_tag_ids(input.tag_ids);
    if input.tag_ids.len() > 128 {
        return Err(CoreError::validation(
            "tag_ids cannot exceed 128 entries",
            Some("tag_ids"),
        ));
    }
    Ok(input)
}

pub(in crate::quality) fn validate_delay_profile_input(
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
        (
            input.fallback_protocol_delay_mins,
            "fallback_protocol_delay_mins",
        ),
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
    if (input.preferred_protocol == PreferredProtocol::Usenet && !input.enable_usenet)
        || (input.preferred_protocol == PreferredProtocol::Torrent && !input.enable_torrent)
    {
        return Err(CoreError::validation(
            "preferred_protocol must be an enabled protocol",
            Some("preferred_protocol"),
        ));
    }
    input.tag_ids = dedup_tag_ids(input.tag_ids);
    if input.tag_ids.len() > 128 {
        return Err(CoreError::validation(
            "tag_ids cannot exceed 128 entries",
            Some("tag_ids"),
        ));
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

pub(in crate::quality) fn dedup_tag_ids(raw: Vec<TagId>) -> Vec<TagId> {
    raw.into_iter()
        .map(TagId::as_i64)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(TagId::new)
        .collect()
}

pub(in crate::quality) async fn verify_tags_exist(
    tx: &DatabaseTransaction,
    tag_ids: &[TagId],
) -> Result<(), CoreError> {
    if tag_ids.is_empty() {
        return Ok(());
    }
    let unique: Vec<i64> = tag_ids
        .iter()
        .map(|t| t.as_i64())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut found = 0u64;
    for chunk in unique.chunks(500) {
        found += tags::Entity::find()
            .filter(tags::Column::Id.is_in(chunk.to_vec()))
            .count(tx)
            .await?;
    }
    if found != unique.len() as u64 {
        return Err(CoreError::validation(
            "One or more referenced tag IDs do not exist",
            Some("tag_ids"),
        ));
    }
    Ok(())
}

pub(in crate::quality) async fn verify_custom_formats_exist(
    tx: &DatabaseTransaction,
    scores: &BTreeMap<CustomFormatId, i32>,
) -> Result<(), CoreError> {
    if scores.is_empty() {
        return Ok(());
    }
    let unique: Vec<i64> = scores
        .keys()
        .map(|id| id.as_i64())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut found = 0u64;
    for chunk in unique.chunks(500) {
        found += custom_formats::Entity::find()
            .filter(custom_formats::Column::Id.is_in(chunk.to_vec()))
            .count(tx)
            .await?;
    }
    if found != unique.len() as u64 {
        return Err(CoreError::validation(
            "One or more referenced custom_format_id entries do not exist",
            Some("format_scores"),
        ));
    }
    Ok(())
}
