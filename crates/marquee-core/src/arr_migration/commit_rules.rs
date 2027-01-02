//! Pure transactional DB committers for migrated tags, quality rules, and naming settings.
//!
//! Owns `commit_rules_tx` (tags, custom formats, quality profiles, delay profiles, release
//! profiles, remote path mappings) and `apply_naming_and_management`. Does *not* perform HTTP
//! calls or catalog/media-file writes (`commit_catalog.rs`).
//! Invariants: zero external I/O inside `write_tx_retry`; respects `ArrConflictPolicy`, preserves
//! per-`media_type` default uniqueness on `delay_profiles`, and never clobbers existing rules.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use chrono::Utc;
use sea_orm::{ActiveModelTrait, DatabaseTransaction, EntityTrait, Set};

use marquee_db::{
    DbPools, acquire_tx_advisory_locks,
    entities::{
        custom_formats, delay_profile_tags, delay_profiles, quality_profile_format_scores,
        quality_profile_items, quality_profiles, release_profile_tags, release_profiles,
        remote_path_mappings, root_folders, tags,
    },
};
use marquee_integrations::arr_import::{
    ArrCoreSnapshot, ArrSourceKind, MappedArrDelayProfile, MappedArrNamingOverlay,
    MappedArrQualityProfile, MappedArrReleaseProfile, map_arr_custom_format,
    map_arr_delay_profile, map_arr_naming_and_management, map_arr_quality_profile,
    map_arr_release_profile,
};

use crate::config_store::ConfigStore;
use crate::error::CoreError;
use crate::media_fs::{
    ensure_recycle_bin_disjoint_from_root_async, is_valid_chown_group, is_valid_safe_unix_mode,
    load_media_management_config, save_media_management_config_with_data_dir,
    validate_recycle_bin_path_async_with_data_dir,
};
use crate::settings::SettingsService;

use super::{
    ArrConflictPolicy, ArrCutoverMode, ArrMigrationReport, ArrMigrationScope, truncate_chars,
    truncate_opt,
};

pub(super) struct RuleCommitMaps {
    pub(super) tag_map: HashMap<i32, i64>,
    pub(super) profile_map: HashMap<i32, i64>,
    pub(super) profile_languages: HashMap<i32, String>,
    pub(super) release_profile_indexer_links: Vec<(i64, i64, String)>,
}

pub(super) fn prefixed_name(base: &str, kind: ArrSourceKind, max_chars: usize) -> String {
    let prefix = format!("[{}] ", kind.display_name());
    let avail = max_chars.saturating_sub(prefix.chars().count());
    format!("{prefix}{}", truncate_chars(base, avail))
}

pub(super) fn unique_prefixed_name(
    base: &str,
    kind: ArrSourceKind,
    existing: &mut BTreeSet<String>,
    max_chars: usize,
) -> String {
    let candidate = prefixed_name(base, kind, max_chars);
    if existing.insert(candidate.to_ascii_lowercase()) {
        return candidate;
    }
    let prefix = format!("[{}] ", kind.display_name());
    for n in 2..=9999 {
        let suffix = format!(" ({n})");
        let avail = max_chars.saturating_sub(prefix.chars().count() + suffix.chars().count());
        let numbered = format!("{prefix}{}{suffix}", truncate_chars(base, avail));
        if existing.insert(numbered.to_ascii_lowercase()) {
            return numbered;
        }
    }
    let suffix = format!(" ({})", &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let avail = max_chars.saturating_sub(prefix.chars().count() + suffix.chars().count());
    format!("{prefix}{}{suffix}", truncate_chars(base, avail))
}

fn f64_bits_opt(v: Option<f64>) -> Option<u64> {
    v.filter(|x| x.is_finite()).map(|x| (x * 100.0).round() as i64 as u64)
}

type QpTierSig = (String, bool, Option<u64>, Option<u64>, Option<u64>, Option<String>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct QpSignature {
    media_type: String,
    language: String,
    upgrade_allowed: bool,
    cutoff_quality: String,
    min_format_score: i32,
    cutoff_format_score: i32,
    min_upgrade_increment: i32,
    items: Vec<QpTierSig>,
    cf_scores: Vec<(String, i32)>,
}

pub(super) fn qp_sig_from_mapped(
    mapped: &MappedArrQualityProfile,
    cf_key_for_id: &impl Fn(i32) -> Option<String>,
) -> QpSignature {
    let mut items: Vec<_> = mapped
        .qualities
        .iter()
        .map(|q| {
            (
                q.name.to_ascii_lowercase(),
                q.allowed,
                f64_bits_opt(q.min_mb_per_min),
                f64_bits_opt(q.max_mb_per_min),
                f64_bits_opt(q.preferred_mb_per_min),
                q.group.as_deref().map(str::to_ascii_lowercase),
            )
        })
        .collect();
    items.sort();
    let mut cf_scores: Vec<(String, i32)> = mapped
        .format_scores
        .iter()
        .filter_map(|(cid, score)| cf_key_for_id(*cid).map(|k| (k, *score)))
        .collect();
    cf_scores.sort();
    QpSignature {
        media_type: mapped.media_type.clone(),
        language: mapped
            .preferred_language
            .as_deref()
            .unwrap_or("any")
            .to_ascii_lowercase(),
        upgrade_allowed: mapped.upgrade_allowed,
        cutoff_quality: mapped.cutoff_quality.to_ascii_lowercase(),
        min_format_score: mapped.min_format_score,
        cutoff_format_score: mapped.cutoff_format_score,
        min_upgrade_increment: mapped.min_upgrade_increment.max(1),
        items,
        cf_scores,
    }
}

pub(super) fn qp_sig_from_db(
    row: &quality_profiles::Model,
    items_rows: &[quality_profile_items::Model],
    score_rows: &[quality_profile_format_scores::Model],
    cf_names: &HashMap<i64, String>,
) -> QpSignature {
    let mut items: Vec<_> = items_rows
        .iter()
        .map(|q| {
            (
                q.quality_name.to_ascii_lowercase(),
                q.allowed,
                f64_bits_opt(q.min_mb_per_min),
                f64_bits_opt(q.max_mb_per_min),
                f64_bits_opt(q.preferred_mb_per_min),
                q.group_name.as_deref().map(str::to_ascii_lowercase),
            )
        })
        .collect();
    items.sort();
    let mut cf_scores: Vec<(String, i32)> = score_rows
        .iter()
        .filter_map(|s| {
            cf_names
                .get(&s.custom_format_id)
                .map(|name| (name.to_ascii_lowercase(), s.score))
        })
        .collect();
    cf_scores.sort();
    QpSignature {
        media_type: row.media_type.clone(),
        language: row.language.to_ascii_lowercase(),
        upgrade_allowed: row.upgrade_allowed,
        cutoff_quality: row.cutoff_quality.to_ascii_lowercase(),
        min_format_score: row.min_format_score,
        cutoff_format_score: row.cutoff_format_score,
        min_upgrade_increment: row.min_upgrade_increment.max(1),
        items,
        cf_scores,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DpSignature {
    media_type: String,
    preferred_protocol: String,
    usenet_delay_mins: i32,
    torrent_delay_mins: i32,
    enable_usenet: bool,
    enable_torrent: bool,
    bypass_if_highest_quality: bool,
    bypass_if_above_cf_score: Option<i32>,
    tags: BTreeSet<String>,
}

pub(super) fn dp_sig_from_mapped(
    mapped: &MappedArrDelayProfile,
    tag_name_for_id: &impl Fn(i32) -> Option<String>,
) -> DpSignature {
    let tags = mapped
        .source_tag_ids
        .iter()
        .filter_map(|id| tag_name_for_id(*id))
        .collect();
    DpSignature {
        media_type: mapped.media_type.clone(),
        preferred_protocol: mapped.preferred_protocol.clone(),
        usenet_delay_mins: mapped.usenet_delay_mins,
        torrent_delay_mins: mapped.torrent_delay_mins,
        enable_usenet: mapped.enable_usenet,
        enable_torrent: mapped.enable_torrent,
        bypass_if_highest_quality: mapped.bypass_if_highest_quality,
        bypass_if_above_cf_score: mapped.bypass_if_above_cf_score.then_some(mapped.min_cf_score),
        tags,
    }
}

pub(super) fn dp_sig_from_db(
    row: &delay_profiles::Model,
    tags: BTreeSet<String>,
) -> DpSignature {
    DpSignature {
        media_type: row.media_type.clone(),
        preferred_protocol: row.preferred_protocol.clone(),
        usenet_delay_mins: row.usenet_delay_mins,
        torrent_delay_mins: row.torrent_delay_mins,
        enable_usenet: row.enable_usenet,
        enable_torrent: row.enable_torrent,
        bypass_if_highest_quality: row.bypass_if_highest_quality,
        bypass_if_above_cf_score: row.bypass_if_above_cf_score,
        tags,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RpSignature {
    media_type: String,
    enabled: bool,
    required_json: String,
    ignored_json: String,
    tags: BTreeSet<String>,
}

pub(super) fn rp_sig_from_mapped(
    mapped: &MappedArrReleaseProfile,
    tag_name_for_id: &impl Fn(i32) -> Option<String>,
) -> RpSignature {
    let tags = mapped
        .source_tag_ids
        .iter()
        .filter_map(|id| tag_name_for_id(*id))
        .collect();
    RpSignature {
        media_type: mapped.media_type.clone(),
        enabled: mapped.enabled,
        required_json: serde_json::to_string(&mapped.required).unwrap_or_else(|_| "[]".to_string()),
        ignored_json: serde_json::to_string(&mapped.ignored).unwrap_or_else(|_| "[]".to_string()),
        tags,
    }
}

pub(super) fn rp_sig_from_db(
    row: &release_profiles::Model,
    tags: BTreeSet<String>,
) -> RpSignature {
    RpSignature {
        media_type: row.media_type.clone(),
        enabled: row.enabled,
        required_json: row.required_json.clone(),
        ignored_json: row.ignored_json.clone(),
        tags,
    }
}

pub(super) async fn validate_remote_management_overlay(
    overlay: &mut MappedArrNamingOverlay,
    data_dir: &Path,
    existing_root_paths: &[String],
    warnings: &mut Vec<String>,
) {
    if let Some(ref mode) = overlay.chmod_folder
        && !is_valid_safe_unix_mode(mode)
    {
        warnings.push(format!(
            "Skipped invalid chmod_folder '{mode}' from source server"
        ));
        overlay.chmod_folder = None;
    }
    if let Some(ref mode) = overlay.chmod_file
        && !is_valid_safe_unix_mode(mode)
    {
        warnings.push(format!(
            "Skipped invalid chmod_file '{mode}' from source server"
        ));
        overlay.chmod_file = None;
    }
    if let Some(ref grp) = overlay.chown_group
        && !grp.trim().is_empty()
        && !is_valid_chown_group(grp)
    {
        warnings.push(format!(
            "Skipped invalid chown_group '{grp}' from source server (must be 1-64 alphanumeric/._- chars)"
        ));
        overlay.chown_group = None;
    }
    if let Some(ref bin) = overlay.recycle_bin_path {
        let trimmed = bin.trim();
        if trimmed.is_empty() {
            overlay.recycle_bin_path = None;
        } else {
            let mut valid = true;
            if let Err(e) =
                validate_recycle_bin_path_async_with_data_dir(Path::new(trimmed), Some(data_dir))
                    .await
            {
                warnings.push(format!(
                    "Skipped remote recycle_bin_path '{trimmed}': {e}"
                ));
                valid = false;
            }
            if valid {
                for root in existing_root_paths {
                    if let Err(e) = ensure_recycle_bin_disjoint_from_root_async(
                        Path::new(trimmed),
                        Path::new(root),
                        "recycle_bin_path",
                    )
                    .await
                    {
                        warnings.push(format!(
                            "Skipped remote recycle_bin_path '{trimmed}': {e}"
                        ));
                        valid = false;
                        break;
                    }
                }
            }
            if !valid {
                overlay.recycle_bin_path = None;
            }
        }
    }
}

pub(super) async fn commit_rules(
    db: &DbPools,
    snap: &ArrCoreSnapshot,
    policy: ArrConflictPolicy,
    scope: &ArrMigrationScope,
    report: &mut ArrMigrationReport,
) -> Result<RuleCommitMaps, CoreError> {
    let snap_tags = snap.tags.clone();
    let snap_cfs = snap.custom_formats.clone();
    let snap_defs = snap.quality_definitions.clone();
    let snap_qps = snap.quality_profiles.clone();
    let snap_dps = snap.delay_profiles.clone();
    let snap_rps = snap.release_profiles.clone();
    let snap_rpms = snap.remote_path_mappings.clone();
    let kind = snap.source_kind;
    let imp_q = scope.import_quality_and_cfs;
    let imp_dr = scope.import_delay_and_release_profiles;
    let imp_rpm = scope.import_remote_path_mappings;
    let will_import_indexers = scope.import_indexers;

    let (maps, local_report_patch, warnings) = db
        .write_tx_retry(|tx| {
            let snap_tags = snap_tags.clone();
            let snap_cfs = snap_cfs.clone();
            let snap_defs = snap_defs.clone();
            let snap_qps = snap_qps.clone();
            let snap_dps = snap_dps.clone();
            let snap_rps = snap_rps.clone();
            let snap_rpms = snap_rpms.clone();
            Box::pin(async move {
                let mut lock_keys = Vec::new();
                if imp_q {
                    lock_keys.push("quality:sync");
                }
                if imp_dr {
                    lock_keys.push("delay_profile_default:movie");
                    lock_keys.push("delay_profile_default:series");
                }
                if !lock_keys.is_empty() {
                    lock_keys.sort();
                    lock_keys.dedup();
                    acquire_tx_advisory_locks(tx, &lock_keys).await?;
                }

                let mut r = ArrMigrationReport::default();
                let mut warnings = Vec::new();
                let tag_map = commit_tags_tx(tx, &snap_tags, &mut r).await?;
                let mut profile_map = HashMap::new();
                let mut profile_languages = HashMap::new();
                let mut release_profile_indexer_links = Vec::new();

                if imp_q {
                    let cf_map = commit_custom_formats_tx(tx, &snap_cfs, kind, policy, &mut r, &mut warnings).await?;
                    let (pm, pl) = commit_quality_profiles_tx(
                        tx,
                        &snap_qps,
                        &snap_defs,
                        &cf_map,
                        kind,
                        policy,
                        &mut r,
                        &mut warnings,
                    )
                    .await?;
                    profile_map = pm;
                    profile_languages = pl;
                }
                if imp_dr {
                    commit_delay_profiles_tx(tx, &snap_dps, &tag_map, kind, policy, &mut r).await?;
                    release_profile_indexer_links = commit_release_profiles_tx(
                        tx,
                        &snap_rps,
                        &tag_map,
                        kind,
                        policy,
                        will_import_indexers,
                        &mut r,
                        &mut warnings,
                    )
                    .await?;
                }
                if imp_rpm {
                    commit_remote_path_mappings_tx(tx, &snap_rpms, &mut r).await?;
                }

                Ok::<_, CoreError>((
                    RuleCommitMaps {
                        tag_map,
                        profile_map,
                        profile_languages,
                        release_profile_indexer_links,
                    },
                    r,
                    warnings,
                ))
            })
        })
        .await?;

    report.tags = local_report_patch.tags;
    report.custom_formats = local_report_patch.custom_formats;
    report.quality_profiles = local_report_patch.quality_profiles;
    report.delay_profiles = local_report_patch.delay_profiles;
    report.release_profiles = local_report_patch.release_profiles;
    report.remote_path_mappings = local_report_patch.remote_path_mappings;
    report.warnings.extend(warnings);
    Ok(maps)
}

async fn commit_tags_tx(
    tx: &DatabaseTransaction,
    arr_tags: &[marquee_integrations::arr_import::ArrTag],
    report: &mut ArrMigrationReport,
) -> Result<HashMap<i32, i64>, CoreError> {
    let mut existing: HashMap<String, i64> = tags::Entity::find()
        .all(tx)
        .await?
        .into_iter()
        .map(|m| (m.name.to_ascii_lowercase(), m.id))
        .collect();
    let mut map = HashMap::new();
    let now = Utc::now().fixed_offset();

    for t in arr_tags {
        let label = truncate_chars(t.label.trim(), 64);
        if label.is_empty() {
            report.tags.to_skip += 1;
            continue;
        }
        let key = label.to_ascii_lowercase();
        if let Some(&id) = existing.get(&key) {
            map.insert(t.id, id);
            report.tags.to_merge_or_reuse += 1;
            continue;
        }
        let inserted = tags::ActiveModel {
            name: Set(label),
            created_at: Set(now),
            ..Default::default()
        }
        .insert(tx)
        .await?;
        existing.insert(key, inserted.id);
        map.insert(t.id, inserted.id);
        report.tags.to_create += 1;
    }
    Ok(map)
}

async fn commit_custom_formats_tx(
    tx: &DatabaseTransaction,
    arr_cfs: &[marquee_integrations::arr_import::ArrCustomFormat],
    kind: ArrSourceKind,
    policy: ArrConflictPolicy,
    report: &mut ArrMigrationReport,
    warnings: &mut Vec<String>,
) -> Result<HashMap<i32, i64>, CoreError> {
    let rows = custom_formats::Entity::find().all(tx).await?;
    let mut by_name: HashMap<String, (i64, String)> = HashMap::new();
    let mut used_names: BTreeSet<String> = BTreeSet::new();
    for r in rows {
        let low = r.name.to_ascii_lowercase();
        used_names.insert(low.clone());
        by_name.insert(low, (r.id, r.conditions_json));
    }

    let mut map = HashMap::new();
    let now = Utc::now().fixed_offset();

    for cf in arr_cfs {
        let (mapped, w) = match map_arr_custom_format(cf, kind) {
            Ok(res) => res,
            Err(reason) => {
                warnings.push(reason);
                report.custom_formats.to_skip += 1;
                continue;
            }
        };
        warnings.extend(w);
        let mapped_name = truncate_chars(mapped.name.trim(), 128);
        if mapped_name.is_empty() {
            report.custom_formats.to_skip += 1;
            continue;
        }
        let cond_json = serde_json::to_string(&mapped.conditions).unwrap_or_else(|_| "[]".to_string());
        let key = mapped_name.to_ascii_lowercase();
        let (final_name, is_rename) = match by_name.get(&key) {
            None => {
                used_names.insert(key.clone());
                (mapped_name.clone(), false)
            }
            Some((existing_id, existing_cond)) => match policy {
                ArrConflictPolicy::ReuseIdentical if existing_cond == &cond_json => {
                    map.insert(mapped.source_id, *existing_id);
                    report.custom_formats.to_merge_or_reuse += 1;
                    continue;
                }
                ArrConflictPolicy::ReuseIdentical => {
                    let pref = prefixed_name(&mapped_name, kind, 128);
                    let pref_key = pref.to_ascii_lowercase();
                    if let Some((pid, pcond)) = by_name.get(&pref_key)
                        && pcond == &cond_json
                    {
                        map.insert(mapped.source_id, *pid);
                        report.custom_formats.to_merge_or_reuse += 1;
                        continue;
                    }
                    (unique_prefixed_name(&mapped_name, kind, &mut used_names, 128), true)
                }
                ArrConflictPolicy::PrefixWithSource => {
                    (unique_prefixed_name(&mapped_name, kind, &mut used_names, 128), true)
                }
                ArrConflictPolicy::Skip => {
                    report.custom_formats.to_skip += 1;
                    continue;
                }
            },
        };

        let inserted = custom_formats::ActiveModel {
            name: Set(final_name.clone()),
            description: Set(Some(format!("Migrated from {}", kind.display_name()))),
            include_when_renaming: Set(mapped.include_when_renaming),
            conditions_json: Set(cond_json.clone()),
            source: Set("arr_import".to_string()),
            external_id: Set(None),
            trash_scores_json: Set(None),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        }
        .insert(tx)
        .await?;

        by_name.insert(final_name.to_ascii_lowercase(), (inserted.id, cond_json));
        map.insert(mapped.source_id, inserted.id);
        if is_rename {
            report.custom_formats.to_rename += 1;
        } else {
            report.custom_formats.to_create += 1;
        }
    }
    Ok(map)
}

#[allow(clippy::too_many_arguments)]
async fn commit_quality_profiles_tx(
    tx: &DatabaseTransaction,
    arr_profiles: &[marquee_integrations::arr_import::ArrQualityProfile],
    arr_defs: &[marquee_integrations::arr_import::ArrQualityDefinition],
    cf_map: &HashMap<i32, i64>,
    kind: ArrSourceKind,
    policy: ArrConflictPolicy,
    report: &mut ArrMigrationReport,
    warnings: &mut Vec<String>,
) -> Result<(HashMap<i32, i64>, HashMap<i32, String>), CoreError> {
    let rows = quality_profiles::Entity::find().all(tx).await?;
    let all_items = quality_profile_items::Entity::find().all(tx).await?;
    let all_scores = quality_profile_format_scores::Entity::find().all(tx).await?;
    let cf_names: HashMap<i64, String> = custom_formats::Entity::find()
        .all(tx)
        .await?
        .into_iter()
        .map(|r| (r.id, r.name))
        .collect();
    let mut items_by_qp: HashMap<i64, Vec<quality_profile_items::Model>> = HashMap::new();
    for item in all_items {
        items_by_qp.entry(item.quality_profile_id).or_default().push(item);
    }
    let mut scores_by_qp: HashMap<i64, Vec<quality_profile_format_scores::Model>> = HashMap::new();
    for score in all_scores {
        scores_by_qp.entry(score.quality_profile_id).or_default().push(score);
    }
    let mut by_name: HashMap<String, (i64, QpSignature)> = HashMap::new();
    let mut used_names: BTreeSet<String> = BTreeSet::new();
    for r in rows {
        let low = r.name.to_ascii_lowercase();
        let sig = qp_sig_from_db(
            &r,
            items_by_qp.get(&r.id).map(Vec::as_slice).unwrap_or(&[]),
            scores_by_qp.get(&r.id).map(Vec::as_slice).unwrap_or(&[]),
            &cf_names,
        );
        used_names.insert(low.clone());
        by_name.insert(low, (r.id, sig));
    }

    let mut profile_map = HashMap::new();
    let mut profile_languages = HashMap::new();
    let now = Utc::now().fixed_offset();

    for qp in arr_profiles {
        let (mapped, w) = map_arr_quality_profile(qp, arr_defs, kind);
        warnings.extend(w);
        if let Some(ref lang) = mapped.preferred_language {
            profile_languages.insert(mapped.source_id, lang.clone());
        }
        let mapped_name = truncate_chars(mapped.name.trim(), 128);
        if mapped_name.is_empty() {
            report.quality_profiles.to_skip += 1;
            continue;
        }
        let mapped_sig = qp_sig_from_mapped(&mapped, &|cid| {
            cf_map
                .get(&cid)
                .and_then(|lid| cf_names.get(lid))
                .map(|n| n.to_ascii_lowercase())
        });
        let key = mapped_name.to_ascii_lowercase();
        let (final_name, is_rename) = match by_name.get(&key) {
            None => {
                used_names.insert(key.clone());
                (mapped_name.clone(), false)
            }
            Some((existing_id, existing_sig)) => match policy {
                ArrConflictPolicy::ReuseIdentical if existing_sig == &mapped_sig => {
                    profile_map.insert(mapped.source_id, *existing_id);
                    report.quality_profiles.to_merge_or_reuse += 1;
                    continue;
                }
                ArrConflictPolicy::ReuseIdentical => {
                    let pref = prefixed_name(&mapped_name, kind, 128);
                    let pref_key = pref.to_ascii_lowercase();
                    if let Some((pid, psig)) = by_name.get(&pref_key)
                        && psig == &mapped_sig
                    {
                        profile_map.insert(mapped.source_id, *pid);
                        report.quality_profiles.to_merge_or_reuse += 1;
                        continue;
                    }
                    (unique_prefixed_name(&mapped_name, kind, &mut used_names, 128), true)
                }
                ArrConflictPolicy::PrefixWithSource => {
                    (unique_prefixed_name(&mapped_name, kind, &mut used_names, 128), true)
                }
                ArrConflictPolicy::Skip => {
                    report.quality_profiles.to_skip += 1;
                    continue;
                }
            },
        };

        let lang_val = mapped
            .preferred_language
            .clone()
            .unwrap_or_else(|| "any".to_string());
        let inserted = quality_profiles::ActiveModel {
            name: Set(final_name.clone()),
            media_type: Set(mapped.media_type),
            language: Set(truncate_chars(&lang_val, 32)),
            mode: Set("advanced".to_string()),
            upgrade_allowed: Set(mapped.upgrade_allowed),
            cutoff_quality: Set(truncate_chars(&mapped.cutoff_quality, 64)),
            min_format_score: Set(mapped.min_format_score),
            cutoff_format_score: Set(mapped.cutoff_format_score),
            min_upgrade_increment: Set(mapped.min_upgrade_increment.max(1)),
            simple_config_json: Set(None),
            source: Set("arr_import".to_string()),
            external_id: Set(None),
            external_slug: Set(None),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        }
        .insert(tx)
        .await?;

        for (pos, tier) in mapped.qualities.into_iter().enumerate() {
            quality_profile_items::ActiveModel {
                quality_profile_id: Set(inserted.id),
                position: Set(pos as i32),
                quality_name: Set(truncate_chars(&tier.name, 64)),
                group_name: Set(truncate_opt(tier.group, 64)),
                allowed: Set(tier.allowed),
                min_mb_per_min: Set(tier.min_mb_per_min),
                max_mb_per_min: Set(tier.max_mb_per_min),
                preferred_mb_per_min: Set(tier.preferred_mb_per_min),
                ..Default::default()
            }
            .insert(tx)
            .await?;
        }
        let mut seen_cf_ids = BTreeSet::new();
        for (src_cf_id, score) in mapped.format_scores {
            if let Some(&local_cf_id) = cf_map.get(&src_cf_id)
                && seen_cf_ids.insert(local_cf_id)
            {
                quality_profile_format_scores::ActiveModel {
                    quality_profile_id: Set(inserted.id),
                    custom_format_id: Set(local_cf_id),
                    score: Set(score),
                }
                .insert(tx)
                .await?;
            }
        }

        by_name.insert(final_name.to_ascii_lowercase(), (inserted.id, mapped_sig));
        profile_map.insert(mapped.source_id, inserted.id);
        if is_rename {
            report.quality_profiles.to_rename += 1;
        } else {
            report.quality_profiles.to_create += 1;
        }
    }
    Ok((profile_map, profile_languages))
}

async fn commit_delay_profiles_tx(
    tx: &DatabaseTransaction,
    arr_dps: &[marquee_integrations::arr_import::ArrDelayProfile],
    tag_map: &HashMap<i32, i64>,
    kind: ArrSourceKind,
    policy: ArrConflictPolicy,
    report: &mut ArrMigrationReport,
) -> Result<(), CoreError> {
    let rows = delay_profiles::Entity::find().all(tx).await?;
    let dp_tag_rows = delay_profile_tags::Entity::find().all(tx).await?;
    let tag_names: HashMap<i64, String> = tags::Entity::find()
        .all(tx)
        .await?
        .into_iter()
        .map(|t| (t.id, t.name.to_ascii_lowercase()))
        .collect();
    let mut tags_by_dp: HashMap<i64, BTreeSet<String>> = HashMap::new();
    for dt in dp_tag_rows {
        if let Some(tn) = tag_names.get(&dt.tag_id) {
            tags_by_dp.entry(dt.delay_profile_id).or_default().insert(tn.clone());
        }
    }
    let mut by_name: HashMap<String, DpSignature> = HashMap::new();
    let mut used_names: BTreeSet<String> = BTreeSet::new();
    let mut has_default_for_mt: BTreeSet<String> = BTreeSet::new();
    for r in rows {
        let low = r.name.to_ascii_lowercase();
        let sig = dp_sig_from_db(&r, tags_by_dp.remove(&r.id).unwrap_or_default());
        if r.is_default {
            has_default_for_mt.insert(r.media_type.clone());
        }
        used_names.insert(low.clone());
        by_name.insert(low, sig);
    }
    let now = Utc::now().fixed_offset();

    for dp in arr_dps {
        let mapped = map_arr_delay_profile(dp, kind);
        let mapped_name = truncate_chars(mapped.name.trim(), 128);
        let mapped_sig = dp_sig_from_mapped(&mapped, &|id| {
            tag_map.get(&id).and_then(|lid| tag_names.get(lid)).cloned()
        });
        let key = mapped_name.to_ascii_lowercase();
        let (final_name, is_rename) = match by_name.get(&key) {
            None => {
                used_names.insert(key);
                (mapped_name.clone(), false)
            }
            Some(existing_sig) => match policy {
                ArrConflictPolicy::ReuseIdentical if existing_sig == &mapped_sig => {
                    report.delay_profiles.to_merge_or_reuse += 1;
                    continue;
                }
                ArrConflictPolicy::ReuseIdentical => {
                    let pref = prefixed_name(&mapped_name, kind, 128);
                    let pref_key = pref.to_ascii_lowercase();
                    if by_name.get(&pref_key) == Some(&mapped_sig) {
                        report.delay_profiles.to_merge_or_reuse += 1;
                        continue;
                    }
                    (unique_prefixed_name(&mapped_name, kind, &mut used_names, 128), true)
                }
                ArrConflictPolicy::PrefixWithSource => {
                    (unique_prefixed_name(&mapped_name, kind, &mut used_names, 128), true)
                }
                ArrConflictPolicy::Skip => {
                    report.delay_profiles.to_skip += 1;
                    continue;
                }
            },
        };

        let is_default = mapped.source_tag_ids.is_empty()
            && !has_default_for_mt.contains(&mapped.media_type);
        if is_default {
            has_default_for_mt.insert(mapped.media_type.clone());
        }

        let inserted = delay_profiles::ActiveModel {
            name: Set(final_name.clone()),
            priority: Set(mapped.order),
            enabled: Set(true),
            is_default: Set(is_default),
            enable_usenet: Set(mapped.enable_usenet),
            enable_torrent: Set(mapped.enable_torrent),
            media_type: Set(mapped.media_type),
            preferred_protocol: Set(mapped.preferred_protocol),
            usenet_delay_mins: Set(mapped.usenet_delay_mins),
            torrent_delay_mins: Set(mapped.torrent_delay_mins),
            fallback_protocol_delay_mins: Set(0),
            min_usenet_age_mins: Set(0),
            bypass_if_highest_quality: Set(mapped.bypass_if_highest_quality),
            bypass_if_above_cf_score: Set(
                mapped.bypass_if_above_cf_score.then_some(mapped.min_cf_score),
            ),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        }
        .insert(tx)
        .await?;

        let mut seen_tag_ids = BTreeSet::new();
        for src_tid in mapped.source_tag_ids {
            if let Some(&local_tid) = tag_map.get(&src_tid)
                && seen_tag_ids.insert(local_tid)
            {
                delay_profile_tags::ActiveModel {
                    delay_profile_id: Set(inserted.id),
                    tag_id: Set(local_tid),
                }
                .insert(tx)
                .await?;
            }
        }
        by_name.insert(final_name.to_ascii_lowercase(), mapped_sig);
        if is_rename {
            report.delay_profiles.to_rename += 1;
        } else {
            report.delay_profiles.to_create += 1;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn commit_release_profiles_tx(
    tx: &DatabaseTransaction,
    arr_rps: &[marquee_integrations::arr_import::ArrReleaseProfile],
    tag_map: &HashMap<i32, i64>,
    kind: ArrSourceKind,
    policy: ArrConflictPolicy,
    will_import_indexers: bool,
    report: &mut ArrMigrationReport,
    warnings: &mut Vec<String>,
) -> Result<Vec<(i64, i64, String)>, CoreError> {
    let rows = release_profiles::Entity::find().all(tx).await?;
    let rp_tag_rows = release_profile_tags::Entity::find().all(tx).await?;
    let tag_names: HashMap<i64, String> = tags::Entity::find()
        .all(tx)
        .await?
        .into_iter()
        .map(|t| (t.id, t.name.to_ascii_lowercase()))
        .collect();
    let mut tags_by_rp: HashMap<i64, BTreeSet<String>> = HashMap::new();
    for rt in rp_tag_rows {
        if let Some(tn) = tag_names.get(&rt.tag_id) {
            tags_by_rp.entry(rt.release_profile_id).or_default().insert(tn.clone());
        }
    }
    let mut by_name: HashMap<String, (i64, Option<i64>, RpSignature)> = HashMap::new();
    let mut used_names: BTreeSet<String> = BTreeSet::new();
    for r in rows {
        let low = r.name.to_ascii_lowercase();
        let sig = rp_sig_from_db(&r, tags_by_rp.remove(&r.id).unwrap_or_default());
        used_names.insert(low.clone());
        by_name.insert(low, (r.id, r.indexer_id, sig));
    }
    let now = Utc::now().fixed_offset();
    let mut indexer_links = Vec::new();

    for rp in arr_rps {
        let (mapped, w) = map_arr_release_profile(rp);
        warnings.extend(w);
        let mapped_name = truncate_chars(mapped.name.trim(), 128);
        if mapped.source_indexer_id.is_some() && !will_import_indexers {
            warnings.push(format!(
                "Release Profile '{}': cleared indexer scope (enable Indexers import to link)",
                mapped_name
            ));
        }
        let mapped_sig = rp_sig_from_mapped(&mapped, &|id| {
            tag_map.get(&id).and_then(|lid| tag_names.get(lid)).cloned()
        });
        let key = mapped_name.to_ascii_lowercase();
        let (final_name, is_rename) = match by_name.get(&key) {
            None => {
                used_names.insert(key);
                (mapped_name.clone(), false)
            }
            Some((existing_id, existing_idx_id, existing_sig)) => match policy {
                ArrConflictPolicy::ReuseIdentical if existing_sig == &mapped_sig => {
                    if will_import_indexers
                        && existing_idx_id.is_none()
                        && let Some(src_idx_id) = mapped.source_indexer_id
                    {
                        indexer_links.push((*existing_id, i64::from(src_idx_id), mapped_name.clone()));
                    }
                    report.release_profiles.to_merge_or_reuse += 1;
                    continue;
                }
                ArrConflictPolicy::ReuseIdentical => {
                    let pref = prefixed_name(&mapped_name, kind, 128);
                    let pref_key = pref.to_ascii_lowercase();
                    if let Some((pid, p_idx_id, psig)) = by_name.get(&pref_key)
                        && psig == &mapped_sig
                    {
                        if will_import_indexers
                            && p_idx_id.is_none()
                            && let Some(src_idx_id) = mapped.source_indexer_id
                        {
                            indexer_links.push((*pid, i64::from(src_idx_id), pref.clone()));
                        }
                        report.release_profiles.to_merge_or_reuse += 1;
                        continue;
                    }
                    (unique_prefixed_name(&mapped_name, kind, &mut used_names, 128), true)
                }
                ArrConflictPolicy::PrefixWithSource => {
                    (unique_prefixed_name(&mapped_name, kind, &mut used_names, 128), true)
                }
                ArrConflictPolicy::Skip => {
                    report.release_profiles.to_skip += 1;
                    continue;
                }
            },
        };

        let inserted = release_profiles::ActiveModel {
            name: Set(final_name.clone()),
            enabled: Set(mapped.enabled),
            media_type: Set(mapped.media_type),
            required_json: Set(mapped_sig.required_json.clone()),
            ignored_json: Set(mapped_sig.ignored_json.clone()),
            indexer_id: Set(None),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        }
        .insert(tx)
        .await?;

        if will_import_indexers
            && let Some(src_idx_id) = mapped.source_indexer_id
        {
            indexer_links.push((inserted.id, i64::from(src_idx_id), final_name.clone()));
        }

        let mut seen_tag_ids = BTreeSet::new();
        for src_tid in mapped.source_tag_ids {
            if let Some(&local_tid) = tag_map.get(&src_tid)
                && seen_tag_ids.insert(local_tid)
            {
                release_profile_tags::ActiveModel {
                    release_profile_id: Set(inserted.id),
                    tag_id: Set(local_tid),
                }
                .insert(tx)
                .await?;
            }
        }
        by_name.insert(final_name.to_ascii_lowercase(), (inserted.id, None, mapped_sig));
        if is_rename {
            report.release_profiles.to_rename += 1;
        } else {
            report.release_profiles.to_create += 1;
        }
    }
    Ok(indexer_links)
}

async fn commit_remote_path_mappings_tx(
    tx: &DatabaseTransaction,
    rpms: &[marquee_integrations::arr_import::ArrRemotePathMapping],
    report: &mut ArrMigrationReport,
) -> Result<(), CoreError> {
    let mut existing: BTreeSet<(String, String)> = remote_path_mappings::Entity::find()
        .all(tx)
        .await?
        .into_iter()
        .map(|r| (r.host.to_ascii_lowercase(), r.remote_path.to_ascii_lowercase()))
        .collect();
    let now = Utc::now().fixed_offset();
    for rpm in rpms {
        let host = rpm.host.trim();
        let remote = rpm.remote_path.trim();
        let local = rpm.local_path.trim();
        if host.is_empty() || remote.is_empty() || local.is_empty() {
            report.remote_path_mappings.to_skip += 1;
            continue;
        }
        let key = (host.to_ascii_lowercase(), remote.to_ascii_lowercase());
        if !existing.insert(key) {
            report.remote_path_mappings.to_merge_or_reuse += 1;
            continue;
        }
        remote_path_mappings::ActiveModel {
            host: Set(truncate_chars(host, 255)),
            remote_path: Set(truncate_chars(remote, 512)),
            local_path: Set(truncate_chars(local, 512)),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        }
        .insert(tx)
        .await?;
        report.remote_path_mappings.to_create += 1;
    }
    Ok(())
}

/// Applies imported Naming & Media Management settings (and optional `read_only_mode` cutover).
/// Validates remote optional fields individually so invalid `*arr` values degrade to warnings
/// instead of aborting the migration or preventing `read_only_mode` cutover.
#[allow(clippy::too_many_arguments)]
pub(super) async fn apply_naming_and_management(
    db: &DbPools,
    config_store: &ConfigStore,
    settings: &SettingsService,
    data_dir: &Path,
    snap: &ArrCoreSnapshot,
    cutover_mode: ArrCutoverMode,
    import_naming: bool,
    report: &mut ArrMigrationReport,
) -> Result<(), CoreError> {
    let mut cfg = load_media_management_config(config_store).await?;

    // Persist safe read-only cutover independently first so remote config errors cannot block it.
    if cutover_mode == ArrCutoverMode::EnableReadOnlyMode {
        cfg.read_only_mode = true;
        save_media_management_config_with_data_dir(config_store, cfg.clone(), Some(data_dir)).await?;
        report.read_only_mode_enabled = true;
    }

    if !import_naming {
        return Ok(());
    }

    let (mut overlay, warnings) = map_arr_naming_and_management(
        snap.naming_config.as_ref(),
        snap.media_management_config.as_ref(),
        snap.source_kind,
    );
    report.warnings.extend(warnings);

    let existing_roots: Vec<String> = root_folders::Entity::find()
        .all(db.read().conn())
        .await?
        .into_iter()
        .map(|r| r.path)
        .collect();
    validate_remote_management_overlay(&mut overlay, data_dir, &existing_roots, &mut report.warnings)
        .await;

    let mut changed = false;
    macro_rules! apply_opt {
        ($field:ident) => {
            if let Some(v) = overlay.$field {
                cfg.$field = v;
                changed = true;
            }
        };
    }
    apply_opt!(rename_movies);
    apply_opt!(rename_episodes);
    apply_opt!(replace_illegal_characters);
    apply_opt!(colon_replacement);
    apply_opt!(custom_colon_replacement);
    apply_opt!(multi_episode_style);
    apply_opt!(movie_folder_format);
    apply_opt!(movie_file_format);
    apply_opt!(series_folder_format);
    apply_opt!(season_folder_format);
    apply_opt!(specials_folder_format);
    apply_opt!(standard_episode_format);
    apply_opt!(daily_episode_format);
    apply_opt!(anime_episode_format);
    apply_opt!(use_hardlinks);
    apply_opt!(import_extra_files);
    apply_opt!(extra_file_extensions);
    apply_opt!(recycle_bin_cleanup_days);
    apply_opt!(set_permissions);
    apply_opt!(chmod_folder);
    apply_opt!(chmod_file);
    apply_opt!(create_empty_folders);
    apply_opt!(delete_empty_folders);
    apply_opt!(minimum_free_space_mb);
    apply_opt!(unmonitor_deleted_media);
    apply_opt!(availability_delay_days);
    apply_opt!(episode_title_required);
    if overlay.recycle_bin_path.is_some() {
        cfg.recycle_bin_path = overlay.recycle_bin_path;
        changed = true;
    }
    if overlay.chown_group.is_some() {
        cfg.chown_group = overlay.chown_group;
        changed = true;
    }
    let propers_override = overlay.propers_repacks_policy;

    if changed
        && let Err(e) = save_media_management_config_with_data_dir(config_store, cfg, Some(data_dir)).await
    {
        report.warnings.push(format!(
            "Could not apply imported media management settings (kept previous settings): {e}"
        ));
    }
    if let Some(policy) = propers_override {
        let mut auto_cfg = settings.get_automation().await?;
        auto_cfg.propers_repacks_policy = policy;
        if let Err(e) = settings.update_automation(auto_cfg).await {
            report.warnings.push(format!(
                "Could not apply imported propers/repacks policy: {e}"
            ));
        }
    }
    Ok(())
}
