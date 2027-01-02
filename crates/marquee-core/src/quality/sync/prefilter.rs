//! Read-only sync bundle prefiltering to compute minimal DB write deltas before opening a write TX.
//!
//! Owns `SyncDeltaPlan`, `prefilter_sync_bundle_on_read`, and tier comparison helpers.
//! Does *not* perform DB writes (`sync::apply`) or HTTP fetches (`marquee-integrations`).
//! Invariant: executes strictly on `ReadDb` so periodic no-op syncs avoid taking the SQLite write lock.

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::Utc;
use marquee_db::entities::{
    custom_formats, quality_profile_format_scores, quality_profile_items, quality_profiles,
};
use marquee_domain::quality::QualityTierConfig;
use marquee_domain::{CustomFormatId, ProfileMode};
use marquee_integrations::quality_sync::{
    QualitySyncResult, SyncedCustomFormat, SyncedQualityProfile,
};
use sea_orm::{EntityTrait, QueryOrder};

use crate::error::CoreError;
use crate::quality::validation::sanitize_tiers;

use super::apply::{
    disambiguate_sync_name, normalize_profile_media_type, normalize_sync_source_col,
    serialize_trash_scores, truncate_chars,
};

pub(super) struct SyncDeltaPlan {
    pub(super) cf_delta: Vec<SyncedCustomFormat>,
    pub(super) unchanged_cf_count: usize,
    pub(super) profile_delta: Vec<SyncedQualityProfile>,
    pub(super) unchanged_profile_count: usize,
    pub(super) warnings: Vec<String>,
}

fn opt_f64_eq(a: Option<f64>, b: Option<f64>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

fn tiers_match_models(
    existing: &[quality_profile_items::Model],
    incoming: &[QualityTierConfig],
) -> bool {
    if existing.len() != incoming.len() {
        return false;
    }
    existing.iter().zip(incoming.iter()).all(|(m, q)| {
        m.quality_name == q.name
            && m.group_name == q.group
            && m.allowed == q.allowed
            && opt_f64_eq(m.min_mb_per_min, q.min_mb_per_min)
            && opt_f64_eq(m.max_mb_per_min, q.max_mb_per_min)
            && opt_f64_eq(m.preferred_mb_per_min, q.preferred_mb_per_min)
    })
}

pub(super) async fn prefilter_sync_bundle_on_read(
    read_conn: &sea_orm::DatabaseConnection,
    bundle: &QualitySyncResult,
    sync_policy: &str,
) -> Result<SyncDeltaPlan, CoreError> {
    let existing_cfs = custom_formats::Entity::find()
        .order_by_asc(custom_formats::Column::Id)
        .all(read_conn)
        .await?;
    let mut ext_id_to_cf_id: HashMap<String, i64> = HashMap::new();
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

    let mut cf_delta = Vec::new();
    let mut unchanged_cf_count = 0usize;
    let mut pending_new_cf_ext_keys: HashSet<String> = HashSet::new();
    let mut plan_warnings: Vec<String> = Vec::new();
    let sentinel_ts = Utc::now().fixed_offset();

    for cf in &bundle.custom_formats {
        let raw_name = cf.name.trim();
        if raw_name.is_empty() {
            continue;
        }
        let name = truncate_chars(raw_name, 128);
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

        if let Some(existing) = matched {
            let mut effective_name = name.clone();
            if effective_name != existing.name && cf_names_in_use.contains(&effective_name) {
                effective_name = existing.name.clone();
            }

            let is_unchanged = existing.id != 0
                && existing.name == effective_name
                && existing.description == cf.description
                && existing.include_when_renaming == cf.include_when_renaming
                && existing.conditions_json == cond_json
                && existing.source == source
                && existing.external_id == ext_opt
                && existing.trash_scores_json == trash_scores_json;

            if is_unchanged {
                if let Some(ref ext) = ext_opt {
                    ext_id_to_cf_id.insert(format!("{source}:{ext}"), existing.id);
                    ext_id_to_cf_id.insert(ext.clone(), existing.id);
                }
                unchanged_cf_count += 1;
                continue;
            }

            if effective_name != existing.name {
                cf_names_in_use.remove(&existing.name);
                cf_names_in_use.insert(effective_name.clone());
            }
            let updated_sim = custom_formats::Model {
                id: existing.id,
                name: effective_name,
                description: cf.description.clone(),
                include_when_renaming: cf.include_when_renaming,
                conditions_json: cond_json,
                source: source.clone(),
                external_id: ext_opt.clone(),
                trash_scores_json,
                created_at: existing.created_at,
                updated_at: sentinel_ts,
            };
            cf_by_source_name.insert(
                (source.clone(), updated_sim.name.clone()),
                updated_sim.clone(),
            );
            if let Some(ref ext) = ext_opt {
                if updated_sim.id != 0 {
                    ext_id_to_cf_id.insert(format!("{source}:{ext}"), updated_sim.id);
                    ext_id_to_cf_id.insert(ext.clone(), updated_sim.id);
                }
                cf_by_source_ext.insert((source, ext.clone()), updated_sim);
            }
            cf_delta.push(cf.clone());
        } else {
            let effective_name = if cf_names_in_use.contains(&name) {
                let candidate = disambiguate_sync_name(&name, &source, 128);
                if cf_names_in_use.contains(&candidate) {
                    plan_warnings.push(format!(
                        "Skipped custom format '{name}': both '{name}' and '{candidate}' already exist"
                    ));
                    continue;
                }
                candidate
            } else {
                name.clone()
            };
            cf_names_in_use.insert(effective_name.clone());
            let inserted_sim = custom_formats::Model {
                id: 0,
                name: effective_name,
                description: cf.description.clone(),
                include_when_renaming: cf.include_when_renaming,
                conditions_json: cond_json,
                source: source.clone(),
                external_id: ext_opt.clone(),
                trash_scores_json,
                created_at: sentinel_ts,
                updated_at: sentinel_ts,
            };
            cf_by_source_name.insert(
                (source.clone(), inserted_sim.name.clone()),
                inserted_sim.clone(),
            );
            if let Some(ref ext) = ext_opt {
                pending_new_cf_ext_keys.insert(format!("{source}:{ext}"));
                pending_new_cf_ext_keys.insert(ext.clone());
                cf_by_source_ext.insert((source, ext.clone()), inserted_sim);
            }
            cf_delta.push(cf.clone());
        }
    }

    if bundle.profiles.is_empty() || sync_policy.eq_ignore_ascii_case("custom_formats_only") {
        return Ok(SyncDeltaPlan {
            cf_delta,
            unchanged_cf_count,
            profile_delta: Vec::new(),
            unchanged_profile_count: 0,
            warnings: plan_warnings,
        });
    }

    let preserve_local_scores = sync_policy.eq_ignore_ascii_case("preserve_local_scores");

    let existing_profiles = quality_profiles::Entity::find()
        .order_by_asc(quality_profiles::Column::Id)
        .all(read_conn)
        .await?;
    let existing_items = quality_profile_items::Entity::find()
        .order_by_asc(quality_profile_items::Column::QualityProfileId)
        .order_by_asc(quality_profile_items::Column::Position)
        .all(read_conn)
        .await?;
    let existing_scores = quality_profile_format_scores::Entity::find()
        .all(read_conn)
        .await?;

    let mut items_by_prof: HashMap<i64, Vec<quality_profile_items::Model>> = HashMap::new();
    for item in existing_items {
        items_by_prof
            .entry(item.quality_profile_id)
            .or_default()
            .push(item);
    }

    let mut scores_by_prof: HashMap<i64, BTreeMap<CustomFormatId, i32>> = HashMap::new();
    for score in existing_scores {
        scores_by_prof
            .entry(score.quality_profile_id)
            .or_default()
            .insert(CustomFormatId::new(score.custom_format_id), score.score);
    }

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

    let mut profile_delta = Vec::new();
    let mut unchanged_profile_count = 0usize;

    for prof in &bundle.profiles {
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

        let references_pending_new_cf = prof.format_scores.keys().any(|ext_key| {
            pending_new_cf_ext_keys.contains(&format!("{source}:{ext_key}"))
                || pending_new_cf_ext_keys.contains(ext_key)
        });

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

        let clean_qualities = sanitize_tiers(prof.qualities.clone());
        let cutoff_quality = if prof.cutoff_quality.trim().is_empty() {
            "Bluray-1080p".to_string()
        } else {
            truncate_chars(prof.cutoff_quality.trim(), 64)
        };
        let min_upgrade_increment = prof.min_upgrade_increment.max(1);

        let matched = ext_opt
            .as_ref()
            .and_then(|ext| prof_by_source_ext.get(&(source.clone(), ext.clone())).cloned())
            .or_else(|| prof_by_source_name.get(&(source.clone(), name.clone())).cloned());

        if let Some(existing) = matched {
            let mut effective_name = name.clone();
            if effective_name != existing.name && prof_names_in_use.contains(&effective_name) {
                effective_name = existing.name.clone();
            }

            let existing_item_slice = items_by_prof
                .get(&existing.id)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let empty_scores = BTreeMap::new();
            let existing_score_map = scores_by_prof.get(&existing.id).unwrap_or(&empty_scores);
            let scores_unchanged = preserve_local_scores
                || (!references_pending_new_cf && *existing_score_map == clean_scores);

            let incoming_lang = prof
                .language
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| truncate_chars(s, 64))
                .unwrap_or_else(|| "any".to_string());
            let is_unchanged = existing.id != 0
                && existing.name == effective_name
                && existing.media_type == norm_media.as_str()
                && existing.language == incoming_lang
                && existing.mode == ProfileMode::Advanced.as_str()
                && existing.upgrade_allowed == prof.upgrade_allowed
                && existing.cutoff_quality == cutoff_quality
                && existing.min_format_score == prof.min_format_score
                && existing.cutoff_format_score == prof.cutoff_format_score
                && existing.min_upgrade_increment == min_upgrade_increment
                && existing.simple_config_json.is_none()
                && existing.source == source
                && existing.external_id == ext_opt
                && existing.external_slug == slug_opt
                && tiers_match_models(existing_item_slice, &clean_qualities)
                && scores_unchanged;

            if is_unchanged {
                unchanged_profile_count += 1;
                continue;
            }

            if effective_name != existing.name {
                prof_names_in_use.remove(&existing.name);
                prof_names_in_use.insert(effective_name.clone());
            }
            let updated_sim = quality_profiles::Model {
                id: 0,
                name: effective_name,
                default_label: existing.default_label.clone(),
                media_type: norm_media.as_str().to_string(),
                language: existing.language.clone(),
                mode: ProfileMode::Advanced.as_str().to_string(),
                upgrade_allowed: prof.upgrade_allowed,
                cutoff_quality,
                min_format_score: prof.min_format_score,
                cutoff_format_score: prof.cutoff_format_score,
                min_upgrade_increment,
                simple_config_json: None,
                source: source.clone(),
                external_id: ext_opt.clone(),
                external_slug: slug_opt.clone(),
                created_at: existing.created_at,
                updated_at: sentinel_ts,
            };
            prof_by_source_name.insert(
                (source.clone(), updated_sim.name.clone()),
                updated_sim.clone(),
            );
            if let Some(ref ext) = ext_opt {
                prof_by_source_ext.insert((source, ext.clone()), updated_sim);
            }
            profile_delta.push(prof.clone());
        } else {
            let effective_name = if prof_names_in_use.contains(&name) {
                let candidate = disambiguate_sync_name(&name, &source, 128);
                if prof_names_in_use.contains(&candidate) {
                    plan_warnings.push(format!(
                        "Skipped profile '{name}': both '{name}' and '{candidate}' already exist"
                    ));
                    continue;
                }
                candidate
            } else {
                name.clone()
            };
            prof_names_in_use.insert(effective_name.clone());
            let inserted_sim = quality_profiles::Model {
                id: 0,
                name: effective_name,
                default_label: None,
                media_type: norm_media.as_str().to_string(),
                language: "any".to_string(),
                mode: ProfileMode::Advanced.as_str().to_string(),
                upgrade_allowed: prof.upgrade_allowed,
                cutoff_quality,
                min_format_score: prof.min_format_score,
                cutoff_format_score: prof.cutoff_format_score,
                min_upgrade_increment,
                simple_config_json: None,
                source: source.clone(),
                external_id: ext_opt.clone(),
                external_slug: slug_opt.clone(),
                created_at: sentinel_ts,
                updated_at: sentinel_ts,
            };
            prof_by_source_name.insert(
                (source.clone(), inserted_sim.name.clone()),
                inserted_sim.clone(),
            );
            if let Some(ref ext) = ext_opt {
                prof_by_source_ext.insert((source, ext.clone()), inserted_sim);
            }
            profile_delta.push(prof.clone());
        }
    }

    Ok(SyncDeltaPlan {
        cf_delta,
        unchanged_cf_count,
        profile_delta,
        unchanged_profile_count,
        warnings: plan_warnings,
    })
}
