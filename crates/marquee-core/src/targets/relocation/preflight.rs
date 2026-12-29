//! Read-only preflight validation, collision resolution, and free-space checks for target moves.
//!
//! Owns `TargetService::preflight_move` and `resolve_move_collision` for `ReplaceExisting`/`KeepBoth`.
//! Does *not* transfer files on disk (`relocation::disk`) or commit DB updates (`relocation::commit`).
//! Invariant: reads exclusively from `ReadDb`, verifies root-folder containment, checks sibling and
//! cross-item folder collisions, validates referenced tags/rules, and enforces 5-state download
//! guards on replaced siblings.

use std::path::PathBuf;

use marquee_domain::routing::{SiblingTargetInfo, assess_target_collision};
use marquee_domain::{CollisionLevel, VersionFolderLayout};
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder};
use tokio_util::sync::CancellationToken;

use marquee_db::entities::{
    libraries, library_routing_rules, media_files, media_items, root_folders, tracked_downloads,
    version_targets,
};

use super::{
    MOVE_BLOCKING_DOWNLOAD_STATES, MovePreflight, REPLACE_BLOCKING_DOWNLOAD_STATES,
    ReplacedTargetFiles, remap_folder_path_for_dest_root, sibling_to_info,
};
use crate::error::CoreError;
use crate::media_fs::{
    check_minimum_free_space, load_media_management_config, resolve_target_dir_async,
};
use crate::targets::types::{MoveCollisionAction, MoveTargetRequest};
use crate::targets::validation::{
    canonical_relative_folder_key, clean_opt_len, dedup_tag_ids, ensure_folder_within_root,
    validate_folder_path, validate_label, verify_tags_exist_conn,
};
use crate::targets::{MAX_BATCH_INPUT, TargetService};

impl TargetService {
    pub(super) async fn preflight_move(
        &self,
        req: &MoveTargetRequest,
        cancel: &CancellationToken,
    ) -> Result<MovePreflight, CoreError> {
        let cfg = load_media_management_config(&self.config_store).await?;
        let version_layout = match &self.routing {
            Some(r) => r.get_settings().await?.folder_layout,
            None => VersionFolderLayout::SharedFolder,
        };

        let conn = self.db.read().conn();
        let target = version_targets::Entity::find_by_id(req.version_target_id.as_i64())
            .one(conn)
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!(
                    "Version target {} not found",
                    req.version_target_id.as_i64()
                ))
            })?;

        let item = media_items::Entity::find_by_id(target.media_item_id)
            .one(conn)
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!("Media item {} not found", target.media_item_id))
            })?;

        let old_rf = root_folders::Entity::find_by_id(target.root_folder_id)
            .one(conn)
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!("Root folder {} not found", target.root_folder_id))
            })?;

        let dest_lib = libraries::Entity::find_by_id(req.dest_library_id.as_i64())
            .one(conn)
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!(
                    "Library {} not found",
                    req.dest_library_id.as_i64()
                ))
            })?;

        if dest_lib.media_type != item.media_type {
            return Err(CoreError::validation(
                format!(
                    "Destination library media_type '{}' does not match item media_type '{}'",
                    dest_lib.media_type, item.media_type
                ),
                Some("dest_library_id"),
            ));
        }

        let dest_rf = root_folders::Entity::find_by_id(req.dest_root_folder_id.as_i64())
            .one(conn)
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!(
                    "Root folder {} not found",
                    req.dest_root_folder_id.as_i64()
                ))
            })?;

        if dest_rf.library_id != dest_lib.id {
            return Err(CoreError::validation(
                "Destination root folder does not belong to destination library",
                Some("dest_root_folder_id"),
            ));
        }

        let active_imports = tracked_downloads::Entity::find()
            .filter(tracked_downloads::Column::VersionTargetId.eq(target.id))
            .filter(tracked_downloads::Column::State.is_in(MOVE_BLOCKING_DOWNLOAD_STATES))
            .count(conn)
            .await?;
        if active_imports > 0 {
            return Err(CoreError::Conflict(
                "Cannot move version target while an import or relocation is in progress"
                    .to_string(),
            ));
        }

        let owned_files = media_files::Entity::find()
            .filter(media_files::Column::VersionTargetId.eq(target.id))
            .order_by_asc(media_files::Column::Id)
            .all(conn)
            .await?;

        if cfg.read_only_mode && req.move_files && !owned_files.is_empty() {
            return Err(CoreError::Forbidden(
                "Cannot move files on disk while read_only_mode is enabled".to_string(),
            ));
        }

        let clean_tags = req.new_tag_ids.clone().map(dedup_tag_ids);
        if let Some(ref tids) = clean_tags {
            if tids.len() > MAX_BATCH_INPUT {
                return Err(CoreError::validation(
                    format!("new_tag_ids cannot exceed {MAX_BATCH_INPUT} items"),
                    Some("new_tag_ids"),
                ));
            }
            verify_tags_exist_conn(conn, tids).await?;
        }

        if let Some(Some(rid)) = req.routed_by_rule_id
            && library_routing_rules::Entity::find_by_id(rid.as_i64())
                .one(conn)
                .await?
                .is_none()
        {
            return Err(CoreError::NotFound(format!(
                "Routing rule {} not found",
                rid.as_i64()
            )));
        }

        let initial_label = match req.new_label.as_deref() {
            Some(l) => validate_label(l)?,
            None => validate_label(&target.label)?,
        };
        let dest_edition = match &req.new_edition {
            Some(ed) => clean_opt_len(ed.clone(), 128),
            None => target.edition.clone(),
        };
        let initial_folder_path = match req.dest_folder_path.as_deref() {
            Some(p) => validate_folder_path(p)?,
            None => validate_folder_path(&remap_folder_path_for_dest_root(
                &target.folder_path,
                &old_rf.path,
                &dest_rf.path,
            ))?,
        };
        ensure_folder_within_root(&initial_folder_path, &dest_rf.path)?;

        let (dest_label, dest_folder_path, replaced_target) = resolve_move_collision(
            conn,
            req,
            &target,
            dest_lib.id,
            &dest_rf.path,
            &cfg,
            version_layout,
            initial_label,
            dest_edition.as_deref(),
            initial_folder_path,
        )
        .await?;
        let dest_label = validate_label(&dest_label)?;
        let dest_folder_path = validate_folder_path(&dest_folder_path)?;
        ensure_folder_within_root(&dest_folder_path, &dest_rf.path)?;

        // Reject moving into a folder already owned by a *different* media item in `dest_rf`.
        let canon_dest_folder = canonical_relative_folder_key(&dest_folder_path, &dest_rf.path);
        let foreign_targets = version_targets::Entity::find()
            .filter(version_targets::Column::RootFolderId.eq(dest_rf.id))
            .filter(version_targets::Column::MediaItemId.ne(target.media_item_id))
            .all(conn)
            .await?;
        if foreign_targets.iter().any(|other| {
            canonical_relative_folder_key(&other.folder_path, &dest_rf.path) == canon_dest_folder
        }) {
            return Err(CoreError::Conflict(
                "Destination folder is already owned by a different media item".to_string(),
            ));
        }

        let total_file_bytes: u64 = owned_files
            .iter()
            .map(|f| u64::try_from(std::cmp::max(f.size_bytes, 0)).unwrap_or(0))
            .sum();
        let old_root_path = PathBuf::from(&old_rf.path);
        let dest_root_path = PathBuf::from(&dest_rf.path);
        let old_target_dir =
            resolve_target_dir_async(old_root_path.clone(), target.folder_path.clone()).await?;
        let dest_target_dir =
            resolve_target_dir_async(dest_root_path.clone(), dest_folder_path.clone()).await?;

        if req.move_files && total_file_bytes > 0 {
            let check_dir = dest_root_path.clone();
            let min_free = cfg.minimum_free_space_mb;
            tokio::task::spawn_blocking(move || {
                check_minimum_free_space(&check_dir, min_free, total_file_bytes)
            })
            .await
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("free space task panicked: {e}")))??;
        }

        if cancel.is_cancelled() {
            return Err(CoreError::Conflict("Target move cancelled".to_string()));
        }

        Ok(MovePreflight {
            cfg,
            target,
            item_media_type: item.media_type,
            old_root_path,
            dest_root_path,
            old_target_dir,
            dest_target_dir,
            dest_library_id: dest_lib.id,
            dest_root_folder_id: dest_rf.id,
            dest_label,
            dest_edition,
            dest_folder_path,
            clean_tags,
            owned_files,
            replaced_target,
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn resolve_move_collision(
    conn: &sea_orm::DatabaseConnection,
    req: &MoveTargetRequest,
    target: &version_targets::Model,
    dest_lib_id: i64,
    dest_rf_path: &str,
    cfg: &marquee_domain::naming::MediaManagementConfig,
    version_layout: VersionFolderLayout,
    mut dest_label: String,
    dest_edition: Option<&str>,
    mut dest_folder_path: String,
) -> Result<(String, String, Option<ReplacedTargetFiles>), CoreError> {
    let all_dest_siblings = version_targets::Entity::find()
        .filter(version_targets::Column::MediaItemId.eq(target.media_item_id))
        .filter(version_targets::Column::LibraryId.eq(dest_lib_id))
        .filter(version_targets::Column::Id.ne(target.id))
        .all(conn)
        .await?;

    let mut replaced_target: Option<ReplacedTargetFiles> = None;
    let effective_siblings: Vec<SiblingTargetInfo> = match &req.collision_action {
        MoveCollisionAction::ReplaceExisting { replace_target_id } => {
            if *replace_target_id == req.version_target_id {
                return Err(CoreError::validation(
                    "replace_target_id cannot be the target being moved",
                    Some("collision_action"),
                ));
            }
            let Some(rep_model) = all_dest_siblings
                .iter()
                .find(|s| s.id == replace_target_id.as_i64())
                .cloned()
            else {
                return Err(CoreError::NotFound(format!(
                    "Replacement target {} not found in destination library",
                    replace_target_id.as_i64()
                )));
            };
            let rep_active_downloads = tracked_downloads::Entity::find()
                .filter(tracked_downloads::Column::VersionTargetId.eq(rep_model.id))
                .filter(tracked_downloads::Column::State.is_in(REPLACE_BLOCKING_DOWNLOAD_STATES))
                .count(conn)
                .await?;
            if rep_active_downloads > 0 {
                return Err(CoreError::Conflict(format!(
                    "Cannot replace destination target {} while an active or queued download exists",
                    rep_model.id
                )));
            }
            let rep_rf = root_folders::Entity::find_by_id(rep_model.root_folder_id)
                .one(conn)
                .await?
                .ok_or_else(|| {
                    CoreError::NotFound(format!(
                        "Root folder {} for replacement target not found",
                        rep_model.root_folder_id
                    ))
                })?;
            let rep_files = media_files::Entity::find()
                .filter(media_files::Column::VersionTargetId.eq(rep_model.id))
                .all(conn)
                .await?;
            if cfg.read_only_mode && !rep_files.is_empty() {
                return Err(CoreError::Forbidden(
                    "Cannot replace existing target files while read_only_mode is enabled"
                        .to_string(),
                ));
            }
            replaced_target = Some(ReplacedTargetFiles {
                target: rep_model,
                root_folder: rep_rf,
                files: rep_files,
            });
            all_dest_siblings
                .iter()
                .filter(|s| s.id != replace_target_id.as_i64())
                .map(sibling_to_info)
                .collect()
        }
        _ => all_dest_siblings.iter().map(sibling_to_info).collect(),
    };

    let collision = assess_target_collision(
        &effective_siblings,
        Some(req.version_target_id),
        req.dest_root_folder_id,
        Some(dest_rf_path),
        &dest_folder_path,
        &dest_label,
        dest_edition,
        version_layout,
    );

    match &req.collision_action {
        MoveCollisionAction::Fail => {
            if collision.level != CollisionLevel::None {
                return Err(CoreError::Conflict(format!(
                    "Destination library already has a sibling target for this media item ({})",
                    collision.level.as_str()
                )));
            }
        }
        MoveCollisionAction::KeepBoth => {
            if collision.level == CollisionLevel::PathOrLabelCollision {
                if let Some(suggested_label) = collision.suggested_label
                    && req.new_label.is_none()
                {
                    dest_label = suggested_label;
                }
                if let Some(suggested_folder) = collision.suggested_folder_path
                    && req.dest_folder_path.is_none()
                {
                    dest_folder_path = suggested_folder;
                }
                let recheck = assess_target_collision(
                    &effective_siblings,
                    Some(req.version_target_id),
                    req.dest_root_folder_id,
                    Some(dest_rf_path),
                    &dest_folder_path,
                    &dest_label,
                    dest_edition,
                    version_layout,
                );
                if recheck.level == CollisionLevel::PathOrLabelCollision {
                    return Err(CoreError::Conflict(
                        "Destination label or folder path still collides with an existing sibling target"
                            .to_string(),
                    ));
                }
            }
        }
        MoveCollisionAction::ReplaceExisting { .. } => {
            if collision.level == CollisionLevel::PathOrLabelCollision {
                return Err(CoreError::Conflict(
                    "Destination label or folder path collides with another sibling target"
                        .to_string(),
                ));
            }
        }
    }

    Ok((dest_label, dest_folder_path, replaced_target))
}
