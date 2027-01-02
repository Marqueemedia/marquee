//! Transactional DB apply helpers for synced custom formats, quality profiles, and sync source outcomes.
//!
//! Owns `upsert_synced_custom_formats_in_tx`, `upsert_synced_profiles_in_tx`,
//! `collect_recompute_profile_ids_in_tx`, `record_sync_source_outcome_in_tx`, and shared
//! normalization/view helpers. Does *not* own read-side prefiltering (`sync::prefilter`)
//! or HTTP fetching (`marquee-integrations`).
//! Invariant: `collect_recompute_profile_ids_in_tx` chunks `IN (...)` queries by 500 and uses
//! `select_only` tuples for SQLite + PostgreSQL safety.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use chrono::{DateTime, FixedOffset, Utc};
use marquee_db::PgLockExt;
use marquee_db::entities::{
    custom_formats, libraries, profile_sync_sources, quality_profile_format_scores,
    quality_profiles,
};
use marquee_domain::{
    CustomFormatId, ProfileMode, ProfileSyncSourceId, QualityProfileId, VirtualMediaType,
};
use marquee_integrations::http::redact_urls_in_text;
use marquee_integrations::quality_sync::{SyncedCustomFormat, SyncedQualityProfile};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect, Set,
};

use crate::error::CoreError;
use crate::quality::profiles::{find_incompatible_profile_ref_tx, replace_profile_children};
use crate::quality::types::ProfileSyncSourceView;
use crate::quality::validation::{sanitize_tiers, validate_contiguous_groups};

const SQL_IN_CHUNK_SIZE: usize = 500;
const MAX_LAST_ERROR_CHARS: usize = 1000;

/// Reload the live `external_id -> custom_format_id` mapping inside `write_tx` (ordered by `id`).
pub(super) async fn refresh_ext_id_to_cf_id_in_tx(
    tx: &DatabaseTransaction,
) -> Result<HashMap<String, i64>, CoreError> {
    let rows: Vec<(i64, String, Option<String>)> = custom_formats::Entity::find()
        .select_only()
        .column(custom_formats::Column::Id)
        .column(custom_formats::Column::Source)
        .column(custom_formats::Column::ExternalId)
        .order_by_asc(custom_formats::Column::Id)
        .into_tuple()
        .all(tx)
        .await?;
    let mut map = HashMap::new();
    for (id, source, ext_opt) in rows {
        if let Some(ext) = ext_opt {
            map.insert(format!("{source}:{ext}"), id);
            map.entry(ext).or_insert(id);
        }
    }
    Ok(map)
}

pub(super) fn serialize_selected_profiles(selected: &[String]) -> Result<Option<String>, CoreError> {
    if selected.is_empty() {
        Ok(None)
    } else {
        serde_json::to_string(selected)
            .map(Some)
            .map_err(|e| CoreError::Internal(e.into()))
    }
}

fn parse_selected_profiles(raw: Option<&str>) -> Vec<String> {
    raw.and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
        .unwrap_or_default()
}

pub(super) fn serialize_trash_scores(
    scores: &BTreeMap<String, i32>,
) -> Result<Option<String>, CoreError> {
    if scores.is_empty() {
        Ok(None)
    } else {
        serde_json::to_string(scores)
            .map(Some)
            .map_err(|e| CoreError::Internal(e.into()))
    }
}

pub(super) fn parse_trash_scores(raw: Option<&str>) -> BTreeMap<String, i32> {
    raw.and_then(|s| serde_json::from_str::<BTreeMap<String, i32>>(s).ok())
        .unwrap_or_default()
}

pub(super) async fn upsert_synced_custom_formats_in_tx(
    tx: &DatabaseTransaction,
    incoming: Vec<SyncedCustomFormat>,
    ext_id_to_cf_id: &mut HashMap<String, i64>,
    warnings: &mut Vec<String>,
    now: DateTime<FixedOffset>,
) -> Result<(usize, Vec<i64>), CoreError> {
    let existing_cfs = custom_formats::Entity::find()
        .order_by_asc(custom_formats::Column::Id)
        .all(tx)
        .await?;
    let mut cf_by_source_ext: HashMap<(String, String), custom_formats::Model> = HashMap::new();
    let mut cf_by_source_name: HashMap<(String, String), custom_formats::Model> = HashMap::new();
    let mut cf_names_in_use: HashSet<String> = HashSet::new();
    for row in existing_cfs {
        cf_names_in_use.insert(row.name.clone());
        if let Some(ref ext) = row.external_id {
            ext_id_to_cf_id.insert(format!("{}:{}", row.source, ext), row.id);
            ext_id_to_cf_id.entry(ext.clone()).or_insert(row.id);
            cf_by_source_ext.insert((row.source.clone(), ext.clone()), row.clone());
        }
        cf_by_source_name.insert((row.source.clone(), row.name.clone()), row);
    }

    let mut cf_upserted = 0usize;
    let mut touched_cf_ids: Vec<i64> = Vec::new();
    for cf in incoming {
        let raw_name = cf.name.trim();
        if raw_name.is_empty() {
            continue;
        }
        let name = truncate_chars(raw_name, 128);
        if cf.conditions.is_empty() || cf.conditions.len() > 64 {
            warnings.push(format!(
                "Skipped custom format '{name}': must define between 1 and 64 conditions"
            ));
            continue;
        }
        if cf.conditions.iter().any(|c| {
            c.pattern.len() > marquee_domain::quality::compiled::MAX_REGEX_PATTERN_BYTES
                || c.name.chars().count() > 128
        }) {
            warnings.push(format!(
                "Skipped custom format '{name}': condition name or pattern exceeded maximum length"
            ));
            continue;
        }
        let source = normalize_sync_source_col(&cf.source);
        let cond_json =
            serde_json::to_string(&cf.conditions).map_err(|e| CoreError::Internal(e.into()))?;
        let trash_scores_json = serialize_trash_scores(&cf.trash_scores)?;
        let ext_opt = (!cf.external_id.trim().is_empty())
            .then(|| truncate_chars(cf.external_id.trim(), 128));

        let matched = ext_opt
            .as_ref()
            .and_then(|ext| cf_by_source_ext.get(&(source.clone(), ext.clone())).cloned())
            .or_else(|| cf_by_source_name.get(&(source.clone(), name.clone())).cloned());

        let (cf_id, saved_model) = if let Some(existing) = matched {
            let mut effective_name = name.clone();
            if effective_name != existing.name && cf_names_in_use.contains(&effective_name) {
                effective_name = existing.name.clone();
            }
            let old_name = existing.name.clone();
            if effective_name != old_name {
                cf_names_in_use.remove(&old_name);
                cf_names_in_use.insert(effective_name.clone());
                cf_by_source_name.remove(&(existing.source.clone(), old_name));
            }
            let mut active: custom_formats::ActiveModel = existing.into();
            active.name = Set(effective_name);
            active.description = Set(cf.description.clone());
            active.include_when_renaming = Set(cf.include_when_renaming);
            active.conditions_json = Set(cond_json);
            active.source = Set(source.clone());
            active.external_id = Set(ext_opt.clone());
            active.trash_scores_json = Set(trash_scores_json);
            active.updated_at = Set(now);
            let saved = active.update(tx).await?;
            (saved.id, saved)
        } else {
            let effective_name = if cf_names_in_use.contains(&name) {
                let candidate = disambiguate_sync_name(&name, &source, 128);
                if cf_names_in_use.contains(&candidate) {
                    warnings.push(format!(
                        "Skipped custom format '{name}': both '{name}' and '{candidate}' already exist"
                    ));
                    continue;
                }
                candidate
            } else {
                name.clone()
            };
            cf_names_in_use.insert(effective_name.clone());
            let saved = custom_formats::ActiveModel {
                name: Set(effective_name),
                description: Set(cf.description.clone()),
                include_when_renaming: Set(cf.include_when_renaming),
                conditions_json: Set(cond_json),
                source: Set(source.clone()),
                external_id: Set(ext_opt.clone()),
                trash_scores_json: Set(trash_scores_json),
                created_at: Set(now),
                updated_at: Set(now),
                ..Default::default()
            }
            .insert(tx)
            .await?;
            (saved.id, saved)
        };

        cf_by_source_name.insert(
            (source.clone(), saved_model.name.clone()),
            saved_model.clone(),
        );
        if let Some(ext) = ext_opt {
            ext_id_to_cf_id.insert(format!("{source}:{ext}"), cf_id);
            ext_id_to_cf_id.insert(ext.clone(), cf_id);
            cf_by_source_ext.insert((source, ext), saved_model);
        }
        touched_cf_ids.push(cf_id);
        cf_upserted += 1;
    }

    Ok((cf_upserted, touched_cf_ids))
}

pub(super) async fn upsert_synced_profiles_in_tx(
    tx: &DatabaseTransaction,
    incoming: Vec<SyncedQualityProfile>,
    ext_id_to_cf_id: &HashMap<String, i64>,
    sync_policy: &str,
    warnings: &mut Vec<String>,
    now: DateTime<FixedOffset>,
) -> Result<Vec<QualityProfileId>, CoreError> {
    let preserve_local_scores = sync_policy.eq_ignore_ascii_case("preserve_local_scores");
    // Canonical PG lock order: lock referencing `libraries` FOR SHARE before locking
    // `quality_profiles` FOR UPDATE so `find_incompatible_profile_ref_tx` cannot deadlock
    // against `delete_profile` / `update_profile` / `create_rule` or race on `media_type`.
    let _ = libraries::Entity::find()
        .filter(
            sea_orm::Condition::any()
                .add(libraries::Column::DefaultQualityProfileId.is_not_null())
                .add(libraries::Column::ScanQualityProfileId.is_not_null()),
        )
        .order_by_asc(libraries::Column::Id)
        .lock_shared_pg(tx)
        .all(tx)
        .await?;
    let existing_profiles = quality_profiles::Entity::find()
        .order_by_asc(quality_profiles::Column::Id)
        .lock_exclusive_pg(tx)
        .all(tx)
        .await?;
    let mut prof_by_source_ext: HashMap<(String, String), quality_profiles::Model> = HashMap::new();
    let mut prof_by_source_name: HashMap<(String, String), quality_profiles::Model> =
        HashMap::new();
    let mut prof_names_in_use: HashSet<String> = HashSet::new();
    for row in existing_profiles {
        prof_names_in_use.insert(row.name.clone());
        if let Some(ref ext) = row.external_id {
            prof_by_source_ext.insert((row.source.clone(), ext.clone()), row.clone());
        }
        prof_by_source_name.insert((row.source.clone(), row.name.clone()), row);
    }

    let mut existing_scores_by_prof: HashMap<i64, BTreeMap<CustomFormatId, i32>> = HashMap::new();
    if preserve_local_scores {
        for score in quality_profile_format_scores::Entity::find().all(tx).await? {
            existing_scores_by_prof
                .entry(score.quality_profile_id)
                .or_default()
                .insert(CustomFormatId::new(score.custom_format_id), score.score);
        }
    }

    let mut profile_ids = Vec::with_capacity(incoming.len());
    for prof in incoming {
        let raw_name = prof.name.trim();
        if raw_name.is_empty() {
            continue;
        }
        let name = truncate_chars(raw_name, 128);
        let source = normalize_sync_source_col(&prof.source);
        let norm_media = normalize_profile_media_type(&prof.media_type);
        let ext_opt = (!prof.external_id.trim().is_empty())
            .then(|| truncate_chars(prof.external_id.trim(), 128));
        let slug_opt = prof
            .external_slug
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| truncate_chars(s, 128));

        let matched = ext_opt
            .as_ref()
            .and_then(|ext| prof_by_source_ext.get(&(source.clone(), ext.clone())).cloned())
            .or_else(|| prof_by_source_name.get(&(source.clone(), name.clone())).cloned());

        let mut clean_scores: BTreeMap<CustomFormatId, i32> = BTreeMap::new();
        for (ext_key, score) in &prof.format_scores {
            let resolved = ext_id_to_cf_id
                .get(&format!("{source}:{ext_key}"))
                .or_else(|| ext_id_to_cf_id.get(ext_key))
                .copied();
            if let Some(cf_id) = resolved {
                clean_scores.insert(CustomFormatId::new(cf_id), *score);
            }
        }

        let mut clean_qualities = sanitize_tiers(prof.qualities);
        if !clean_qualities.iter().any(|t| t.allowed) {
            warnings.push(format!(
                "Skipped synced profile '{name}': no allowed quality tiers"
            ));
            continue;
        }
        if validate_contiguous_groups(&clean_qualities).is_err() {
            warnings.push(format!(
                "Cleared non-contiguous quality groups on synced profile '{name}'"
            ));
            for tier in &mut clean_qualities {
                tier.group = None;
            }
        }
        let requested_cutoff = if prof.cutoff_quality.trim().is_empty() {
            "Bluray-1080p"
        } else {
            prof.cutoff_quality.trim()
        };
        let cutoff_quality = marquee_domain::quality::effective_cutoff_quality_name(
            &clean_qualities,
            requested_cutoff,
        )
        .map(|s| truncate_chars(s, 64))
        .unwrap_or_else(|| truncate_chars(requested_cutoff, 64));
        let language = prof
            .language
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| truncate_chars(s, 64))
            .unwrap_or_else(|| "any".to_string());

        let (profile_id, saved_prof, scores_to_write) = if let Some(existing) = matched {
            let mut effective_name = name.clone();
            if effective_name != existing.name && prof_names_in_use.contains(&effective_name) {
                effective_name = existing.name.clone();
            }
            let old_name = existing.name.clone();
            if effective_name != old_name {
                prof_names_in_use.remove(&old_name);
                prof_names_in_use.insert(effective_name.clone());
                prof_by_source_name.remove(&(existing.source.clone(), old_name));
            }
            let existing_id = existing.id;
            let effective_media = if norm_media != VirtualMediaType::Any
                && norm_media.as_str() != existing.media_type
            {
                if let Some(reason) =
                    find_incompatible_profile_ref_tx(tx, existing_id, norm_media).await?
                {
                    tracing::warn!(
                        profile_id = existing_id,
                        existing_media_type = %existing.media_type,
                        requested_media_type = %norm_media.as_str(),
                        reason = %reason,
                        "Preserving quality profile media_type during sync due to incompatible references"
                    );
                    existing.media_type.clone()
                } else {
                    norm_media.as_str().to_string()
                }
            } else {
                norm_media.as_str().to_string()
            };
            let mut active: quality_profiles::ActiveModel = existing.into();
            active.name = Set(effective_name);
            active.media_type = Set(effective_media);
            active.language = Set(language);
            active.mode = Set(ProfileMode::Advanced.as_str().to_string());
            active.upgrade_allowed = Set(prof.upgrade_allowed);
            active.cutoff_quality = Set(cutoff_quality);
            active.min_format_score = Set(prof.min_format_score);
            active.cutoff_format_score = Set(prof.cutoff_format_score);
            active.min_upgrade_increment = Set(prof.min_upgrade_increment.max(1));
            active.simple_config_json = Set(None);
            active.source = Set(source.clone());
            active.external_id = Set(ext_opt.clone());
            active.external_slug = Set(slug_opt.clone());
            active.updated_at = Set(now);
            let saved = active.update(tx).await?;
            let final_scores = if preserve_local_scores {
                existing_scores_by_prof
                    .remove(&existing_id)
                    .unwrap_or_default()
            } else {
                clean_scores
            };
            (saved.id, saved, final_scores)
        } else {
            let effective_name = if prof_names_in_use.contains(&name) {
                let candidate = disambiguate_sync_name(&name, &source, 128);
                if prof_names_in_use.contains(&candidate) {
                    warnings.push(format!(
                        "Skipped profile '{name}': both '{name}' and '{candidate}' already exist"
                    ));
                    continue;
                }
                candidate
            } else {
                name.clone()
            };
            prof_names_in_use.insert(effective_name.clone());
            let saved = quality_profiles::ActiveModel {
                name: Set(effective_name),
                default_label: Set(None),
                media_type: Set(norm_media.as_str().to_string()),
                language: Set(language),
                mode: Set(ProfileMode::Advanced.as_str().to_string()),
                upgrade_allowed: Set(prof.upgrade_allowed),
                cutoff_quality: Set(cutoff_quality),
                min_format_score: Set(prof.min_format_score),
                cutoff_format_score: Set(prof.cutoff_format_score),
                min_upgrade_increment: Set(prof.min_upgrade_increment.max(1)),
                simple_config_json: Set(None),
                source: Set(source.clone()),
                external_id: Set(ext_opt.clone()),
                external_slug: Set(slug_opt.clone()),
                created_at: Set(now),
                updated_at: Set(now),
                ..Default::default()
            }
            .insert(tx)
            .await?;
            (saved.id, saved, clean_scores)
        };

        prof_by_source_name.insert((source.clone(), saved_prof.name.clone()), saved_prof.clone());
        if let Some(ext) = ext_opt {
            prof_by_source_ext.insert((source, ext), saved_prof);
        }

        replace_profile_children(tx, profile_id, &clean_qualities, &scores_to_write).await?;
        profile_ids.push(QualityProfileId::new(profile_id));
    }

    Ok(profile_ids)
}

pub(super) async fn collect_recompute_profile_ids_in_tx(
    tx: &DatabaseTransaction,
    profile_ids: &[QualityProfileId],
    touched_cf_ids: &[i64],
) -> Result<Vec<QualityProfileId>, CoreError> {
    let mut recompute_set: BTreeSet<i64> = profile_ids.iter().map(|p| p.as_i64()).collect();
    for chunk in touched_cf_ids.chunks(SQL_IN_CHUNK_SIZE) {
        let ref_ids: Vec<i64> = quality_profile_format_scores::Entity::find()
            .select_only()
            .column(quality_profile_format_scores::Column::QualityProfileId)
            .filter(
                quality_profile_format_scores::Column::CustomFormatId.is_in(chunk.to_vec()),
            )
            .into_tuple()
            .all(tx)
            .await?;
        recompute_set.extend(ref_ids);
    }
    Ok(recompute_set
        .into_iter()
        .map(QualityProfileId::new)
        .collect())
}

pub(super) async fn record_sync_source_outcome_in_tx(
    tx: &DatabaseTransaction,
    src_id: ProfileSyncSourceId,
    warnings: &[String],
    etag: Option<&str>,
    preserve_existing_etag_when_none: bool,
    now: DateTime<FixedOffset>,
) -> Result<(), CoreError> {
    if let Some(src) = profile_sync_sources::Entity::find_by_id(src_id.as_i64())
        .one(tx)
        .await?
    {
        let mut active: profile_sync_sources::ActiveModel = src.into();
        active.last_synced_at = Set(Some(now));
        active.last_status = Set(Some(
            if warnings.is_empty() { "ok" } else { "warning" }.to_string(),
        ));
        active.last_error = Set(if warnings.is_empty() {
            None
        } else {
            let joined = redact_urls_in_text(&warnings.join("; "));
            Some(truncate_chars(&joined, MAX_LAST_ERROR_CHARS))
        });
        if let Some(clean_etag) = etag.map(str::trim).filter(|s| !s.is_empty()) {
            active.last_etag = Set(Some(truncate_chars(clean_etag, 128)));
        } else if !preserve_existing_etag_when_none {
            active.last_etag = Set(None);
        }
        active.updated_at = Set(now);
        active.update(tx).await?;
    }
    Ok(())
}

pub(super) fn truncate_chars(raw: &str, max_chars: usize) -> String {
    raw.chars().take(max_chars).collect()
}

pub(super) fn normalize_sync_source_col(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "trash".to_string()
    } else {
        truncate_chars(trimmed, 32)
    }
}

pub(super) fn disambiguate_sync_name(name: &str, source: &str, max_chars: usize) -> String {
    let suffix = format!(" ({})", truncate_chars(source, 20));
    let prefix_cap = max_chars.saturating_sub(suffix.chars().count());
    format!("{}{}", truncate_chars(name, prefix_cap), suffix)
}

pub(super) fn normalize_profile_media_type(raw: &str) -> VirtualMediaType {
    match raw.trim().to_ascii_lowercase().as_str() {
        "movie" | "movies" => VirtualMediaType::Movie,
        "series" | "tv" => VirtualMediaType::Series,
        "anime" => VirtualMediaType::Anime,
        _ => VirtualMediaType::Any,
    }
}

pub(super) fn model_to_sync_source_view(m: profile_sync_sources::Model) -> ProfileSyncSourceView {
    ProfileSyncSourceView {
        id: ProfileSyncSourceId::new(m.id),
        name: m.name,
        kind: m.kind,
        repo_url: m.repo_url,
        branch: m.branch,
        media_type: m.media_type,
        enabled: m.enabled,
        selected_profiles: parse_selected_profiles(m.selected_profiles_json.as_deref()),
        last_etag: m.last_etag,
        sync_policy: m.sync_policy,
        last_synced_at: m.last_synced_at.map(|ts| ts.with_timezone(&Utc)),
        last_status: m.last_status,
        last_error: m.last_error,
        created_at: m.created_at.with_timezone(&Utc),
        updated_at: m.updated_at.with_timezone(&Utc),
    }
}
