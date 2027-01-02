//! Discovered-candidate indexing, version-target creation, and best-match profile assignment.
//!
//! Owns `index_discovered_candidate`, `assign_best_match_simple_profile`,
//! `merge_target_scan_report`, and `parse_candidate_hints`. Does *not* own TMDB/TVDB fetching
//! (`scanner::metadata_upsert`), target label picking (`scanner::label_picker`), or full library
//! walk orchestration (`scanner::library_scan`).
//! Invariants: attaches library `default_tag_ids` on target creation, propagates cancellation and
//! scan warnings from `scan_target_inner`, and reuses `ScanSessionCache`.

use marquee_db::entities::{libraries, media_files, media_items, version_targets};
use marquee_domain::parser::parse_release_name;
use marquee_domain::{
    LibraryId, MediaItemId, MediaType, QualityProfileId, SourceKind, VersionTargetId,
};
use marquee_integrations::metadata::{TmdbClient, TvdbClient};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QuerySelect};
use tokio_util::sync::CancellationToken;

use crate::error::CoreError;
use crate::targets::{CreateVersionTargetInput, UpdateVersionTargetInput};

use super::ScannerService;
use super::discovery::{extract_embedded_tmdb_id, extract_embedded_tvdb_id};
use super::library_scan::{BestMatchContext, CandidateHints, LibraryScanContext};
use super::types::{
    DiscoveredCandidate, LibraryScanReport, ScanOptions, ScanSessionCache, TargetScanReport,
};

impl ScannerService {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn index_discovered_candidate(
        &self,
        ctx: &LibraryScanContext,
        session: &ScanSessionCache,
        candidate: DiscoveredCandidate,
        hints: CandidateHints,
        tmdb_client: Option<&TmdbClient>,
        tvdb_client: Option<&TvdbClient>,
        opts: ScanOptions,
        cancel: &CancellationToken,
        report: &mut LibraryScanReport,
    ) -> Result<(), CoreError> {
        let upsert_outcome = self
            .match_and_upsert_discovered_item(
                ctx.media_type,
                ctx.default_episode_ordering,
                &hints.fallback_title,
                hints.fallback_year,
                hints.embedded_tmdb_id,
                hints.embedded_tvdb_id,
                tmdb_client,
                tvdb_client,
                &ctx.excluded_tmdb_ids,
                &ctx.excluded_tvdb_ids,
                cancel,
            )
            .await;

        let (media_item_id, was_tmdb_matched) = match upsert_outcome {
            Ok(Some(res)) => res,
            Ok(None) => return Ok(()), // Excluded via import_exclusions
            Err(err) if cancel.is_cancelled() => return Err(err),
            Err(err) => {
                tracing::warn!(
                    library_id = ctx.library.id,
                    folder = %candidate.folder_rel,
                    error = %err,
                    "failed to index discovered item"
                );
                report
                    .warnings
                    .push(format!("Failed to index '{}': {err}", candidate.folder_rel));
                report.unmatched_files.extend(candidate.files);
                return Ok(());
            }
        };

        if was_tmdb_matched {
            report.tmdb_matched += 1;
        } else {
            // Keep unmatched files reported for visibility & Fix Match workflows.
            report.unmatched_files.extend(candidate.files.clone());
        }

        // Guard against duplicate target creation if another scan or concurrent request
        // already registered this (root_folder_id, folder_path).
        let existing_target_id: Option<i64> = {
            let conn = self.db.read().conn();
            version_targets::Entity::find()
                .select_only()
                .column(version_targets::Column::Id)
                .filter(version_targets::Column::RootFolderId.eq(candidate.root_folder_id.as_i64()))
                .filter(version_targets::Column::FolderPath.eq(&candidate.folder_rel))
                .into_tuple()
                .one(conn)
                .await?
        };
        if let Some(existing_id) = existing_target_id {
            match self
                .scan_target_inner(
                    VersionTargetId::new(existing_id),
                    opts,
                    cancel.clone(),
                    Some(session),
                )
                .await
            {
                Ok((target_report, target_warnings, _)) => {
                    merge_target_scan_report(report, target_report);
                    report.warnings.extend(target_warnings);
                }
                Err(err) => {
                    if cancel.is_cancelled() {
                        return Err(err);
                    }
                    tracing::warn!(
                        library_id = ctx.library.id,
                        target_id = existing_id,
                        folder = %candidate.folder_rel,
                        error = %err,
                        "failed scanning existing target discovered during race guard"
                    );
                    report.warnings.push(format!(
                        "Existing target {existing_id} ('{}') scan failed: {err}",
                        candidate.folder_rel
                    ));
                }
            }
            return Ok(());
        }

        let target_scan_profile_id = if ctx.scan_profile_mode
            == marquee_domain::ScanProfileMode::LibraryDefault
            && ctx.media_type == MediaType::Series
            && ctx.library.default_daily_quality_profile_id.is_some()
        {
            let series_type = marquee_db::entities::series_details::Entity::find_by_id(
                media_item_id.as_i64(),
            )
            .one(self.db.read().conn())
            .await
            .ok()
            .flatten()
            .map(|sd| sd.series_type);
            crate::libraries::resolve_library_default_profile_id(
                &ctx.library,
                series_type.as_deref(),
            )
        } else {
            ctx.resolved_scan_profile_id
        };
        let initial_profile_label = target_scan_profile_id
            .and_then(|pid| ctx.profile_default_labels.get(&pid.as_i64()))
            .map(String::as_str);

        let target_label = self
            .pick_target_label(
                media_item_id,
                LibraryId::new(ctx.library.id),
                &ctx.library.name,
                ctx.scan_label_mode,
                ctx.library.scan_custom_label.as_deref(),
                hints.effective_edition.as_deref(),
                hints.effective_resolution.as_deref(),
                initial_profile_label,
                candidate.is_multi_version_sibling,
                &hints.leaf_name,
                None,
            )
            .await
            .unwrap_or_else(|_| "Default".to_string());

        let create_res = self
            .targets
            .create_target(CreateVersionTargetInput {
                media_item_id,
                library_id: LibraryId::new(ctx.library.id),
                root_folder_id: candidate.root_folder_id,
                label: target_label,
                folder_path: candidate.folder_rel.clone(),
                quality_profile_id: target_scan_profile_id,
                monitored: ctx.library.monitor_on_scan,
                monitor_preset: ctx.default_monitor_preset,
                monitor_new_items: marquee_domain::MonitorNewItems::All,
                edition: hints.effective_edition.clone(),
                preferred_language: None,
                minimum_availability: ctx.default_min_avail,
                use_season_folders: if candidate.is_standalone_file {
                    false
                } else {
                    ctx.library.default_use_season_folders
                },
                source_kind: SourceKind::Scan,
                tag_ids: ctx.default_tag_ids.clone(),
                inherit_library_defaults: false,
                inherit_library_default_tags: None,
            })
            .await;

        let created_target = match create_res {
            Ok(t) => t,
            Err(err) => {
                tracing::warn!(
                    library_id = ctx.library.id,
                    folder = %candidate.folder_rel,
                    error = %err,
                    "failed creating version target during scan"
                );
                report.warnings.push(format!(
                    "Failed creating target for '{}': {err}",
                    candidate.folder_rel
                ));
                return Ok(());
            }
        };

        report.items_discovered += 1;
        match self
            .scan_target_inner(
                created_target.summary.id,
                opts,
                cancel.clone(),
                Some(session),
            )
            .await
        {
            Ok((target_report, target_warnings, _)) => {
                merge_target_scan_report(report, target_report);
                report.warnings.extend(target_warnings);
                let best_match_profile_id = if let Some(ref best_match_ctx) = ctx.best_match_ctx {
                    self.assign_best_match_simple_profile(
                        &ctx.library,
                        ctx.media_type,
                        created_target.summary.id,
                        media_item_id,
                        best_match_ctx,
                        report,
                    )
                    .await
                } else {
                    None
                };
                let final_profile_label = best_match_profile_id
                    .or(target_scan_profile_id)
                    .and_then(|pid| ctx.profile_default_labels.get(&pid.as_i64()))
                    .map(String::as_str);
                self.refine_newly_scanned_target_label(
                    ctx,
                    created_target.summary.id,
                    media_item_id,
                    &created_target.summary.label,
                    hints.effective_edition.as_deref(),
                    initial_profile_label,
                    final_profile_label,
                    best_match_profile_id.is_some(),
                    candidate.is_multi_version_sibling,
                    &hints.leaf_name,
                    report,
                )
                .await;
            }
            Err(err) => {
                if cancel.is_cancelled() {
                    return Err(err);
                }
                tracing::warn!(
                    library_id = ctx.library.id,
                    target_id = %created_target.summary.id,
                    folder = %candidate.folder_rel,
                    error = %err,
                    "failed scanning newly created target"
                );
                report.warnings.push(format!(
                    "Newly discovered target '{}' scan failed: {err}",
                    candidate.folder_rel
                ));
            }
        }
        Ok(())
    }

    async fn assign_best_match_simple_profile(
        &self,
        library: &libraries::Model,
        media_type: MediaType,
        target_id: VersionTargetId,
        media_item_id: MediaItemId,
        best_match_ctx: &BestMatchContext,
        report: &mut LibraryScanReport,
    ) -> Option<QualityProfileId> {
        let (scanned_files, item_meta) = {
            let conn = self.db.read().conn();
            let files = media_files::Entity::find()
                .filter(media_files::Column::VersionTargetId.eq(target_id.as_i64()))
                .all(conn)
                .await
                .unwrap_or_default();
            let item = media_items::Entity::find_by_id(media_item_id.as_i64())
                .one(conn)
                .await
                .ok()
                .flatten();
            (files, item)
        };
        let runtime_mins = item_meta.as_ref().and_then(|m| m.runtime_mins);
        let original_language = item_meta
            .as_ref()
            .and_then(|m| m.original_language.as_deref());
        let match_files: Vec<marquee_domain::quality::ProfileMatchFile<'_>> = scanned_files
            .iter()
            .map(|f| {
                let name = f
                    .original_filename
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&f.relative_path);
                marquee_domain::quality::ProfileMatchFile {
                    release_name: name,
                    quality_tier: f.quality_tier.as_deref(),
                    size_bytes: u64::try_from(f.size_bytes).ok().filter(|&s| s > 0),
                    runtime_mins,
                    original_language,
                }
            })
            .collect();

        let series_type = if media_type == MediaType::Series {
            marquee_db::entities::series_details::Entity::find_by_id(media_item_id.as_i64())
                .one(self.db.read().conn())
                .await
                .ok()
                .flatten()
                .map(|sd| sd.series_type)
        } else {
            None
        };
        let fallback_profile_id =
            crate::libraries::resolve_library_default_profile_id(library, series_type.as_deref());
        if let Some(matched_pid) = marquee_domain::quality::select_best_matching_simple_profile(
            media_type.as_str(),
            &match_files,
            &best_match_ctx.simple_profiles,
            &best_match_ctx.ruleset,
            &best_match_ctx.bad_groups,
            fallback_profile_id,
        ) {
            match self
                .targets
                .update_target(
                    target_id,
                    UpdateVersionTargetInput {
                        quality_profile_id: Some(Some(matched_pid)),
                        suppress_auto_move: true,
                        ..Default::default()
                    },
                )
                .await
            {
                Ok(_) => return Some(matched_pid),
                Err(err) => {
                    tracing::warn!(
                        library_id = library.id,
                        target_id = %target_id,
                        profile_id = %matched_pid,
                        error = %err,
                        "failed assigning best-match simple quality profile"
                    );
                    report.warnings.push(format!(
                        "Failed assigning best-match profile to target {target_id}: {err}"
                    ));
                }
            }
        }
        None
    }
}

pub(super) fn merge_target_scan_report(
    report: &mut LibraryScanReport,
    target_report: TargetScanReport,
) {
    report.targets_scanned += 1;
    report.files_scanned += target_report.files_scanned;
    report.files_added += target_report.files_added;
    report.files_updated += target_report.files_updated;
    report.files_unchanged += target_report.files_unchanged;
    report.files_probed += target_report.files_probed;
    report.files_pruned += target_report.files_pruned;
    for unmapped in target_report.unmapped_video_files {
        report.warnings.push(format!(
            "Unmapped video file in target {}: {}",
            target_report.target_id, unmapped
        ));
    }
}

pub(super) fn parse_candidate_hints(candidate: &DiscoveredCandidate) -> CandidateHints {
    let leaf_name = candidate
        .folder_rel
        .rsplit('/')
        .next()
        .unwrap_or(&candidate.folder_rel);
    let parent_name = candidate
        .folder_rel
        .rsplit_once('/')
        .map(|(dir, _)| dir.rsplit('/').next().unwrap_or(dir));
    let parsed = parse_release_name(leaf_name);
    let parent_parsed = parent_name.map(parse_release_name);
    let fallback_title = if !parsed.title.trim().is_empty() {
        parsed.title.clone()
    } else if let Some(pt) = parent_parsed
        .as_ref()
        .map(|p| p.title.trim())
        .filter(|t| !t.is_empty())
    {
        pt.to_string()
    } else {
        candidate
            .files
            .first()
            .map(|f| f.parsed_title.clone())
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| leaf_name.to_string())
    };
    let fallback_year = parsed
        .year
        .or_else(|| candidate.files.first().and_then(|f| f.parsed_year))
        .or_else(|| parent_parsed.as_ref().and_then(|p| p.year));
    let embedded_tmdb_id = extract_embedded_tmdb_id(leaf_name)
        .or_else(|| parent_name.and_then(extract_embedded_tmdb_id))
        .or_else(|| {
            candidate
                .files
                .first()
                .and_then(|f| extract_embedded_tmdb_id(&f.relative_path))
        });
    let embedded_tvdb_id = extract_embedded_tvdb_id(leaf_name)
        .or_else(|| parent_name.and_then(extract_embedded_tvdb_id))
        .or_else(|| {
            candidate
                .files
                .first()
                .and_then(|f| extract_embedded_tvdb_id(&f.relative_path))
        });
    let effective_edition = parsed
        .edition
        .clone()
        .or_else(|| parent_parsed.as_ref().and_then(|p| p.edition.clone()));
    let effective_resolution = parsed.resolution.clone().or_else(|| {
        candidate
            .files
            .first()
            .and_then(|f| {
                let f_leaf = f
                    .relative_path
                    .rsplit('/')
                    .next()
                    .unwrap_or(&f.relative_path);
                parse_release_name(f_leaf).resolution
            })
            .or_else(|| parent_parsed.as_ref().and_then(|p| p.resolution.clone()))
    });

    CandidateHints {
        leaf_name: leaf_name.to_string(),
        fallback_title,
        fallback_year,
        embedded_tmdb_id,
        embedded_tvdb_id,
        effective_edition,
        effective_resolution,
    }
}
