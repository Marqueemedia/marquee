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
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, Set,
};

use marquee_db::DbPools;
use marquee_db::entities::{
    custom_formats, delay_profile_tags, delay_profiles, quality_profile_format_scores,
    quality_profile_items, quality_profiles, release_profile_tags, release_profiles,
    remote_path_mappings, tags,
};
use marquee_integrations::arr_import::{
    ArrCoreSnapshot, ArrSourceKind, map_arr_custom_format, map_arr_delay_profile,
    map_arr_naming_and_management, map_arr_quality_profile, map_arr_release_profile,
};

use crate::config_store::ConfigStore;
use crate::error::CoreError;
use crate::media_fs::{load_media_management_config, save_media_management_config_with_data_dir};
use crate::settings::SettingsService;

use super::{
    ArrConflictPolicy, ArrCutoverMode, ArrMigrationReport, ArrMigrationScope,
};

pub(super) struct RuleCommitMaps {
    pub(super) tag_map: HashMap<i32, i64>,
    pub(super) profile_map: HashMap<i32, i64>,
    pub(super) profile_languages: HashMap<i32, String>,
}

fn unique_prefixed_name(base: &str, kind: ArrSourceKind, existing: &mut BTreeSet<String>) -> String {
    let candidate = format!("[{}] {base}", kind.display_name());
    if existing.insert(candidate.to_ascii_lowercase()) {
        return candidate;
    }
    for n in 2..=9999 {
        let numbered = format!("[{}] {base} ({n})", kind.display_name());
        if existing.insert(numbered.to_ascii_lowercase()) {
            return numbered;
        }
    }
    format!("[{}] {base} ({})", kind.display_name(), uuid::Uuid::new_v4().simple())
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
                let mut r = ArrMigrationReport::default();
                let mut warnings = Vec::new();
                let tag_map = commit_tags_tx(tx, &snap_tags, &mut r).await?;
                let mut profile_map = HashMap::new();
                let mut profile_languages = HashMap::new();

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
                    commit_release_profiles_tx(tx, &snap_rps, &tag_map, kind, policy, &mut r, &mut warnings).await?;
                }
                if imp_rpm {
                    commit_remote_path_mappings_tx(tx, &snap_rpms, &mut r).await?;
                }

                Ok::<_, CoreError>((
                    RuleCommitMaps {
                        tag_map,
                        profile_map,
                        profile_languages,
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
        let label = t.label.trim();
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
            name: Set(label.to_string()),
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
        if mapped.name.is_empty() {
            report.custom_formats.to_skip += 1;
            continue;
        }
        let cond_json = serde_json::to_string(&mapped.conditions).unwrap_or_else(|_| "[]".to_string());
        let key = mapped.name.to_ascii_lowercase();
        let (final_name, is_rename) = match by_name.get(&key) {
            None => {
                used_names.insert(key.clone());
                (mapped.name.clone(), false)
            }
            Some((existing_id, existing_cond)) => match policy {
                ArrConflictPolicy::ReuseIdentical if existing_cond == &cond_json => {
                    map.insert(mapped.source_id, *existing_id);
                    report.custom_formats.to_merge_or_reuse += 1;
                    continue;
                }
                ArrConflictPolicy::ReuseIdentical | ArrConflictPolicy::PrefixWithSource => {
                    (unique_prefixed_name(&mapped.name, kind, &mut used_names), true)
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
    let mut by_name: HashMap<String, i64> = HashMap::new();
    let mut used_names: BTreeSet<String> = BTreeSet::new();
    for r in rows {
        let low = r.name.to_ascii_lowercase();
        used_names.insert(low.clone());
        by_name.insert(low, r.id);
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
        if mapped.name.is_empty() {
            report.quality_profiles.to_skip += 1;
            continue;
        }
        let key = mapped.name.to_ascii_lowercase();
        let (final_name, is_rename) = match by_name.get(&key) {
            None => {
                used_names.insert(key.clone());
                (mapped.name.clone(), false)
            }
            Some(&existing_id) => match policy {
                ArrConflictPolicy::ReuseIdentical => {
                    profile_map.insert(mapped.source_id, existing_id);
                    report.quality_profiles.to_merge_or_reuse += 1;
                    continue;
                }
                ArrConflictPolicy::PrefixWithSource => {
                    (unique_prefixed_name(&mapped.name, kind, &mut used_names), true)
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
            language: Set(lang_val),
            mode: Set("advanced".to_string()),
            upgrade_allowed: Set(mapped.upgrade_allowed),
            cutoff_quality: Set(mapped.cutoff_quality),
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
                quality_name: Set(tier.name),
                group_name: Set(tier.group),
                allowed: Set(tier.allowed),
                min_mb_per_min: Set(tier.min_mb_per_min),
                max_mb_per_min: Set(tier.max_mb_per_min),
                preferred_mb_per_min: Set(tier.preferred_mb_per_min),
                ..Default::default()
            }
            .insert(tx)
            .await?;
        }
        for (src_cf_id, score) in mapped.format_scores {
            if let Some(&local_cf_id) = cf_map.get(&src_cf_id) {
                quality_profile_format_scores::ActiveModel {
                    quality_profile_id: Set(inserted.id),
                    custom_format_id: Set(local_cf_id),
                    score: Set(score),
                }
                .insert(tx)
                .await?;
            }
        }

        by_name.insert(final_name.to_ascii_lowercase(), inserted.id);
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
    let mut used_names: BTreeSet<String> = rows.iter().map(|r| r.name.to_ascii_lowercase()).collect();
    let mut has_default_for_mt: BTreeSet<String> = rows
        .iter()
        .filter(|r| r.is_default)
        .map(|r| r.media_type.clone())
        .collect();
    let now = Utc::now().fixed_offset();

    for dp in arr_dps {
        let mapped = map_arr_delay_profile(dp, kind);
        let key = mapped.name.to_ascii_lowercase();
        let (final_name, is_rename) = if !used_names.contains(&key) {
            used_names.insert(key);
            (mapped.name.clone(), false)
        } else {
            match policy {
                ArrConflictPolicy::ReuseIdentical => {
                    report.delay_profiles.to_merge_or_reuse += 1;
                    continue;
                }
                ArrConflictPolicy::PrefixWithSource => {
                    (unique_prefixed_name(&mapped.name, kind, &mut used_names), true)
                }
                ArrConflictPolicy::Skip => {
                    report.delay_profiles.to_skip += 1;
                    continue;
                }
            }
        };

        let is_default = mapped.source_tag_ids.is_empty()
            && !has_default_for_mt.contains(&mapped.media_type);
        if is_default {
            has_default_for_mt.insert(mapped.media_type.clone());
        }

        let inserted = delay_profiles::ActiveModel {
            name: Set(final_name),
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

        for src_tid in mapped.source_tag_ids {
            if let Some(&local_tid) = tag_map.get(&src_tid) {
                delay_profile_tags::ActiveModel {
                    delay_profile_id: Set(inserted.id),
                    tag_id: Set(local_tid),
                }
                .insert(tx)
                .await?;
            }
        }
        if is_rename {
            report.delay_profiles.to_rename += 1;
        } else {
            report.delay_profiles.to_create += 1;
        }
    }
    Ok(())
}

async fn commit_release_profiles_tx(
    tx: &DatabaseTransaction,
    arr_rps: &[marquee_integrations::arr_import::ArrReleaseProfile],
    tag_map: &HashMap<i32, i64>,
    kind: ArrSourceKind,
    policy: ArrConflictPolicy,
    report: &mut ArrMigrationReport,
    warnings: &mut Vec<String>,
) -> Result<(), CoreError> {
    let mut used_names: BTreeSet<String> = release_profiles::Entity::find()
        .all(tx)
        .await?
        .into_iter()
        .map(|r| r.name.to_ascii_lowercase())
        .collect();
    let now = Utc::now().fixed_offset();

    for rp in arr_rps {
        let (mapped, w) = map_arr_release_profile(rp);
        warnings.extend(w);
        if mapped.source_indexer_id.is_some() {
            warnings.push(format!(
                "Release Profile '{}': cleared indexer scope (indexers migrate in Phase 2)",
                mapped.name
            ));
        }
        let key = mapped.name.to_ascii_lowercase();
        let (final_name, is_rename) = if !used_names.contains(&key) {
            used_names.insert(key);
            (mapped.name.clone(), false)
        } else {
            match policy {
                ArrConflictPolicy::ReuseIdentical => {
                    report.release_profiles.to_merge_or_reuse += 1;
                    continue;
                }
                ArrConflictPolicy::PrefixWithSource => {
                    (unique_prefixed_name(&mapped.name, kind, &mut used_names), true)
                }
                ArrConflictPolicy::Skip => {
                    report.release_profiles.to_skip += 1;
                    continue;
                }
            }
        };

        let inserted = release_profiles::ActiveModel {
            name: Set(final_name),
            enabled: Set(mapped.enabled),
            media_type: Set(mapped.media_type),
            required_json: Set(serde_json::to_string(&mapped.required).unwrap_or_else(|_| "[]".to_string())),
            ignored_json: Set(serde_json::to_string(&mapped.ignored).unwrap_or_else(|_| "[]".to_string())),
            indexer_id: Set(None),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        }
        .insert(tx)
        .await?;

        for src_tid in mapped.source_tag_ids {
            if let Some(&local_tid) = tag_map.get(&src_tid) {
                release_profile_tags::ActiveModel {
                    release_profile_id: Set(inserted.id),
                    tag_id: Set(local_tid),
                }
                .insert(tx)
                .await?;
            }
        }
        if is_rename {
            report.release_profiles.to_rename += 1;
        } else {
            report.release_profiles.to_create += 1;
        }
    }
    Ok(())
}

async fn commit_remote_path_mappings_tx(
    tx: &DatabaseTransaction,
    rpms: &[marquee_integrations::arr_import::ArrRemotePathMapping],
    report: &mut ArrMigrationReport,
) -> Result<(), CoreError> {
    let now = Utc::now().fixed_offset();
    for rpm in rpms {
        let host = rpm.host.trim();
        let remote = rpm.remote_path.trim();
        let local = rpm.local_path.trim();
        if host.is_empty() || remote.is_empty() || local.is_empty() {
            report.remote_path_mappings.to_skip += 1;
            continue;
        }
        let exists = remote_path_mappings::Entity::find()
            .filter(remote_path_mappings::Column::Host.eq(host))
            .filter(remote_path_mappings::Column::RemotePath.eq(remote))
            .one(tx)
            .await?;
        if exists.is_some() {
            report.remote_path_mappings.to_merge_or_reuse += 1;
            continue;
        }
        remote_path_mappings::ActiveModel {
            host: Set(host.to_string()),
            remote_path: Set(remote.to_string()),
            local_path: Set(local.to_string()),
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
pub(super) async fn apply_naming_and_management(
    config_store: &ConfigStore,
    settings: &SettingsService,
    data_dir: &Path,
    snap: &ArrCoreSnapshot,
    cutover_mode: ArrCutoverMode,
    import_naming: bool,
    report: &mut ArrMigrationReport,
) -> Result<(), CoreError> {
    let mut cfg = load_media_management_config(config_store).await?;
    let mut changed = false;
    let mut propers_override = None;

    if import_naming {
        let (overlay, warnings) = map_arr_naming_and_management(
            snap.naming_config.as_ref(),
            snap.media_management_config.as_ref(),
            snap.source_kind,
        );
        report.warnings.extend(warnings);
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
        propers_override = overlay.propers_repacks_policy;
    }

    if cutover_mode == ArrCutoverMode::EnableReadOnlyMode {
        cfg.read_only_mode = true;
        changed = true;
        report.read_only_mode_enabled = true;
    }
    if changed {
        save_media_management_config_with_data_dir(config_store, cfg, Some(data_dir)).await?;
    }
    if let Some(policy) = propers_override {
        let mut auto_cfg = settings.get_automation().await?;
        auto_cfg.propers_repacks_policy = policy;
        settings.update_automation(auto_cfg).await?;
    }
    Ok(())
}
