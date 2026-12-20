use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use uuid::Uuid;
use marquee_domain::routing::{SiblingTargetInfo, assess_target_collision};
use marquee_domain::{
    CollisionLevel, LibraryId, MediaItemId, QualityProfileId, RootFolderId, RoutingRuleId,
    VersionFolderLayout, VersionTargetId,
};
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
    OUTBOX_TOPIC_MEDIA_SERVER_REFRESH, TransferMode, atomic_transfer_file,
    check_minimum_free_space, create_dir_all_with_perms, ensure_within_root, hash_dedup_key,
    load_media_management_config, move_to_recycle_bin, move_to_recycle_bin_as, normalize_rel_path,
    prune_empty_dirs_up_to, resolve_target_dir,
};
use crate::outbox::{OutboxDispatcher, OutboxEventInput};
use super::{MAX_BATCH_INPUT, TargetService};
use super::types::{MoveCollisionAction, MoveTargetRequest, MoveTargetResult};
use super::validation::{
    clean_opt_len, dedup_tag_ids, ensure_folder_within_root, validate_folder_path, validate_label,
    verify_tags_exist,
};


const SIDECAR_EXTENSIONS: &[&str] = &[
    "srt", "ass", "ssa", "sub", "idx", "vtt", "sup", "nfo", "jpg", "jpeg", "png", "webp",
];

/// Download states that are actively writing to the library folder on disk.
/// Moves are blocked only in these states; `submitting`, `queued`, and `downloading`
/// downloads live inside the download client and will read the target's updated destination
/// from the database when they finish and enter import.
const MOVE_BLOCKING_DOWNLOAD_STATES: [&str; 2] = ["relocating", "importing"];

fn collect_matching_sidecars(media_file: &Path) -> Vec<PathBuf> {
    let Some(parent) = media_file.parent() else {
        return Vec::new();
    };
    let Some(stem) = media_file.file_stem().and_then(|s| s.to_str()) else {
        return Vec::new();
    };
    let stem_lower = stem.to_ascii_lowercase();
    let Ok(entries) = std::fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path == media_file {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            continue;
        }
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if !SIDECAR_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()) {
            continue;
        }
        let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let fname_lower = fname.to_ascii_lowercase();
        if fname_lower == format!("{stem_lower}.{}", ext.to_ascii_lowercase())
            || fname_lower.starts_with(&format!("{stem_lower}."))
        {
            out.push(path);
        }
    }
    out
}

fn remap_sidecar_filename(sc_name: &str, old_stem: &str, new_stem: &str) -> String {
    if new_stem == old_stem {
        return sc_name.to_string();
    }
    if let Some(suffix) = sc_name.strip_prefix(old_stem) {
        return format!("{new_stem}{suffix}");
    }
    if sc_name.len() >= old_stem.len()
        && sc_name.is_char_boundary(old_stem.len())
        && sc_name[..old_stem.len()].eq_ignore_ascii_case(old_stem)
    {
        return format!("{new_stem}{}", &sc_name[old_stem.len()..]);
    }
    sc_name.to_string()
}

fn disambiguate_dest_file_path(dest: &Path, label: &str) -> PathBuf {
    let parent = dest.parent().unwrap_or_else(|| Path::new(""));
    let stem = dest
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("video");
    let ext = dest.extension().and_then(|e| e.to_str());
    let safe_label: String = label
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            _ => c,
        })
        .collect::<String>()
        .trim()
        .to_string();

    if !safe_label.is_empty() {
        let candidate_name = match ext {
            Some(e) => format!("{stem} [{safe_label}].{e}"),
            None => format!("{stem} [{safe_label}]"),
        };
        let candidate = parent.join(candidate_name);
        if std::fs::symlink_metadata(&candidate).is_err() {
            return candidate;
        }
    }

    for n in 2..=999 {
        let candidate_name = match ext {
            Some(e) => format!("{stem} ({n}).{e}"),
            None => format!("{stem} ({n})"),
        };
        let candidate = parent.join(candidate_name);
        if std::fs::symlink_metadata(&candidate).is_err() {
            return candidate;
        }
    }
    dest.to_path_buf()
}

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

struct ReplacedTargetFiles {
    target: version_targets::Model,
    root_folder: root_folders::Model,
    files: Vec<media_files::Model>,
}

struct MovePreflight {
    cfg: marquee_domain::naming::MediaManagementConfig,
    target: version_targets::Model,
    old_root_path: PathBuf,
    dest_root_path: PathBuf,
    old_target_dir: PathBuf,
    dest_target_dir: PathBuf,
    dest_library_id: i64,
    dest_root_folder_id: i64,
    dest_label: String,
    dest_edition: Option<String>,
    dest_folder_path: String,
    clean_tags: Option<Vec<marquee_domain::TagId>>,
    owned_files: Vec<media_files::Model>,
    replaced_target: Option<ReplacedTargetFiles>,
}

struct DiskTransferOutcome {
    transferred_pairs: Vec<(PathBuf, PathBuf)>,
    /// Staged `.marquee-bak-*` backups of replaced-target files: `(bak_path, logical_orig_path, rep_root)`.
    staged_backups: Vec<(PathBuf, PathBuf, PathBuf)>,
    updated_rel_paths: Vec<(i64, String)>,
    updated_standalone_folder_path: Option<String>,
    files_moved: usize,
}

fn rollback_transferred_pairs(
    pairs: &[(PathBuf, PathBuf)],
    staged_backups: &[(PathBuf, PathBuf, PathBuf)],
) -> Vec<String> {
    let mut failures = Vec::new();
    for (src, dst) in pairs.iter().rev() {
        if std::fs::symlink_metadata(dst).is_ok()
            && std::fs::symlink_metadata(src).is_err()
            && let Err(e) = atomic_transfer_file(dst, src, TransferMode::Move, None)
        {
            tracing::error!(
                source_path = %dst.display(),
                dest_path = %src.display(),
                error = %e,
                "Failed rolling back moved file during target relocation"
            );
            failures.push(format!(
                "restore '{}' -> '{}': {e}",
                dst.display(),
                src.display()
            ));
        }
    }
    for (bak, orig, _) in staged_backups.iter().rev() {
        if std::fs::symlink_metadata(bak).is_ok()
            && std::fs::symlink_metadata(orig).is_err()
            && let Err(e) = atomic_transfer_file(bak, orig, TransferMode::Move, None)
        {
            tracing::error!(
                source_path = %bak.display(),
                dest_path = %orig.display(),
                error = %e,
                "Failed restoring staged backup during target relocation rollback"
            );
            failures.push(format!(
                "restore backup '{}' -> '{}': {e}",
                bak.display(),
                orig.display()
            ));
        }
    }
    failures
}

fn append_rollback_warning(err: CoreError, rollback_failures: &[String]) -> CoreError {
    if rollback_failures.is_empty() {
        return err;
    }
    let note = format!(
        " (WARNING: partial disk rollback failed for {} item(s): {}; manual inspection required)",
        rollback_failures.len(),
        rollback_failures.join("; ")
    );
    match err {
        CoreError::Conflict(msg) => CoreError::Conflict(format!("{msg}{note}")),
        CoreError::Validation { message, field } => CoreError::Validation {
            message: format!("{message}{note}"),
            field,
        },
        CoreError::NotFound(msg) => CoreError::NotFound(format!("{msg}{note}")),
        CoreError::Forbidden(msg) => CoreError::Forbidden(format!("{msg}{note}")),
        CoreError::BadRequest(msg) => CoreError::BadRequest(format!("{msg}{note}")),
        CoreError::Unauthorized(msg) => CoreError::Unauthorized(format!("{msg}{note}")),
        CoreError::TooManyRequests(msg) => CoreError::TooManyRequests(format!("{msg}{note}")),
        CoreError::External(msg) => CoreError::External(format!("{msg}{note}")),
        CoreError::Internal(inner) => CoreError::Internal(anyhow::anyhow!("{inner}{note}")),
    }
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
        if let Err(err) = self
            .commit_move_tx(&req, &plan, &transfer, replaced_id)
            .await
        {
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
    ) -> Result<(), CoreError> {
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
                        if let Some(f) = media_files::Entity::find_by_id(file_id).one(tx).await? {
                            let mut af: media_files::ActiveModel = f.into();
                            af.relative_path = Set(new_rel);
                            af.update(tx).await?;
                        }
                    }

                    recompute_target_rollups(
                        tx,
                        VersionTargetId::new(target_id),
                        profile.as_ref(),
                        Some(ruleset.as_ref()),
                    )
                    .await?;

                    if replaced_id.is_some() {
                        let _ = crate::requests::reconcile::reconcile_requests_for_target_tx(
                            tx,
                            VersionTargetId::new(target_id),
                        )
                        .await?;
                    }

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

                    Ok::<_, CoreError>(())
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

async fn transfer_target_files_on_disk(
    req: &MoveTargetRequest,
    plan: &MovePreflight,
    cancel: &CancellationToken,
) -> Result<DiskTransferOutcome, CoreError> {
    if !req.move_files || plan.owned_files.is_empty() || plan.old_target_dir == plan.dest_target_dir
    {
        return Ok(DiskTransferOutcome {
            transferred_pairs: Vec::new(),
            staged_backups: Vec::new(),
            updated_rel_paths: Vec::new(),
            updated_standalone_folder_path: None,
            files_moved: 0,
        });
    }

    let perms_owned = plan
        .cfg
        .set_permissions
        .then(|| (plan.cfg.chmod_folder.clone(), plan.cfg.chmod_file.clone()));
    let folder_mode = plan
        .cfg
        .set_permissions
        .then(|| plan.cfg.chmod_folder.clone());
    let allow_filename_disambig = matches!(req.collision_action, MoveCollisionAction::KeepBoth);

    let files_to_move: Vec<(i64, String)> = plan
        .owned_files
        .iter()
        .map(|f| (f.id, f.relative_path.clone()))
        .collect();
    let replaced_spec: Option<(PathBuf, String, Vec<String>)> =
        plan.replaced_target.as_ref().map(|rep| {
            (
                PathBuf::from(&rep.root_folder.path),
                rep.target.folder_path.clone(),
                rep.files.iter().map(|f| f.relative_path.clone()).collect(),
            )
        });
    let old_root = plan.old_root_path.clone();
    let dest_root = plan.dest_root_path.clone();
    let old_dir = plan.old_target_dir.clone();
    let dest_dir = plan.dest_target_dir.clone();
    let dest_folder_path_was_abs = Path::new(&plan.dest_folder_path).is_absolute();
    let dest_label = plan.dest_label.clone();
    let cancel_c = cancel.clone();

    tokio::task::spawn_blocking(move || {
        let mut transferred_pairs: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut staged_backups: Vec<(PathBuf, PathBuf, PathBuf)> = Vec::new();
        let mut updated_rel_paths: Vec<(i64, String)> = Vec::new();
        let mut updated_standalone_folder_path: Option<String> = None;
        let mut files_moved: usize = 0;

        // Collect canonical paths owned by the replaced target (and its regular sidecars)
        // so ReplaceExisting can stage reversible `.marquee-bak-*` backups rather than
        // overwriting files on disk. Untracked files are never overwritten.
        let mut replaced_owned_canon: HashSet<PathBuf> = HashSet::new();
        let mut replaced_root_path: Option<PathBuf> = None;
        if let Some((rep_root, rep_folder_path, rep_rel_paths)) = replaced_spec {
            if let Ok(rep_dir) = resolve_target_dir(&rep_root, &rep_folder_path) {
                let rep_standalone = std::fs::symlink_metadata(&rep_dir)
                    .map(|m| !m.file_type().is_symlink() && m.file_type().is_file())
                    .unwrap_or(false);
                for rel in rep_rel_paths {
                    let abs = if rep_standalone {
                        rep_dir.clone()
                    } else {
                        rep_dir.join(&rel)
                    };
                    if let Ok(checked) = ensure_within_root(&rep_root, &abs)
                        && let Ok(meta) = std::fs::symlink_metadata(&checked)
                        && !meta.file_type().is_symlink()
                        && meta.file_type().is_file()
                    {
                        for sc in collect_matching_sidecars(&checked) {
                            if ensure_within_root(&rep_root, &sc).is_ok()
                                && let Ok(sc_c) = std::fs::canonicalize(&sc)
                            {
                                replaced_owned_canon.insert(sc_c);
                            }
                        }
                        if let Ok(c) = std::fs::canonicalize(&checked) {
                            replaced_owned_canon.insert(c);
                        }
                    }
                }
            }
            replaced_root_path = Some(rep_root);
        }

        let is_standalone = std::fs::symlink_metadata(&old_dir)
            .map(|m| !m.file_type().is_symlink() && m.file_type().is_file())
            .unwrap_or(false);
        if !is_standalone {
            create_dir_all_with_perms(&dest_dir, folder_mode.as_deref())?;
        } else if let Some(parent) = dest_dir.parent() {
            create_dir_all_with_perms(parent, folder_mode.as_deref())?;
        }

        let perms_ref = perms_owned
            .as_ref()
            .map(|(d, f)| (d.as_str(), f.as_str()));

        for (file_id, rel_path) in files_to_move {
            if cancel_c.is_cancelled() {
                let rb_fail = rollback_transferred_pairs(&transferred_pairs, &staged_backups);
                return Err(append_rollback_warning(
                    CoreError::Conflict("Target move cancelled".to_string()),
                    &rb_fail,
                ));
            }

            let src_abs = if is_standalone {
                old_dir.clone()
            } else {
                old_dir.join(&rel_path)
            };
            let Ok(src_meta) = std::fs::symlink_metadata(&src_abs) else {
                continue;
            };
            if src_meta.file_type().is_symlink() || !src_meta.file_type().is_file() {
                let rb_fail = rollback_transferred_pairs(&transferred_pairs, &staged_backups);
                return Err(append_rollback_warning(
                    CoreError::validation(
                        format!(
                            "Refusing to move non-regular or symlink source path '{}'",
                            src_abs.display()
                        ),
                        Some("folder_path"),
                    ),
                    &rb_fail,
                ));
            }
            if let Err(e) = ensure_within_root(&old_root, &src_abs) {
                let rb_fail = rollback_transferred_pairs(&transferred_pairs, &staged_backups);
                return Err(append_rollback_warning(e, &rb_fail));
            }

            let mut dst_abs = if is_standalone {
                dest_dir.clone()
            } else {
                dest_dir.join(&rel_path)
            };
            let same_file = crate::media_fs::is_case_only_same_file(&src_abs, &dst_abs);

            if !same_file && std::fs::symlink_metadata(&dst_abs).is_ok() {
                if allow_filename_disambig {
                    dst_abs = disambiguate_dest_file_path(&dst_abs, &dest_label);
                } else {
                    let is_owned_by_replaced = std::fs::symlink_metadata(&dst_abs)
                        .ok()
                        .is_some_and(|m| !m.file_type().is_symlink() && m.file_type().is_file())
                        && std::fs::canonicalize(&dst_abs)
                            .ok()
                            .is_some_and(|c| replaced_owned_canon.contains(&c));
                    if is_owned_by_replaced
                        && let Some(ref rep_root) = replaced_root_path
                        && let Some(parent) = dst_abs.parent()
                    {
                        let bak =
                            parent.join(format!(".marquee-bak-{}", Uuid::new_v4().simple()));
                        if let Err(e) = std::fs::rename(&dst_abs, &bak) {
                            let rb_fail =
                                rollback_transferred_pairs(&transferred_pairs, &staged_backups);
                            return Err(append_rollback_warning(
                                CoreError::Internal(anyhow::anyhow!(
                                    "Failed staging backup of replaced file '{}': {e}",
                                    dst_abs.display()
                                )),
                                &rb_fail,
                            ));
                        }
                        staged_backups.push((bak, dst_abs.clone(), rep_root.clone()));
                    } else {
                        let rb_fail =
                            rollback_transferred_pairs(&transferred_pairs, &staged_backups);
                        return Err(append_rollback_warning(
                            CoreError::Conflict(format!(
                                "Destination file '{}' already exists on disk",
                                dst_abs.display()
                            )),
                            &rb_fail,
                        ));
                    }
                }
            }
            if !same_file && std::fs::symlink_metadata(&dst_abs).is_ok() {
                let rb_fail = rollback_transferred_pairs(&transferred_pairs, &staged_backups);
                return Err(append_rollback_warning(
                    CoreError::Conflict(format!(
                        "Destination file '{}' already exists on disk",
                        dst_abs.display()
                    )),
                    &rb_fail,
                ));
            }
            if let Err(e) = ensure_within_root(&dest_root, &dst_abs) {
                let rb_fail = rollback_transferred_pairs(&transferred_pairs, &staged_backups);
                return Err(append_rollback_warning(e, &rb_fail));
            }

            let sidecars = collect_matching_sidecars(&src_abs);

            if let Some(parent) = dst_abs.parent()
                && let Err(e) = create_dir_all_with_perms(parent, folder_mode.as_deref())
            {
                let rb_fail = rollback_transferred_pairs(&transferred_pairs, &staged_backups);
                return Err(append_rollback_warning(e, &rb_fail));
            }

            if let Err(e) = atomic_transfer_file(&src_abs, &dst_abs, TransferMode::Move, perms_ref)
            {
                let rb_fail = rollback_transferred_pairs(&transferred_pairs, &staged_backups);
                return Err(append_rollback_warning(e, &rb_fail));
            }
            transferred_pairs.push((src_abs.clone(), dst_abs.clone()));
            files_moved += 1;

            // Move matching regular non-symlink sidecars next to the moved media file.
            let old_stem = src_abs.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            let new_stem = dst_abs.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            let dst_parent = dst_abs.parent().unwrap_or(&dest_dir);
            for sc in sidecars {
                if ensure_within_root(&old_root, &sc).is_err() {
                    continue;
                }
                let Some(sc_name) = sc.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let sc_dst = dst_parent.join(remap_sidecar_filename(sc_name, old_stem, new_stem));
                if ensure_within_root(&dest_root, &sc_dst).is_err() {
                    continue;
                }
                let sc_same = std::fs::canonicalize(&sc)
                    .ok()
                    .zip(std::fs::canonicalize(&sc_dst).ok())
                    .is_some_and(|(s, d)| s == d);
                if !sc_same && std::fs::symlink_metadata(&sc_dst).is_ok() {
                    let sc_owned_by_replaced = std::fs::symlink_metadata(&sc_dst)
                        .ok()
                        .is_some_and(|m| !m.file_type().is_symlink() && m.file_type().is_file())
                        && std::fs::canonicalize(&sc_dst)
                            .ok()
                            .is_some_and(|c| replaced_owned_canon.contains(&c));
                    if sc_owned_by_replaced
                        && let Some(ref rep_root) = replaced_root_path
                        && let Some(parent) = sc_dst.parent()
                    {
                        let bak =
                            parent.join(format!(".marquee-bak-{}", Uuid::new_v4().simple()));
                        if std::fs::rename(&sc_dst, &bak).is_ok() {
                            staged_backups.push((bak, sc_dst.clone(), rep_root.clone()));
                        } else {
                            continue;
                        }
                    } else {
                        // Do not silently overwrite an unrelated existing sidecar.
                        continue;
                    }
                }
                if atomic_transfer_file(&sc, &sc_dst, TransferMode::Move, perms_ref).is_ok() {
                    transferred_pairs.push((sc, sc_dst));
                }
            }

            if is_standalone {
                if dst_abs != dest_dir {
                    let dest_root_canon =
                        std::fs::canonicalize(&dest_root).unwrap_or_else(|_| dest_root.clone());
                    let new_folder = if dest_folder_path_was_abs {
                        Some(dst_abs.to_string_lossy().to_string())
                    } else {
                        dst_abs
                            .strip_prefix(&dest_root)
                            .or_else(|_| dst_abs.strip_prefix(&dest_root_canon))
                            .ok()
                            .and_then(|p| normalize_rel_path(p).ok())
                    };
                    if let Some(nf) = new_folder {
                        updated_standalone_folder_path = Some(nf);
                    }
                    if let Some(leaf) = dst_abs.file_name().and_then(|n| n.to_str())
                        && leaf != rel_path
                    {
                        updated_rel_paths.push((file_id, leaf.to_string()));
                    }
                }
            } else if let Ok(new_rel) = dst_abs.strip_prefix(&dest_dir)
                && let Ok(norm) = normalize_rel_path(new_rel)
                && norm != rel_path
            {
                updated_rel_paths.push((file_id, norm));
            }
        }

        Ok(DiskTransferOutcome {
            transferred_pairs,
            staged_backups,
            updated_rel_paths,
            updated_standalone_folder_path,
            files_moved,
        })
    })
    .await
    .map_err(|e| CoreError::Internal(anyhow::anyhow!("move_target transfer panicked: {e}")))?
}

/// Recursively removes empty non-symlink subdirectories under `dir` (bottom-up),
/// never touching `protected_dir` or any ancestor of `protected_dir`, and never
/// descending outside `stop_at_root`. Then prunes empty ancestors up to `stop_at_root`.
fn prune_empty_relocated_dir(dir: &Path, stop_at_root: &Path, protected_dir: Option<&Path>) {
    let Ok(root_canon) = std::fs::canonicalize(stop_at_root) else {
        return;
    };
    let Ok(dir_canon) = std::fs::canonicalize(dir) else {
        return;
    };
    if dir_canon == root_canon || !dir_canon.starts_with(&root_canon) {
        return;
    }
    let protected_canon = protected_dir.and_then(|p| std::fs::canonicalize(p).ok());
    if let Some(ref prot) = protected_canon
        && (*prot == dir_canon || prot.starts_with(&dir_canon))
    {
        return;
    }
    prune_empty_children_recursive(&dir_canon, &root_canon, protected_canon.as_deref(), 0);
    let _ = prune_empty_dirs_up_to(&dir_canon, &root_canon);
}

fn prune_empty_children_recursive(
    dir: &Path,
    root_canon: &Path,
    protected_canon: Option<&Path>,
    depth: usize,
) {
    if depth >= 16 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            continue;
        }
        let Ok(child_canon) = std::fs::canonicalize(&path) else {
            continue;
        };
        if !child_canon.starts_with(root_canon) {
            continue;
        }
        if let Some(prot) = protected_canon
            && (prot == child_canon || prot.starts_with(&child_canon))
        {
            continue;
        }
        prune_empty_children_recursive(&child_canon, root_canon, protected_canon, depth + 1);
        let _ = std::fs::remove_dir(&child_canon);
    }
}

async fn post_commit_move_cleanup(
    cfg: &marquee_domain::naming::MediaManagementConfig,
    replaced_target: Option<ReplacedTargetFiles>,
    staged_backups: Vec<(PathBuf, PathBuf, PathBuf)>,
    transferred_pairs: Vec<(PathBuf, PathBuf)>,
    old_target_dir: PathBuf,
    old_root_path: PathBuf,
    dest_target_dir: PathBuf,
) {
    let recycle_bin_opt = cfg
        .recycle_bin_path
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    let delete_empty_folders = cfg.delete_empty_folders;

    let _ = tokio::task::spawn_blocking(move || {
        // Protect every destination path written by the moved target (media files and sidecars)
        // plus every staged backup's original path so post-commit cleanup of `replaced_target`
        // never deletes or recycles files that now belong to the relocated target.
        let mut protected_paths: HashSet<PathBuf> = HashSet::new();
        for (_, dst) in &transferred_pairs {
            if let Ok(c) = std::fs::canonicalize(dst) {
                protected_paths.insert(c);
            }
            protected_paths.insert(dst.clone());
        }
        for (_, logical_orig_path, _) in &staged_backups {
            if let Ok(c) = std::fs::canonicalize(logical_orig_path) {
                protected_paths.insert(c);
            }
            protected_paths.insert(logical_orig_path.clone());
        }

        // Retire staged `.marquee-bak-*` backups of overwritten replaced-target files first.
        for (bak_path, logical_orig_path, rep_root) in staged_backups {
            if let Ok(meta) = std::fs::symlink_metadata(&bak_path)
                && !meta.file_type().is_symlink()
                && meta.file_type().is_file()
            {
                if let Some(ref rb) = recycle_bin_opt {
                    let _ = move_to_recycle_bin_as(&bak_path, &logical_orig_path, &rep_root, rb);
                } else {
                    let _ = std::fs::remove_file(&bak_path);
                }
            }
        }

        if let Some(rep) = replaced_target {
            let rep_root = PathBuf::from(&rep.root_folder.path);
            if let Ok(rep_dir) = resolve_target_dir(&rep_root, &rep.target.folder_path) {
                let rep_standalone = std::fs::symlink_metadata(&rep_dir)
                    .map(|m| !m.file_type().is_symlink() && m.file_type().is_file())
                    .unwrap_or(false);
                for rf in rep.files {
                    let abs = if rep_standalone {
                        rep_dir.clone()
                    } else {
                        rep_dir.join(&rf.relative_path)
                    };
                    if let Ok(meta) = std::fs::symlink_metadata(&abs)
                        && !meta.file_type().is_symlink()
                        && meta.file_type().is_file()
                        && let Ok(safe_abs) = ensure_within_root(&rep_root, &abs)
                    {
                        let abs_protected = std::fs::canonicalize(&safe_abs)
                            .ok()
                            .is_some_and(|c| protected_paths.contains(&c))
                            || protected_paths.contains(&safe_abs)
                            || protected_paths.contains(&abs);
                        let sidecars = collect_matching_sidecars(&safe_abs);
                        if !abs_protected {
                            if let Some(ref rb) = recycle_bin_opt {
                                let _ = move_to_recycle_bin(&safe_abs, &rep_root, rb);
                            } else {
                                let _ = std::fs::remove_file(&safe_abs);
                            }
                        }
                        for sc in sidecars {
                            if let Ok(safe_sc) = ensure_within_root(&rep_root, &sc) {
                                let sc_protected = std::fs::canonicalize(&safe_sc)
                                    .ok()
                                    .is_some_and(|c| protected_paths.contains(&c))
                                    || protected_paths.contains(&safe_sc)
                                    || protected_paths.contains(&sc);
                                if sc_protected {
                                    continue;
                                }
                                if let Some(ref rb) = recycle_bin_opt {
                                    let _ = move_to_recycle_bin(&safe_sc, &rep_root, rb);
                                } else {
                                    let _ = std::fs::remove_file(&safe_sc);
                                }
                            }
                        }
                    }
                }
                if delete_empty_folders && !rep_standalone {
                    prune_empty_relocated_dir(&rep_dir, &rep_root, Some(&dest_target_dir));
                }
            }
        }
        if delete_empty_folders {
            let mut src_parents: HashSet<PathBuf> = HashSet::new();
            for (src, _) in &transferred_pairs {
                if let Some(parent) = src.parent() {
                    src_parents.insert(parent.to_path_buf());
                }
            }
            for parent in src_parents {
                if parent.is_dir() {
                    prune_empty_relocated_dir(&parent, &old_root_path, Some(&dest_target_dir));
                }
            }
            if old_target_dir.is_dir() {
                prune_empty_relocated_dir(&old_target_dir, &old_root_path, Some(&dest_target_dir));
            }
        }
    })
    .await;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rollback_transferred_pairs_reports_failures_and_appends_warning() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dst = tmp.path().join("moved.mkv");
        std::fs::write(&dst, b"video").unwrap();
        // Make src point inside a regular file so moving dst back to src fails reliably.
        let blocking_file = tmp.path().join("not-a-dir");
        std::fs::write(&blocking_file, b"blocker").unwrap();
        let impossible_src = blocking_file.join("orig.mkv");

        let failures = rollback_transferred_pairs(&[(impossible_src, dst.clone())], &[]);
        assert_eq!(failures.len(), 1);
        assert!(failures[0].contains("restore"));
        assert!(dst.exists());

        let err = append_rollback_warning(CoreError::Conflict("Commit failed".into()), &failures);
        assert!(err.to_string().contains("partial disk rollback failed"));
    }

    #[test]
    fn prune_empty_relocated_dir_cleans_season_subfolders_and_empty_targets_safely() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let old_root = tmp.path().join("old_root");
        let new_root = tmp.path().join("new_root");
        std::fs::create_dir_all(&old_root).unwrap();
        std::fs::create_dir_all(&new_root).unwrap();

        // 1. Empty show folder containing empty Season 01 / Season 02 subfolders -> all pruned
        let old_show = old_root.join("Show (2024)");
        std::fs::create_dir_all(old_show.join("Season 01")).unwrap();
        std::fs::create_dir_all(old_show.join("Season 02")).unwrap();
        let new_show = new_root.join("Show (2024)");
        std::fs::create_dir_all(&new_show).unwrap();

        prune_empty_relocated_dir(&old_show, &old_root, Some(&new_show));
        assert!(!old_show.exists(), "empty show + season folders should be pruned");
        assert!(old_root.exists(), "library root must never be pruned");
        assert!(new_show.exists(), "destination folder must remain intact");

        // 2. Non-empty folder (leftover unrelated file) is preserved while empty sibling season is pruned
        let keep_show = old_root.join("Keep (2024)");
        std::fs::create_dir_all(keep_show.join("Season 01")).unwrap();
        std::fs::create_dir_all(keep_show.join("Season 02")).unwrap();
        std::fs::write(keep_show.join("Season 02/extra.txt"), b"keep").unwrap();

        prune_empty_relocated_dir(&keep_show, &old_root, Some(&new_show));
        assert!(!keep_show.join("Season 01").exists());
        assert!(keep_show.join("Season 02/extra.txt").exists());

        // 3. Protected destination dir (same folder move) is never deleted even if empty
        let same_dir = old_root.join("Same (2024)");
        std::fs::create_dir_all(same_dir.join("Season 01")).unwrap();
        prune_empty_relocated_dir(&same_dir, &old_root, Some(&same_dir));
        assert!(same_dir.exists(), "protected destination dir must not be pruned");
        assert!(same_dir.join("Season 01").exists());
    }
}

