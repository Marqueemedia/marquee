//! Version target folder/library relocation orchestration and DB commit.
//!
//! Owns `move_target`, target-lock acquisition, conflict resolution (`ReplaceExisting` / `KeepBoth`),
//! atomic DB path/library commit (`commit_move_tx`), and post-commit request/media event emission.
//! Does *not* own low-level filesystem copy/rename/rollback mechanics (`targets::relocation_disk`).
//! Invariants: never holds DB write transactions across disk transfers; reconciles linked
//! `media_requests` in the commit TX and publishes `DomainEvent::RequestUpdated` post-commit.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use marquee_domain::routing::{SiblingTargetInfo, assess_target_collision};
use marquee_domain::{
    CollisionLevel, LibraryId, MediaItemId, MediaRequestId, QualityProfileId, RequestStatus,
    RootFolderId, RoutingRuleId, UserId, VersionFolderLayout, VersionTargetId,
};
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, Set,
};
use tokio_util::sync::CancellationToken;

use marquee_db::entities::{
    activity_history, libraries, media_files, media_items, root_folders, tracked_downloads,
    version_target_tags, version_targets,
};
use marquee_db::rollups::{load_domain_quality_profile_in_tx, recompute_target_rollups};

use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::jobs::{JobContext, JobHandler};
use crate::media_fs::{
    OUTBOX_TOPIC_MEDIA_SERVER_REFRESH, check_minimum_free_space, hash_dedup_key,
    load_media_management_config, resolve_target_dir,
};
use crate::outbox::{OutboxDispatcher, OutboxEventInput};
use super::relocation_disk::{
    DiskTransferOutcome, append_rollback_warning, post_commit_move_cleanup,
    rollback_transferred_pairs, transfer_target_files_on_disk,
};
use super::types::{MoveCollisionAction, MoveTargetRequest, MoveTargetResult};
use super::validation::{
    clean_opt_len, dedup_tag_ids, ensure_folder_within_root, validate_folder_path, validate_label,
    verify_tags_exist,
};
use super::{MAX_BATCH_INPUT, TargetService};

/// Download states that are actively writing to the library folder on disk.
/// Moves are blocked only in these states; `submitting`, `queued`, and `downloading`
/// downloads live inside the download client and will read the target's updated destination
/// from the database when they finish and enter import.
const MOVE_BLOCKING_DOWNLOAD_STATES: [&str; 2] = ["relocating", "importing"];

fn remap_folder_path_for_dest_root(
    old_folder_path: &str,
    old_root_path: &str,
    dest_root_path: &str,
) -> String {
    let p = Path::new(old_folder_path);
    if !p.is_absolute() {
        return old_folder_path.to_string();
    }
    if let Ok(rel) = p.strip_prefix(Path::new(old_root_path)) {
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        let trimmed = rel_str.trim_start_matches('/');
        if !trimmed.is_empty() {
            return Path::new(dest_root_path)
                .join(trimmed)
                .to_string_lossy()
                .to_string();
        }
    }
    if let Some(leaf) = p.file_name().and_then(|n| n.to_str()) {
        return Path::new(dest_root_path)
            .join(leaf)
            .to_string_lossy()
            .to_string();
    }
    old_folder_path.to_string()
}

pub(super) struct ReplacedTargetFiles {
    pub(super) target: version_targets::Model,
    pub(super) root_folder: root_folders::Model,
    pub(super) files: Vec<media_files::Model>,
}

pub(super) struct MovePreflight {
    pub(super) cfg: marquee_domain::naming::MediaManagementConfig,
    pub(super) target: version_targets::Model,
    pub(super) old_root_path: PathBuf,
    pub(super) dest_root_path: PathBuf,
    pub(super) old_target_dir: PathBuf,
    pub(super) dest_target_dir: PathBuf,
    pub(super) dest_library_id: i64,
    pub(super) dest_root_folder_id: i64,
    pub(super) dest_label: String,
    pub(super) dest_edition: Option<String>,
    pub(super) dest_folder_path: String,
    pub(super) clean_tags: Option<Vec<marquee_domain::TagId>>,
    pub(super) owned_files: Vec<media_files::Model>,
    pub(super) replaced_target: Option<ReplacedTargetFiles>,
}

fn sibling_to_info(s: &version_targets::Model) -> SiblingTargetInfo {
    SiblingTargetInfo {
        version_target_id: VersionTargetId::new(s.id),
        root_folder_id: RootFolderId::new(s.root_folder_id),
        label: s.label.clone(),
        folder_path: s.folder_path.clone(),
        edition: s.edition.clone(),
    }
}

impl TargetService {
    /// Safely relocate a version target (and optionally its owned media files + sidecars)
    /// to another library and/or root folder.
    ///
    /// Guarantees:
    /// - Zero filesystem I/O inside any DB write transaction.
    /// - Automatic disk rollback if transfer or DB commit fails.
    /// - Post-commit retirement of replaced sibling files (never before commit).
    /// - Dual outbox media-server refresh events (old dir `delete` + new dir `import`).
    pub async fn move_target(
        &self,
        req: MoveTargetRequest,
        cancel: CancellationToken,
    ) -> Result<MoveTargetResult, CoreError> {
        if cancel.is_cancelled() {
            return Err(CoreError::Conflict("Target move cancelled".to_string()));
        }

        // Acquire per-target lock(s) in ascending ID order across preflight, transfer,
        // DB commit, and post-commit cleanup so concurrent relocations and scans cannot race.
        let mut lock_ids = vec![req.version_target_id];
        if let MoveCollisionAction::ReplaceExisting { replace_target_id } = req.collision_action {
            lock_ids.push(replace_target_id);
        }
        let _target_lock = self.target_locks.lock_targets(lock_ids).await;

        if cancel.is_cancelled() {
            return Err(CoreError::Conflict("Target move cancelled".to_string()));
        }

        // 1. Pre-flight validation, collision resolution, and free-space check (ReadDb only).
        let plan = self.preflight_move(&req, &cancel).await?;

        // 2. Filesystem transfer outside any DB transaction, with rollback tracking.
        let transfer = transfer_target_files_on_disk(&req, &plan, &cancel).await?;

        // 3. Atomic DB commit; roll back disk transfers if the transaction fails.
        let replaced_id = plan
            .replaced_target
            .as_ref()
            .map(|r| VersionTargetId::new(r.target.id));
        let reconciled_requests = match self
            .commit_move_tx(&req, &plan, &transfer, replaced_id)
            .await
        {
            Ok(reconciled) => reconciled,
            Err(err) => {
                let rollback_failures = if !transfer.transferred_pairs.is_empty()
                    || !transfer.staged_backups.is_empty()
                {
                    let pairs = transfer.transferred_pairs;
                    let backups = transfer.staged_backups;
                    match tokio::task::spawn_blocking(move || {
                        rollback_transferred_pairs(&pairs, &backups)
                    })
                    .await
                    {
                        Ok(failures) => failures,
                        Err(join_err) => {
                            tracing::error!(
                                error = %join_err,
                                "Target move disk rollback task panicked"
                            );
                            vec![format!("rollback task panicked: {join_err}")]
                        }
                    }
                } else {
                    Vec::new()
                };
                return Err(append_rollback_warning(err, &rollback_failures));
            }
        };

        // 4. Post-commit cleanup: retire staged backups & replaced sibling files, and optionally prune empty dirs.
        post_commit_move_cleanup(
            &plan.cfg,
            plan.replaced_target,
            transfer.staged_backups,
            transfer.transferred_pairs,
            plan.old_target_dir,
            plan.old_root_path,
            plan.dest_target_dir,
        )
        .await;

        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id: MediaItemId::new(plan.target.media_item_id),
            reason: "target.relocated".to_string(),
        });
        for (request_id, user_id, status) in reconciled_requests {
            self.events.publish(DomainEvent::RequestUpdated {
                request_id,
                user_id,
                status,
            });
        }

        let final_folder_path = transfer
            .updated_standalone_folder_path
            .unwrap_or(plan.dest_folder_path);

        Ok(MoveTargetResult {
            version_target_id: req.version_target_id,
            old_library_id: LibraryId::new(plan.target.library_id),
            new_library_id: req.dest_library_id,
            old_root_folder_id: RootFolderId::new(plan.target.root_folder_id),
            new_root_folder_id: req.dest_root_folder_id,
            old_folder_path: plan.target.folder_path,
            new_folder_path: final_folder_path,
            label: plan.dest_label,
            files_moved: transfer.files_moved,
            replaced_target_id: replaced_id,
        })
    }

    async fn preflight_move(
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
        if clean_tags
            .as_ref()
            .is_some_and(|t| t.len() > MAX_BATCH_INPUT)
        {
            return Err(CoreError::validation(
                format!("new_tag_ids cannot exceed {MAX_BATCH_INPUT} items"),
                Some("new_tag_ids"),
            ));
        }

        let initial_label = match req.new_label.as_deref() {
            Some(l) => validate_label(l)?,
            None => target.label.clone(),
        };
        let dest_edition = match &req.new_edition {
            Some(ed) => clean_opt_len(ed.clone(), 128),
            None => target.edition.clone(),
        };
        let initial_folder_path = match req.dest_folder_path.as_deref() {
            Some(p) => validate_folder_path(p)?,
            None => remap_folder_path_for_dest_root(
                &target.folder_path,
                &old_rf.path,
                &dest_rf.path,
            ),
        };
        ensure_folder_within_root(&initial_folder_path, &dest_rf.path)?;

        let (dest_label, dest_folder_path, replaced_target) = resolve_move_collision(
            conn,
            req,
            &target,
            dest_lib.id,
            &cfg,
            version_layout,
            initial_label,
            dest_edition.as_deref(),
            initial_folder_path,
        )
        .await?;
        ensure_folder_within_root(&dest_folder_path, &dest_rf.path)?;

        let total_file_bytes: u64 = owned_files
            .iter()
            .map(|f| u64::try_from(std::cmp::max(f.size_bytes, 0)).unwrap_or(0))
            .sum();
        let old_root_path = PathBuf::from(&old_rf.path);
        let dest_root_path = PathBuf::from(&dest_rf.path);
        let old_target_dir = resolve_target_dir(&old_root_path, &target.folder_path)?;
        let dest_target_dir = resolve_target_dir(&dest_root_path, &dest_folder_path)?;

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

    async fn commit_move_tx(
        &self,
        req: &MoveTargetRequest,
        plan: &MovePreflight,
        transfer: &DiskTransferOutcome,
        replaced_id: Option<VersionTargetId>,
    ) -> Result<Vec<(MediaRequestId, UserId, RequestStatus)>, CoreError> {
        let ruleset = self.quality.compiled_ruleset().await?;
        let now = Utc::now().fixed_offset();
        let target_id = plan.target.id;
        let item_id = plan.target.media_item_id;
        let old_library_id = LibraryId::new(plan.target.library_id);
        let old_root_folder_id = RootFolderId::new(plan.target.root_folder_id);
        let old_folder_path = plan.target.folder_path.clone();
        let dest_folder_path = transfer
            .updated_standalone_folder_path
            .clone()
            .unwrap_or_else(|| plan.dest_folder_path.clone());
        let old_abs_dir_str = plan.old_target_dir.to_string_lossy().to_string();
        let new_abs_dir_str = resolve_target_dir(&plan.dest_root_path, &dest_folder_path)
            .unwrap_or_else(|_| plan.dest_target_dir.clone())
            .to_string_lossy()
            .to_string();

        let dest_lib_id = plan.dest_library_id;
        let dest_rf_id = plan.dest_root_folder_id;
        let dest_label = plan.dest_label.clone();
        let dest_edition = plan.dest_edition.clone();
        let clean_tags = plan.clean_tags.clone();
        let updated_rel_paths = transfer.updated_rel_paths.clone();
        let files_moved = transfer.files_moved;
        let routing_mode_override = req.routing_mode;
        let routed_by_override = req.routed_by_rule_id;

        self.db
            .write_tx(|tx| {
                let dest_folder_path = dest_folder_path.clone();
                let dest_label = dest_label.clone();
                let dest_edition = dest_edition.clone();
                let clean_tags = clean_tags.clone();
                let updated_rel_paths = updated_rel_paths.clone();
                let old_abs_dir_str = old_abs_dir_str.clone();
                let new_abs_dir_str = new_abs_dir_str.clone();
                let old_folder_path_c = old_folder_path.clone();
                let ruleset = Arc::clone(&ruleset);

                Box::pin(async move {
                    if let Some(ref tids) = clean_tags {
                        verify_tags_exist(tx, tids).await?;
                    }

                    if let Some(rep_id) = replaced_id {
                        marquee_db::entities::media_requests::Entity::update_many()
                            .col_expr(
                                marquee_db::entities::media_requests::Column::VersionTargetId,
                                sea_orm::sea_query::Expr::value(Some(target_id)),
                            )
                            .col_expr(
                                marquee_db::entities::media_requests::Column::TargetLibraryId,
                                sea_orm::sea_query::Expr::value(Some(dest_lib_id)),
                            )
                            .filter(
                                marquee_db::entities::media_requests::Column::VersionTargetId
                                    .eq(rep_id.as_i64()),
                            )
                            .exec(tx)
                            .await?;
                        version_targets::Entity::delete_by_id(rep_id.as_i64())
                            .exec(tx)
                            .await?;
                    }

                    let current = version_targets::Entity::find_by_id(target_id)
                        .one(tx)
                        .await?
                        .ok_or_else(|| {
                            CoreError::NotFound(format!("Version target {target_id} not found"))
                        })?;

                    let effective_pid = current.quality_profile_id.map(QualityProfileId::new);
                    let profile = match effective_pid {
                        Some(pid) => load_domain_quality_profile_in_tx(tx, pid).await?,
                        None => None,
                    };

                    let mut active: version_targets::ActiveModel = current.into();
                    active.library_id = Set(dest_lib_id);
                    active.root_folder_id = Set(dest_rf_id);
                    active.folder_path = Set(dest_folder_path.clone());
                    active.label = Set(dest_label.clone());
                    active.edition = Set(dest_edition);
                    if let Some(rm) = routing_mode_override {
                        active.routing_mode = Set(rm.as_str().to_string());
                    }
                    if let Some(rb) = routed_by_override {
                        active.routed_by_rule_id = Set(rb.map(RoutingRuleId::as_i64));
                    }
                    active.updated_at = Set(now);
                    active.update(tx).await?;

                    if let Some(tids) = clean_tags {
                        version_target_tags::Entity::delete_many()
                            .filter(version_target_tags::Column::VersionTargetId.eq(target_id))
                            .exec(tx)
                            .await?;
                        if !tids.is_empty() {
                            let tag_models: Vec<version_target_tags::ActiveModel> = tids
                                .into_iter()
                                .map(|tid| version_target_tags::ActiveModel {
                                    version_target_id: Set(target_id),
                                    tag_id: Set(tid.as_i64()),
                                })
                                .collect();
                            version_target_tags::Entity::insert_many(tag_models)
                                .exec(tx)
                                .await?;
                        }
                    }

                    for (file_id, new_rel) in updated_rel_paths {
                        media_files::Entity::update_many()
                            .col_expr(media_files::Column::RelativePath, Expr::value(new_rel))
                            .filter(media_files::Column::Id.eq(file_id))
                            .exec(tx)
                            .await?;
                    }

                    recompute_target_rollups(
                        tx,
                        VersionTargetId::new(target_id),
                        profile.as_ref(),
                        Some(ruleset.as_ref()),
                    )
                    .await?;

                    let reconciled_requests = if replaced_id.is_some() {
                        crate::requests::reconcile::reconcile_requests_for_target_tx(
                            tx,
                            VersionTargetId::new(target_id),
                        )
                        .await?
                    } else {
                        Vec::new()
                    };

                    let details = serde_json::json!({
                        "old_library_id": old_library_id.as_i64(),
                        "new_library_id": dest_lib_id,
                        "old_root_folder_id": old_root_folder_id.as_i64(),
                        "new_root_folder_id": dest_rf_id,
                        "old_folder_path": old_folder_path_c,
                        "new_folder_path": dest_folder_path,
                        "label": dest_label,
                        "files_moved": files_moved,
                        "replaced_target_id": replaced_id.map(VersionTargetId::as_i64),
                        "routed_by_rule_id": routed_by_override.flatten().map(RoutingRuleId::as_i64),
                    });
                    activity_history::ActiveModel {
                        media_item_id: Set(Some(item_id)),
                        version_target_id: Set(Some(target_id)),
                        episode_id: Set(None),
                        event_type: Set("relocated".to_string()),
                        source_title: Set(dest_label.clone()),
                        quality: Set(None),
                        details_json: Set(details.to_string()),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

                    // Dual media-server refresh outbox events with distinct dedup keys.
                    OutboxDispatcher::enqueue_in_tx(
                        tx,
                        OutboxEventInput {
                            topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                            dedup_key: Some(hash_dedup_key("ms_refresh:delete", &old_abs_dir_str)),
                            payload: serde_json::json!({
                                "event": "delete",
                                "library_id": old_library_id,
                                "media_item_id": item_id,
                                "version_target_id": target_id,
                                "path": old_abs_dir_str,
                            }),
                        },
                    )
                    .await?;

                    OutboxDispatcher::enqueue_in_tx(
                        tx,
                        OutboxEventInput {
                            topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                            dedup_key: Some(hash_dedup_key("ms_refresh:import", &new_abs_dir_str)),
                            payload: serde_json::json!({
                                "event": "import",
                                "library_id": LibraryId::new(dest_lib_id),
                                "media_item_id": item_id,
                                "version_target_id": target_id,
                                "path": new_abs_dir_str,
                            }),
                        },
                    )
                    .await?;

                    Ok::<_, CoreError>(reconciled_requests)
                })
            })
            .await
    }
}

#[allow(clippy::too_many_arguments)]
async fn resolve_move_collision(
    conn: &sea_orm::DatabaseConnection,
    req: &MoveTargetRequest,
    target: &version_targets::Model,
    dest_lib_id: i64,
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
            let rep_active_imports = tracked_downloads::Entity::find()
                .filter(tracked_downloads::Column::VersionTargetId.eq(rep_model.id))
                .filter(tracked_downloads::Column::State.is_in(MOVE_BLOCKING_DOWNLOAD_STATES))
                .count(conn)
                .await?;
            if rep_active_imports > 0 {
                return Err(CoreError::Conflict(format!(
                    "Cannot replace destination target {} while an import or relocation is in progress",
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

pub struct TargetMoveJobHandler;

#[async_trait]
impl JobHandler for TargetMoveJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<serde_json::Value>, anyhow::Error> {
        let req: MoveTargetRequest = serde_json::from_value(ctx.payload.clone())
            .map_err(|e| anyhow::anyhow!("Invalid target_move payload: {e}"))?;

        let _ = ctx
            .report_progress(
                0,
                1,
                Some(format!(
                    "Moving version target {}...",
                    req.version_target_id.as_i64()
                )),
            )
            .await;

        let result = ctx
            .runtime
            .targets
            .move_target(req, ctx.cancel.clone())
            .await?;

        let _ = ctx
            .report_progress(
                1,
                1,
                Some(format!(
                    "Moved version target {} ({} files)",
                    result.version_target_id.as_i64(),
                    result.files_moved
                )),
            )
            .await;

        Ok(Some(serde_json::to_value(result)?))
    }
}

