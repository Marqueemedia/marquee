//! Strictly read-only inspection and dry-run preview for live Sonarr/Radarr migrations.
//!
//! Owns `ArrMigrationService::inspect` and `ArrMigrationService::preview`. Does *not* mutate
//! any database table or persist credentials (`commit_rules`, `commit_catalog`).
//! Invariants: uses `ReadDb` only; aggregates compatibility warnings from `marquee-integrations`
//! mappers before committing anything.

use std::collections::{BTreeMap, BTreeSet};

use sea_orm::EntityTrait;

use marquee_db::entities::{
    custom_formats, delay_profiles, quality_profiles, release_profiles, remote_path_mappings, tags,
};
use marquee_integrations::arr_import::{
    map_arr_custom_format, map_arr_delay_profile, map_arr_naming_and_management,
    map_arr_quality_profile, map_arr_release_profile,
};

use crate::error::CoreError;

use super::{
    ArrConflictPolicy, ArrInspectRequest, ArrInspectResponse, ArrMigrationEntityDiff,
    ArrMigrationPlanRequest, ArrMigrationPreview, ArrMigrationService, ArrPhase2InfraCounts,
};

impl ArrMigrationService {
    /// Connects to a live Sonarr/Radarr instance and returns inventory counts and warnings
    /// without mutating the database or storing the API key.
    pub async fn inspect(&self, req: ArrInspectRequest) -> Result<ArrInspectResponse, CoreError> {
        let client = self.build_client(&req.base_url, req.api_key, req.allow_insecure_tls)?;
        let snap = client
            .inspect(req.source_kind)
            .await
            .map_err(|e| CoreError::External(e.to_string()))?;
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
            .map_err(|e| CoreError::External(e.to_string()))?;
        let mut warnings = snap.warnings;
        let (root_mapping_issues, map_warnings) = self
            .validate_root_mappings(snap.source_kind, &req.root_mappings)
            .await?;
        warnings.extend(map_warnings);

        let conn = self.db.read().conn();
        let existing_tags: BTreeSet<String> = tags::Entity::find()
            .all(conn)
            .await?
            .into_iter()
            .map(|r| r.name.to_ascii_lowercase())
            .collect();
        let existing_cfs: BTreeMap<String, String> = custom_formats::Entity::find()
            .all(conn)
            .await?
            .into_iter()
            .map(|r| (r.name.to_ascii_lowercase(), r.conditions_json))
            .collect();
        let existing_qps: BTreeSet<String> = quality_profiles::Entity::find()
            .all(conn)
            .await?
            .into_iter()
            .map(|r| r.name.to_ascii_lowercase())
            .collect();
        let existing_dps: BTreeSet<String> = delay_profiles::Entity::find()
            .all(conn)
            .await?
            .into_iter()
            .map(|r| r.name.to_ascii_lowercase())
            .collect();
        let existing_rps: BTreeSet<String> = release_profiles::Entity::find()
            .all(conn)
            .await?
            .into_iter()
            .map(|r| r.name.to_ascii_lowercase())
            .collect();
        let existing_rpms: BTreeSet<(String, String)> = remote_path_mappings::Entity::find()
            .all(conn)
            .await?
            .into_iter()
            .map(|r| (r.host.to_ascii_lowercase(), r.remote_path.to_ascii_lowercase()))
            .collect();

        let mut tags_diff = ArrMigrationEntityDiff::default();
        for t in &snap.tags {
            let key = t.label.trim().to_ascii_lowercase();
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
        if req.scope.import_quality_and_cfs {
            for cf in &snap.custom_formats {
                match map_arr_custom_format(cf, snap.source_kind) {
                    Ok((mapped, w)) => {
                        warnings.extend(w);
                        let key = mapped.name.to_ascii_lowercase();
                        let cond_json =
                            serde_json::to_string(&mapped.conditions).unwrap_or_default();
                        match existing_cfs.get(&key) {
                            None => cf_diff.to_create += 1,
                            Some(existing_json) => match req.conflict_policy {
                                ArrConflictPolicy::ReuseIdentical if existing_json == &cond_json => {
                                    cf_diff.to_merge_or_reuse += 1;
                                }
                                ArrConflictPolicy::ReuseIdentical
                                | ArrConflictPolicy::PrefixWithSource => cf_diff.to_rename += 1,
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
                let key = mapped.name.to_ascii_lowercase();
                if existing_qps.contains(&key) {
                    match req.conflict_policy {
                        ArrConflictPolicy::ReuseIdentical => qp_diff.to_merge_or_reuse += 1,
                        ArrConflictPolicy::PrefixWithSource => qp_diff.to_rename += 1,
                        ArrConflictPolicy::Skip => qp_diff.to_skip += 1,
                    }
                } else {
                    qp_diff.to_create += 1;
                }
            }
        }

        let mut dp_diff = ArrMigrationEntityDiff::default();
        let mut rp_diff = ArrMigrationEntityDiff::default();
        if req.scope.import_delay_and_release_profiles {
            for dp in &snap.delay_profiles {
                let mapped = map_arr_delay_profile(dp, snap.source_kind);
                if existing_dps.contains(&mapped.name.to_ascii_lowercase()) {
                    match req.conflict_policy {
                        ArrConflictPolicy::ReuseIdentical => dp_diff.to_merge_or_reuse += 1,
                        ArrConflictPolicy::PrefixWithSource => dp_diff.to_rename += 1,
                        ArrConflictPolicy::Skip => dp_diff.to_skip += 1,
                    }
                } else {
                    dp_diff.to_create += 1;
                }
            }
            for rp in &snap.release_profiles {
                let (mapped, w) = map_arr_release_profile(rp);
                warnings.extend(w);
                if mapped.source_indexer_id.is_some() {
                    warnings.push(format!(
                        "Release Profile '{}': indexer scope will be cleared until Phase 2 migrates indexers",
                        mapped.name
                    ));
                }
                if existing_rps.contains(&mapped.name.to_ascii_lowercase()) {
                    match req.conflict_policy {
                        ArrConflictPolicy::ReuseIdentical => rp_diff.to_merge_or_reuse += 1,
                        ArrConflictPolicy::PrefixWithSource => rp_diff.to_rename += 1,
                        ArrConflictPolicy::Skip => rp_diff.to_skip += 1,
                    }
                } else {
                    rp_diff.to_create += 1;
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
            let (_, w) = map_arr_naming_and_management(
                snap.naming_config.as_ref(),
                snap.media_management_config.as_ref(),
                snap.source_kind,
            );
            warnings.extend(w);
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
