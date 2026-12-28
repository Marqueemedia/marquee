//! Version target folder/library relocation orchestration and `TargetMoveJobHandler`.
//!
//! Owns `move_target`, shared preflight structs (`MovePreflight`, `ReplacedTargetFiles`), and
//! submodule wiring (`preflight`, `commit`, `disk`, `cleanup`).
//! Does *not* own standard single-target metadata updates (`targets::crud`).
//! Invariants: holds ascending `target_locks` across the move; zero DB write TXs during disk I/O.

mod cleanup;
mod commit;
mod disk;
mod preflight;

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use marquee_domain::routing::SiblingTargetInfo;
use marquee_domain::{
    LibraryId, MediaItemId, RootFolderId, VersionTargetId,
};
use tokio_util::sync::CancellationToken;

use marquee_db::entities::{
    media_files, root_folders, version_targets,
};

use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::jobs::{JobContext, JobHandler};
use crate::media_fs::resolve_target_dir_async;
use self::cleanup::post_commit_move_cleanup;
use self::disk::{
    append_rollback_warning, rollback_transferred_pairs, transfer_target_files_on_disk,
};
use crate::targets::types::{MoveCollisionAction, MoveTargetRequest, MoveTargetResult};
use crate::targets::TargetService;

/// Download states that are actively writing to the library folder on disk.
/// Moves are blocked only in these states; `submitting`, `queued`, and `downloading`
/// downloads live inside the download client and will read the target's updated destination
/// from the database when they finish and enter import.
pub(super) const MOVE_BLOCKING_DOWNLOAD_STATES: [&str; 2] = ["relocating", "importing"];


pub(crate) fn remap_folder_path_for_dest_root(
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

pub(super) fn sibling_to_info(s: &version_targets::Model) -> SiblingTargetInfo {
    SiblingTargetInfo {
        version_target_id: VersionTargetId::new(s.id),
        root_folder_id: RootFolderId::new(s.root_folder_id),
        label: s.label.clone(),
        folder_path: s.folder_path.clone(),
        edition: s.edition.clone(),
    }
}


impl TargetService {
    /// Runs read-only relocation preflight validation (library/root checks, active-import guards,
    /// folder containment, sibling collisions, and free space) without mutating disk or DB.
    pub async fn preflight_move_check(
        &self,
        req: &MoveTargetRequest,
        cancel: &CancellationToken,
    ) -> Result<(), CoreError> {
        let _ = self.preflight_move(req, cancel).await?;
        Ok(())
    }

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

        // 4. Post-commit cleanup: retire staged backups & replaced sibling files (including
        // `ReplaceExisting` with `move_files == false`), and optionally prune empty dirs only when
        // `move_files == true`. Never touch disk in Read-Only Mode.
        if !plan.cfg.read_only_mode && (req.move_files || plan.replaced_target.is_some()) {
            let effective_dest_dir = resolve_target_dir_async(
                plan.dest_root_path.clone(),
                transfer
                    .updated_standalone_folder_path
                    .clone()
                    .unwrap_or_else(|| plan.dest_folder_path.clone()),
            )
            .await
            .unwrap_or_else(|_| plan.dest_target_dir.clone());
            let updated_rel_map: std::collections::HashMap<i64, &str> = transfer
                .updated_rel_paths
                .iter()
                .map(|(fid, rel)| (*fid, rel.as_str()))
                .collect();
            let mut owned_dest_paths: Vec<PathBuf> = Vec::with_capacity(plan.owned_files.len() * 2);
            for f in &plan.owned_files {
                let eff_rel = updated_rel_map
                    .get(&f.id)
                    .copied()
                    .unwrap_or(f.relative_path.as_str());
                if req.move_files {
                    owned_dest_paths.push(if transfer.is_standalone {
                        effective_dest_dir.clone()
                    } else {
                        effective_dest_dir.join(eff_rel)
                    });
                } else {
                    // When `move_files == false`, surviving files may still live at `old_target_dir`
                    // or already reside at `effective_dest_dir` — protect both.
                    owned_dest_paths.push(if transfer.is_standalone {
                        plan.old_target_dir.clone()
                    } else {
                        plan.old_target_dir.join(&f.relative_path)
                    });
                    owned_dest_paths.push(if transfer.is_standalone {
                        effective_dest_dir.clone()
                    } else {
                        effective_dest_dir.join(eff_rel)
                    });
                }
            }
            post_commit_move_cleanup(
                &plan.cfg,
                plan.replaced_target,
                transfer.staged_backups,
                transfer.transferred_pairs,
                owned_dest_paths,
                plan.old_target_dir,
                plan.old_root_path,
                effective_dest_dir,
                req.move_files,
                transfer.is_standalone,
            )
            .await;
        }

        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id: MediaItemId::new(plan.target.media_item_id),
            reason: "target.relocated".to_string(),
        });
        for ev in reconciled_requests {
            self.events.publish(ev);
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

