//! Strictly read-only inspection and dry-run preview for live Sonarr/Radarr migrations.
//!
//! Owns `ArrMigrationService::inspect` and `ArrMigrationService::preview`. Does *not* mutate
//! any database table or persist credentials (`commit_rules`, `commit_catalog`).
//! Invariants: uses `ReadDb` only; aggregates compatibility warnings from `marquee-integrations`
//! mappers before committing anything.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use sea_orm::EntityTrait;

use marquee_db::entities::{
    custom_formats, delay_profile_tags, delay_profiles, quality_profile_format_scores,
    quality_profile_items, quality_profiles, release_profile_tags, release_profiles,
    remote_path_mappings, root_folders, tags,
};
use marquee_integrations::arr_import::{
    map_arr_custom_format, map_arr_delay_profile, map_arr_naming_and_management,
    map_arr_quality_profile, map_arr_release_profile,
};

use crate::error::CoreError;

use super::commit_rules::{
    dp_sig_from_db, dp_sig_from_mapped, qp_sig_from_db, qp_sig_from_mapped, rp_sig_from_db,
    rp_sig_from_mapped, validate_remote_management_overlay,
};
use super::{
    ArrConflictPolicy, ArrInspectRequest, ArrInspectResponse, ArrMigrationEntityDiff,
    ArrMigrationPlanRequest, ArrMigrationPreview, ArrMigrationService, ArrPhase2InfraCounts,
    map_arr_client_error, truncate_chars,
};

impl ArrMigrationService {
    /// Connects to a live Sonarr/Radarr instance and returns inventory counts and warnings
    /// without mutating the database or storing the API key.
    pub async fn inspect(&self, req: ArrInspectRequest) -> Result<ArrInspectResponse, CoreError> {
        let client = self.build_client(&req.base_url, req.api_key, req.allow_insecure_tls)?;
        let snap = client
            .inspect(req.source_kind)
            .await
            .map_err(map_arr_client_error)?;
        Ok(ArrInspectResponse {
            source_kind: snap.source_kind,
            status: snap.status,
            root_folders: snap.root_folders,
            tags_count: snap.tags.len() as u64,
            quality_definitions_count: snap.quality_definitions.len() as u64,
            custom_formats_count: snap.custom_formats.len() as u64,
            quality_profiles_count: snap.quality_profiles.len() as u64,
            delay_profiles_count: snap.delay_profiles.len() as u64,
            release_profiles_count: snap.release_profiles.len() as u64,
            remote_path_mappings_count: snap.remote_path_mappings.len() as u64,
            movies_count: snap.movies_count,
            movie_files_count: snap.movie_files_count,
            series_count: snap.series_count,
            episode_files_count: snap.episode_files_count,
            collections_count: snap.collections_count,
            exclusions_count: snap.exclusions_count,
            blocklist_total: snap.blocklist_total,
            phase2_infra: ArrPhase2InfraCounts {
                download_clients: snap.download_clients_count,
                indexers: snap.indexers_count,
                prowlarr_indexers: snap.prowlarr_indexers_count,
                notifications: snap.notifications_count,
                import_lists: snap.import_lists_count,
            },
            warnings: snap.warnings,
        })
    }

    /// Computes a dry-run diff and compatibility report against current DB state (`ReadDb` only).
    pub async fn preview(
        &self,
        req: ArrMigrationPlanRequest,
    ) -> Result<ArrMigrationPreview, CoreError> {
        let client = self.build_client(&req.base_url, req.api_key, req.allow_insecure_tls)?;
        let snap = client
            .inspect(req.source_kind)
            .await
            .map_err(map_arr_client_error)?;
        let mut warnings = snap.warnings;
        let (mut root_mapping_issues, map_warnings) = self
            .validate_root_mappings(snap.source_kind, &req.root_mappings)
            .await?;
        if req.scope.import_catalog_and_files && req.root_mappings.is_empty() {
            root_mapping_issues.push(
                "At least one root folder mapping is required to import catalog and files"
                    .to_string(),
            );
        }
        warnings.extend(map_warnings);

        let conn = self.db.read().conn();
        let tag_rows = tags::Entity::find().all(conn).await?;
        let existing_tags: BTreeSet<String> = tag_rows
            .iter()
            .map(|r| r.name.to_ascii_lowercase())
            .collect();
        let tag_names_by_id: HashMap<i64, String> = tag_rows
            .into_iter()
            .map(|r| (r.id, r.name.to_ascii_lowercase()))
            .collect();
        let cf_rows = custom_formats::Entity::find().all(conn).await?;
        let cf_names_by_id: HashMap<i64, String> = cf_rows
            .iter()
            .map(|r| (r.id, r.name.clone()))
            .collect();
        let existing_cfs: BTreeMap<String, String> = cf_rows
            .into_iter()
            .map(|r| (r.name.to_ascii_lowercase(), r.conditions_json))
            .collect();
        let qp_rows = quality_profiles::Entity::find().all(conn).await?;
        let qp_items = quality_profile_items::Entity::find().all(conn).await?;
        let qp_scores = quality_profile_format_scores::Entity::find().all(conn).await?;
        let mut items_by_qp: HashMap<i64, Vec<quality_profile_items::Model>> = HashMap::new();
        for item in qp_items {
            items_by_qp.entry(item.quality_profile_id).or_default().push(item);
        }
        let mut scores_by_qp: HashMap<i64, Vec<quality_profile_format_scores::Model>> = HashMap::new();
        for score in qp_scores {
            scores_by_qp.entry(score.quality_profile_id).or_default().push(score);
        }
        let existing_qps: HashMap<String, _> = qp_rows
            .into_iter()
            .map(|r| {
                let sig = qp_sig_from_db(
                    &r,
                    items_by_qp.get(&r.id).map(Vec::as_slice).unwrap_or(&[]),
                    scores_by_qp.get(&r.id).map(Vec::as_slice).unwrap_or(&[]),
                    &cf_names_by_id,
                );
                (r.name.to_ascii_lowercase(), sig)
            })
            .collect();
        let dp_rows = delay_profiles::Entity::find().all(conn).await?;
        let dp_tags = delay_profile_tags::Entity::find().all(conn).await?;
        let mut tags_by_dp: HashMap<i64, BTreeSet<String>> = HashMap::new();
        for dt in dp_tags {
            if let Some(tn) = tag_names_by_id.get(&dt.tag_id) {
                tags_by_dp.entry(dt.delay_profile_id).or_default().insert(tn.clone());
            }
        }
        let existing_dps: HashMap<String, _> = dp_rows
            .into_iter()
            .map(|r| {
                let sig = dp_sig_from_db(&r, tags_by_dp.remove(&r.id).unwrap_or_default());
                (r.name.to_ascii_lowercase(), sig)
            })
            .collect();
        let rp_rows = release_profiles::Entity::find().all(conn).await?;
        let rp_tags = release_profile_tags::Entity::find().all(conn).await?;
        let mut tags_by_rp: HashMap<i64, BTreeSet<String>> = HashMap::new();
        for rt in rp_tags {
            if let Some(tn) = tag_names_by_id.get(&rt.tag_id) {
                tags_by_rp.entry(rt.release_profile_id).or_default().insert(tn.clone());
            }
        }
        let existing_rps: HashMap<String, _> = rp_rows
            .into_iter()
            .map(|r| {
                let sig = rp_sig_from_db(&r, tags_by_rp.remove(&r.id).unwrap_or_default());
                (r.name.to_ascii_lowercase(), sig)
            })
            .collect();
        let existing_rpms: BTreeSet<(String, String)> = remote_path_mappings::Entity::find()
            .all(conn)
            .await?
            .into_iter()
            .map(|r| (r.host.to_ascii_lowercase(), r.remote_path.to_ascii_lowercase()))
            .collect();
        let existing_root_paths: Vec<String> = root_folders::Entity::find()
            .all(conn)
            .await?
            .into_iter()
            .map(|r| r.path)
            .collect();

        let src_tag_names: HashMap<i32, String> = snap
            .tags
            .iter()
            .map(|t| (t.id, truncate_chars(t.label.trim(), 64).to_ascii_lowercase()))
            .collect();
        let src_cf_names: HashMap<i32, String> = snap
            .custom_formats
            .iter()
            .map(|c| (c.id, truncate_chars(c.name.trim(), 128).to_ascii_lowercase()))
            .collect();

        let mut tags_diff = ArrMigrationEntityDiff::default();
        for t in &snap.tags {
            let key = truncate_chars(t.label.trim(), 64).to_ascii_lowercase();
            if key.is_empty() {
                tags_diff.to_skip += 1;
            } else if existing_tags.contains(&key) {
                tags_diff.to_merge_or_reuse += 1;
            } else {
                tags_diff.to_create += 1;
            }
        }

        let mut cf_diff = ArrMigrationEntityDiff::default();
        let mut qp_diff = ArrMigrationEntityDiff::default();
        let pref_prefix = format!("[{}] ", snap.source_kind.display_name());
        if req.scope.import_quality_and_cfs {
            for cf in &snap.custom_formats {
                match map_arr_custom_format(cf, snap.source_kind) {
                    Ok((mapped, w)) => {
                        warnings.extend(w);
                        let name = truncate_chars(mapped.name.trim(), 128);
                        if name.is_empty() {
                            cf_diff.to_skip += 1;
                            continue;
                        }
                        let key = name.to_ascii_lowercase();
                        let cond_json =
                            serde_json::to_string(&mapped.conditions).unwrap_or_default();
                        match existing_cfs.get(&key) {
                            None => cf_diff.to_create += 1,
                            Some(existing_json) => match req.conflict_policy {
                                ArrConflictPolicy::ReuseIdentical if existing_json == &cond_json => {
                                    cf_diff.to_merge_or_reuse += 1;
                                }
                                ArrConflictPolicy::ReuseIdentical => {
                                    let avail = 128usize.saturating_sub(pref_prefix.chars().count());
                                    let pref_key = format!("{pref_prefix}{}", truncate_chars(&name, avail)).to_ascii_lowercase();
                                    if existing_cfs.get(&pref_key) == Some(&cond_json) {
                                        cf_diff.to_merge_or_reuse += 1;
                                    } else {
                                        cf_diff.to_rename += 1;
                                    }
                                }
                                ArrConflictPolicy::PrefixWithSource => cf_diff.to_rename += 1,
                                ArrConflictPolicy::Skip => cf_diff.to_skip += 1,
                            },
                        }
                    }
                    Err(reason) => {
                        warnings.push(reason);
                        cf_diff.to_skip += 1;
                    }
                }
            }

            for qp in &snap.quality_profiles {
                let (mapped, w) =
                    map_arr_quality_profile(qp, &snap.quality_definitions, snap.source_kind);
                warnings.extend(w);
                let name = truncate_chars(mapped.name.trim(), 128);
                if name.is_empty() {
                    qp_diff.to_skip += 1;
                    continue;
                }
                let sig = qp_sig_from_mapped(&mapped, &|cid| src_cf_names.get(&cid).cloned());
                let key = name.to_ascii_lowercase();
                match existing_qps.get(&key) {
                    None => qp_diff.to_create += 1,
                    Some(existing_sig) => match req.conflict_policy {
                        ArrConflictPolicy::ReuseIdentical if existing_sig == &sig => {
                            qp_diff.to_merge_or_reuse += 1;
                        }
                        ArrConflictPolicy::ReuseIdentical => {
                            let avail = 128usize.saturating_sub(pref_prefix.chars().count());
                            let pref_key = format!("{pref_prefix}{}", truncate_chars(&name, avail)).to_ascii_lowercase();
                            if existing_qps.get(&pref_key) == Some(&sig) {
                                qp_diff.to_merge_or_reuse += 1;
                            } else {
                                qp_diff.to_rename += 1;
                            }
                        }
                        ArrConflictPolicy::PrefixWithSource => qp_diff.to_rename += 1,
                        ArrConflictPolicy::Skip => qp_diff.to_skip += 1,
                    },
                }
            }
        }

        let mut dp_diff = ArrMigrationEntityDiff::default();
        let mut rp_diff = ArrMigrationEntityDiff::default();
        if req.scope.import_delay_and_release_profiles {
            for dp in &snap.delay_profiles {
                let mapped = map_arr_delay_profile(dp, snap.source_kind);
                let name = truncate_chars(mapped.name.trim(), 128);
                let sig = dp_sig_from_mapped(&mapped, &|tid| src_tag_names.get(&tid).cloned());
                let key = name.to_ascii_lowercase();
                match existing_dps.get(&key) {
                    None => dp_diff.to_create += 1,
                    Some(existing_sig) => match req.conflict_policy {
                        ArrConflictPolicy::ReuseIdentical if existing_sig == &sig => {
                            dp_diff.to_merge_or_reuse += 1;
                        }
                        ArrConflictPolicy::ReuseIdentical => {
                            let avail = 128usize.saturating_sub(pref_prefix.chars().count());
                            let pref_key = format!("{pref_prefix}{}", truncate_chars(&name, avail)).to_ascii_lowercase();
                            if existing_dps.get(&pref_key) == Some(&sig) {
                                dp_diff.to_merge_or_reuse += 1;
                            } else {
                                dp_diff.to_rename += 1;
                            }
                        }
                        ArrConflictPolicy::PrefixWithSource => dp_diff.to_rename += 1,
                        ArrConflictPolicy::Skip => dp_diff.to_skip += 1,
                    },
                }
            }
            for rp in &snap.release_profiles {
                let (mapped, w) = map_arr_release_profile(rp);
                warnings.extend(w);
                let name = truncate_chars(mapped.name.trim(), 128);
                if mapped.source_indexer_id.is_some() {
                    warnings.push(format!(
                        "Release Profile '{}': indexer scope will be cleared until Phase 2 migrates indexers",
                        name
                    ));
                }
                let sig = rp_sig_from_mapped(&mapped, &|tid| src_tag_names.get(&tid).cloned());
                let key = name.to_ascii_lowercase();
                match existing_rps.get(&key) {
                    None => rp_diff.to_create += 1,
                    Some(existing_sig) => match req.conflict_policy {
                        ArrConflictPolicy::ReuseIdentical if existing_sig == &sig => {
                            rp_diff.to_merge_or_reuse += 1;
                        }
                        ArrConflictPolicy::ReuseIdentical => {
                            let avail = 128usize.saturating_sub(pref_prefix.chars().count());
                            let pref_key = format!("{pref_prefix}{}", truncate_chars(&name, avail)).to_ascii_lowercase();
                            if existing_rps.get(&pref_key) == Some(&sig) {
                                rp_diff.to_merge_or_reuse += 1;
                            } else {
                                rp_diff.to_rename += 1;
                            }
                        }
                        ArrConflictPolicy::PrefixWithSource => rp_diff.to_rename += 1,
                        ArrConflictPolicy::Skip => rp_diff.to_skip += 1,
                    },
                }
            }
        }

        let mut rpm_diff = ArrMigrationEntityDiff::default();
        if req.scope.import_remote_path_mappings {
            for rpm in &snap.remote_path_mappings {
                let key = (
                    rpm.host.trim().to_ascii_lowercase(),
                    rpm.remote_path.trim().to_ascii_lowercase(),
                );
                if existing_rpms.contains(&key) {
                    rpm_diff.to_merge_or_reuse += 1;
                } else {
                    rpm_diff.to_create += 1;
                }
            }
        }

        if req.scope.import_naming_and_management {
            if snap
                .media_management_config
                .as_ref()
                .is_some_and(|m| m.use_script_import == Some(true))
            {
                warnings.push(
                    "Source server has custom script import enabled; Marquee does not execute external import scripts"
                        .to_string(),
                );
            }
            let (mut overlay, w) = map_arr_naming_and_management(
                snap.naming_config.as_ref(),
                snap.media_management_config.as_ref(),
                snap.source_kind,
            );
            warnings.extend(w);
            validate_remote_management_overlay(
                &mut overlay,
                self.data_dir.as_path(),
                &existing_root_paths,
                &mut warnings,
            )
            .await;
        }

        if snap.prowlarr_indexers_count > 0 {
            warnings.push(format!(
                "Detected {} Prowlarr-managed indexer(s); connect Prowlarr directly in Settings → Indexers instead of recreating proxies",
                snap.prowlarr_indexers_count
            ));
        }

        let media_items_count = if snap.source_kind.is_sonarr() {
            snap.series_count
        } else {
            snap.movies_count
        };
        let files_count = if snap.source_kind.is_sonarr() {
            snap.episode_files_count
        } else {
            snap.movie_files_count
        };

        Ok(ArrMigrationPreview {
            source_kind: snap.source_kind,
            status: snap.status,
            tags: tags_diff,
            custom_formats: cf_diff,
            quality_profiles: qp_diff,
            delay_profiles: dp_diff,
            release_profiles: rp_diff,
            remote_path_mappings: rpm_diff,
            collections: ArrMigrationEntityDiff {
                to_create: if req.scope.import_catalog_and_files {
                    snap.collections_count
                } else {
                    0
                },
                ..Default::default()
            },
            media_items: ArrMigrationEntityDiff {
                to_create: if req.scope.import_catalog_and_files {
                    media_items_count
                } else {
                    0
                },
                ..Default::default()
            },
            version_targets: ArrMigrationEntityDiff {
                to_create: if req.scope.import_catalog_and_files {
                    media_items_count
                } else {
                    0
                },
                ..Default::default()
            },
            media_files: ArrMigrationEntityDiff {
                to_create: if req.scope.import_catalog_and_files {
                    files_count
                } else {
                    0
                },
                ..Default::default()
            },
            exclusions: ArrMigrationEntityDiff {
                to_create: if req.scope.import_exclusions_and_blocklist {
                    snap.exclusions_count
                } else {
                    0
                },
                ..Default::default()
            },
            blocklist: ArrMigrationEntityDiff {
                to_create: if req.scope.import_exclusions_and_blocklist {
                    snap.blocklist_total
                } else {
                    0
                },
                ..Default::default()
            },
            phase2_infra: ArrPhase2InfraCounts {
                download_clients: snap.download_clients_count,
                indexers: snap.indexers_count,
                prowlarr_indexers: snap.prowlarr_indexers_count,
                notifications: snap.notifications_count,
                import_lists: snap.import_lists_count,
            },
            root_mapping_issues,
            warnings,
        })
    }
}
