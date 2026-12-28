//! Import-time single-hop movie relocation planning driven by `RoutingService`.
//!
//! Owns `ImportService::plan_import_relocation` and `ImportRelocationPlan` for `routing_mode = 'auto'`
//! movies, enforcing conflict policies (`warn_keep_current`, `keep_both_disambiguate`, `replace_existing`).
//! Does *not* execute transfers (`importer::transfer`) or own routing rule CRUD (`routing/`).
//! Invariants: read-only planning outside write TXs; skips `replace_existing` if a sibling has active downloads.

use std::path::{Path, PathBuf};

use marquee_db::entities::{
    media_files, media_item_genres, root_folders, tracked_downloads, version_target_tags,
    version_targets,
};
use marquee_domain::{
    CollisionLevel, GenreId, ImportConflictPolicy, MediaItemId, MediaType, QualityProfileId,
    RoutingRuleId, RoutingStage, TagId, VersionTargetId,
};
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter};

pub(crate) const ACTIVE_DOWNLOAD_STATES: [&str; 6] = [
    "submitting",
    "queued",
    "downloading",
    "relocating",
    "completed",
    "importing",
];

use crate::error::CoreError;
use crate::media_fs::{ExtractedFileMetadata, ensure_within_root, resolve_target_base_dir};
use crate::routing::EvaluateRoutingInput;

use super::{ImportService, TargetImportContext};

pub(super) struct ImportRelocationPlan {
    pub(super) new_library_id: i64,
    pub(super) new_root_folder_id: i64,
    pub(super) new_root_path: PathBuf,
    pub(super) new_folder_path: String,
    pub(super) new_label: String,
    pub(super) rule_id: RoutingRuleId,
    pub(super) replace_sibling_id: Option<i64>,
    pub(super) replace_sibling_files: Vec<(PathBuf, PathBuf)>,
}

impl ImportService {
    /// Evaluates import-time single-hop relocation for `routing_mode = 'auto'` movies.
    pub(super) async fn plan_import_relocation(
        &self,
        ctx: &TargetImportContext,
        meta: &ExtractedFileMetadata,
        old_root_path: &Path,
        old_folder_path: &str,
    ) -> Result<Option<ImportRelocationPlan>, CoreError> {
        if ctx.target.routing_mode != "auto" || ctx.media_item.media_type != "movie" {
            return Ok(None);
        }
        let Some(ref routing) = self.routing else {
            return Ok(None);
        };

        let conn = self.db.read().conn();
        let target_tag_ids: Vec<TagId> = version_target_tags::Entity::find()
            .filter(version_target_tags::Column::VersionTargetId.eq(ctx.target.id))
            .all(conn)
            .await?
            .into_iter()
            .map(|r| TagId::new(r.tag_id))
            .collect();
        let genre_ids: Vec<GenreId> = media_item_genres::Entity::find()
            .filter(media_item_genres::Column::MediaItemId.eq(ctx.media_item.id))
            .all(conn)
            .await?
            .into_iter()
            .map(|g| GenreId::new(g.genre_id))
            .collect();

        let eval_out = routing
            .evaluate_for_context(EvaluateRoutingInput {
                stage: RoutingStage::Import,
                media_type: MediaType::Movie,
                media_item_id: Some(MediaItemId::new(ctx.media_item.id)),
                moving_target_id: Some(VersionTargetId::new(ctx.target.id)),
                tag_ids: target_tag_ids,
                genre_ids,
                quality_profile_id: ctx.target.quality_profile_id.map(QualityProfileId::new),
                has_file: true,
                file_resolution: meta.resolution.clone(),
                file_hdr_format: meta.hdr_format.clone(),
                content_rating: ctx.media_item.content_rating.clone(),
                original_language: ctx.media_item.original_language.clone(),
                edition: meta.edition.clone().or_else(|| ctx.target.edition.clone()),
                proposed_folder_path: Some(ctx.target.folder_path.clone()),
                proposed_label: Some(ctx.target.label.clone()),
            })
            .await?;

        if !eval_out.evaluation.relocate_on_import {
            return Ok(None);
        }
        let (Some(rule_id), Some(dest_lib_id), Some(dest_rf_id), Some(dest_rf_path)) = (
            eval_out.evaluation.matched_rule_id,
            eval_out.evaluation.target_library_id,
            eval_out.evaluation.target_root_folder_id,
            eval_out.target_root_folder_path.clone(),
        ) else {
            return Ok(None);
        };
        if dest_lib_id.as_i64() == ctx.target.library_id
            && dest_rf_id.as_i64() == ctx.target.root_folder_id
        {
            return Ok(None);
        }

        let remapped_folder = if Path::new(old_folder_path).is_absolute() {
            let old_p = PathBuf::from(old_folder_path);
            let old_root_owned = PathBuf::from(old_root_path);
            let dest_rf_owned = dest_rf_path.clone();
            tokio::task::spawn_blocking(move || {
                let old_root_canon = std::fs::canonicalize(&old_root_owned).ok();
                old_p
                    .strip_prefix(&old_root_owned)
                    .ok()
                    .or_else(|| {
                        old_root_canon
                            .as_deref()
                            .and_then(|c| old_p.strip_prefix(c).ok())
                    })
                    .map(|rel| {
                        Path::new(&dest_rf_owned)
                            .join(rel)
                            .to_string_lossy()
                            .to_string()
                    })
                    .unwrap_or_else(|| old_p.to_string_lossy().to_string())
            })
            .await
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("relocation remap panicked: {e}")))?
        } else {
            old_folder_path.to_string()
        };

        let collision_level = eval_out
            .collision
            .as_ref()
            .map(|c| c.level)
            .unwrap_or(CollisionLevel::None);

        if collision_level == CollisionLevel::None {
            let new_label = eval_out
                .resolved_label
                .unwrap_or_else(|| ctx.target.label.clone());
            let new_label = new_label
                .chars()
                .filter(|c| !c.is_control())
                .take(64)
                .collect::<String>()
                .trim()
                .to_string();
            let new_label = if new_label.is_empty() {
                "Default".to_string()
            } else {
                new_label
            };
            if remapped_folder.chars().count() > 512
                || remapped_folder.chars().any(char::is_control)
                || remapped_folder.split(['/', '\\']).any(|s| s == "..")
            {
                tracing::warn!(
                    target_id = ctx.target.id,
                    rule_id = rule_id.as_i64(),
                    "Import-time routing destination folder exceeds bounds or contains invalid characters; keeping current library"
                );
                return Ok(None);
            }
            return Ok(Some(ImportRelocationPlan {
                new_library_id: dest_lib_id.as_i64(),
                new_root_folder_id: dest_rf_id.as_i64(),
                new_root_path: PathBuf::from(&dest_rf_path),
                new_folder_path: remapped_folder,
                new_label,
                rule_id,
                replace_sibling_id: None,
                replace_sibling_files: Vec::new(),
            }));
        }

        match eval_out
            .evaluation
            .import_conflict_policy
            .unwrap_or(ImportConflictPolicy::WarnKeepCurrent)
        {
            ImportConflictPolicy::WarnKeepCurrent => {
                tracing::warn!(
                    target_id = ctx.target.id,
                    rule_id = rule_id.as_i64(),
                    dest_library_id = dest_lib_id.as_i64(),
                    collision = %collision_level.as_str(),
                    "Import-time routing matched but destination has a sibling target; keeping current library per warn_keep_current policy"
                );
                Ok(None)
            }
            ImportConflictPolicy::KeepBothDisambiguate => {
                let base_label = eval_out
                    .resolved_label
                    .as_deref()
                    .unwrap_or(&ctx.target.label);
                let effective_edition = meta.edition.as_deref().or(ctx.target.edition.as_deref());
                let reassessment = marquee_domain::assess_target_collision(
                    &eval_out.existing_siblings,
                    Some(VersionTargetId::new(ctx.target.id)),
                    dest_rf_id,
                    Some(dest_rf_path.as_str()),
                    &remapped_folder,
                    base_label,
                    effective_edition,
                    eval_out.folder_layout,
                );
                let new_label = reassessment
                    .suggested_label
                    .unwrap_or_else(|| base_label.to_string())
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(64)
                    .collect::<String>()
                    .trim()
                    .to_string();
                let new_label = if new_label.is_empty() {
                    "Default".to_string()
                } else {
                    new_label
                };
                let new_folder_path = reassessment
                    .suggested_folder_path
                    .unwrap_or(remapped_folder);
                if new_folder_path.chars().count() > 512
                    || new_folder_path.chars().any(char::is_control)
                    || new_folder_path.split(['/', '\\']).any(|s| s == "..")
                {
                    tracing::warn!(
                        target_id = ctx.target.id,
                        rule_id = rule_id.as_i64(),
                        "Import-time KeepBoth folder exceeds bounds or contains invalid characters; keeping current library"
                    );
                    return Ok(None);
                }
                Ok(Some(ImportRelocationPlan {
                    new_library_id: dest_lib_id.as_i64(),
                    new_root_folder_id: dest_rf_id.as_i64(),
                    new_root_path: PathBuf::from(&dest_rf_path),
                    new_folder_path,
                    new_label,
                    rule_id,
                    replace_sibling_id: None,
                    replace_sibling_files: Vec::new(),
                }))
            }
            ImportConflictPolicy::ReplaceExisting => {
                if eval_out.existing_siblings.len() != 1 {
                    tracing::warn!(
                        target_id = ctx.target.id,
                        rule_id = rule_id.as_i64(),
                        sibling_count = eval_out.existing_siblings.len(),
                        "Import-time replace_existing skipped because destination has multiple siblings; keeping current library"
                    );
                    return Ok(None);
                }

                let sib = &eval_out.existing_siblings[0];
                let Some(sib_model) =
                    version_targets::Entity::find_by_id(sib.version_target_id.as_i64())
                        .one(conn)
                        .await?
                else {
                    return Ok(None);
                };

                if remapped_folder.chars().count() > 512
                    || remapped_folder.chars().any(char::is_control)
                    || remapped_folder.split(['/', '\\']).any(|s| s == "..")
                {
                    tracing::warn!(
                        target_id = ctx.target.id,
                        rule_id = rule_id.as_i64(),
                        "Import-time ReplaceExisting destination folder exceeds bounds or contains invalid characters; keeping current library"
                    );
                    return Ok(None);
                }
                let sib_active_downloads = tracked_downloads::Entity::find()
                    .filter(tracked_downloads::Column::VersionTargetId.eq(sib_model.id))
                    .filter(tracked_downloads::Column::State.is_in(ACTIVE_DOWNLOAD_STATES))
                    .count(conn)
                    .await?;
                if sib_active_downloads > 0 {
                    tracing::warn!(
                        target_id = ctx.target.id,
                        sibling_target_id = sib_model.id,
                        rule_id = rule_id.as_i64(),
                        active_downloads = sib_active_downloads,
                        "Import-time replace_existing skipped because destination sibling has an active download in progress; keeping current library"
                    );
                    return Ok(None);
                }

                let sib_rf = root_folders::Entity::find_by_id(sib_model.root_folder_id)
                    .one(conn)
                    .await?;
                let sib_files = media_files::Entity::find()
                    .filter(media_files::Column::VersionTargetId.eq(sib_model.id))
                    .all(conn)
                    .await?;
                let retire_pairs = if let Some(srf) = sib_rf {
                    let sroot = PathBuf::from(&srf.path);
                    let sib_folder = sib_model.folder_path.clone();
                    let rel_paths: Vec<String> = sib_files
                        .into_iter()
                        .map(|sf| sf.relative_path)
                        .collect();
                    tokio::task::spawn_blocking(move || {
                        let mut pairs = Vec::new();
                        if let Ok((sdir, _)) = resolve_target_base_dir(&sroot, &sib_folder) {
                            for rel in rel_paths {
                                let abs = sdir.join(&rel);
                                if let Ok(checked) = ensure_within_root(&sroot, &abs) {
                                    pairs.push((checked, sroot.clone()));
                                }
                            }
                        }
                        pairs
                    })
                    .await
                    .unwrap_or_default()
                } else {
                    Vec::new()
                };
                Ok(Some(ImportRelocationPlan {
                    new_library_id: dest_lib_id.as_i64(),
                    new_root_folder_id: dest_rf_id.as_i64(),
                    new_root_path: PathBuf::from(&dest_rf_path),
                    new_folder_path: remapped_folder,
                    new_label: ctx.target.label.clone(),
                    rule_id,
                    replace_sibling_id: Some(sib_model.id),
                    replace_sibling_files: retire_pairs,
                }))
            }
        }
    }
}
