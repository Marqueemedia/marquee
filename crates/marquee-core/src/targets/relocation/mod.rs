//! Version target folder/library relocation orchestration and `TargetMoveJobHandler`.
//!
//! Owns `move_target`, shared preflight structs (`MovePreflight`, `ReplacedTargetFiles`),
//! `remap_folder_path_for_dest_root`, and submodule wiring (`preflight`, `commit`, `disk`,
//! `rollback`, `cleanup`). Does *not* own standard single-target metadata updates (`targets::crud`).
//! Invariants: holds ascending `target_locks` across the move; zero DB write TXs during disk I/O;
//! rolls back transfers on post-transfer cancellation or Read-Only Safe Mode activation.

mod cleanup;
mod commit;
mod disk;
mod preflight;
mod rollback;

use std::collections::HashMap;
use std::path::PathBuf;

use async_trait::async_trait;
use marquee_domain::routing::SiblingTargetInfo;
use marquee_domain::{LibraryId, MediaItemId, RootFolderId, RoutingMode, VersionTargetId};
use sea_orm::EntityTrait;
use tokio_util::sync::CancellationToken;

use marquee_db::entities::{jobs, library_routing_rules, media_files, root_folders, version_targets};

use self::cleanup::post_commit_move_cleanup;
use self::disk::transfer_target_files_on_disk;
use self::rollback::{append_rollback_warning, rollback_transferred_pairs};
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::jobs::{JobContext, JobHandler};
use crate::media_fs::{load_media_management_config, resolve_target_dir_async};
use crate::targets::TargetService;
use crate::targets::types::{MoveCollisionAction, MoveTargetRequest, MoveTargetResult};
use crate::targets::validation::{LexicalRootKind, split_lexical_path};

/// Download states that are actively writing to the library folder on disk.
/// Moving targets are blocked only in these states; `submitting`, `queued`, and `downloading`
/// downloads live inside the download client and will read the target's updated destination
/// from the database when they finish and enter import.
pub(super) const MOVE_BLOCKING_DOWNLOAD_STATES: [&str; 2] = ["relocating", "importing"];

/// Download states that block deleting/replacing a sibling target under `ReplaceExisting`.
/// Deleting a sibling with any active or queued download would orphan `tracked_downloads`.
pub(super) const REPLACE_BLOCKING_DOWNLOAD_STATES: [&str; 5] = [
    "submitting",
    "queued",
    "downloading",
    "relocating",
    "importing",
];

fn join_root_with_rel(dest_root_path: &str, rel_parts: &[String]) -> String {
    let dest_trimmed = dest_root_path.trim().trim_end_matches(['/', '\\']);
    let sep = if dest_trimmed.contains('\\') && !dest_trimmed.contains('/') {
        '\\'
    } else {
        '/'
    };
    let mut out = dest_trimmed.to_string();
    for seg in rel_parts {
        if !out.is_empty() && !out.ends_with(['/', '\\']) {
            out.push(sep);
        }
        out.push_str(seg);
    }
    out
}

pub(crate) fn remap_folder_path_for_dest_root(
    old_folder_path: &str,
    old_root_path: &str,
    dest_root_path: &str,
) -> String {
    let Ok((f_kind, f_comps)) = split_lexical_path(old_folder_path) else {
        return old_folder_path.to_string();
    };
    if f_kind == LexicalRootKind::Relative {
        return old_folder_path.to_string();
    }
    if let Ok((r_kind, r_comps)) = split_lexical_path(old_root_path)
        && f_kind == r_kind
        && f_comps.len() > r_comps.len()
    {
        let case_insensitive = matches!(
            r_kind,
            LexicalRootKind::Drive(_) | LexicalRootKind::Unc(_, _)
        );
        let matches_prefix = r_comps.iter().zip(f_comps.iter()).all(|(r, f)| {
            if case_insensitive {
                r.eq_ignore_ascii_case(f)
            } else {
                r == f
            }
        });
        if matches_prefix {
            return join_root_with_rel(dest_root_path, &f_comps[r_comps.len()..]);
        }
    }
    if let Some(leaf) = f_comps.last() {
        return join_root_with_rel(dest_root_path, std::slice::from_ref(leaf));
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
    pub(super) item_media_type: String,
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

async fn rollback_transfer_async(
    pairs: Vec<(PathBuf, PathBuf)>,
    backups: Vec<(PathBuf, PathBuf, PathBuf)>,
) -> Vec<String> {
    if pairs.is_empty() && backups.is_empty() {
        return Vec::new();
    }
    match tokio::task::spawn_blocking(move || rollback_transferred_pairs(&pairs, &backups)).await {
        Ok(failures) => failures,
        Err(join_err) => {
            tracing::error!(error = %join_err, "Target move disk rollback task panicked");
            vec![format!("rollback task panicked: {join_err}")]
        }
    }
}

fn publish_deduped_request_events(events: &crate::events::EventBus, hook_events: Vec<DomainEvent>) {
    // Keep the *last* `RequestUpdated` event per `request_id` so post-update/post-rollup status wins.
    let mut last_idx: HashMap<i64, usize> = HashMap::new();
    for (idx, ev) in hook_events.iter().enumerate() {
        if let DomainEvent::RequestUpdated { request_id, .. } = ev {
            last_idx.insert(request_id.as_i64(), idx);
        }
    }
    for (idx, ev) in hook_events.into_iter().enumerate() {
        if let DomainEvent::RequestUpdated { request_id, .. } = &ev
            && last_idx.get(&request_id.as_i64()).copied() != Some(idx)
        {
            continue;
        }
        events.publish(ev);
    }
}

impl TargetService {
    /// Runs read-only relocation preflight validation (library/root checks, active-import guards,
    /// folder containment, sibling & cross-item collisions, and free space) without mutating disk or DB.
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
    /// - Automatic disk rollback if transfer, post-transfer cancellation, safe-mode toggle,
    ///   or DB commit fails.
    /// - Post-commit retirement of replaced sibling files (never before commit).
    /// - Dual outbox media-server refresh events (old/replaced dir `delete` + new dir `import`).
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

        // Re-check cancellation and live Read-Only Safe Mode after potentially slow disk I/O
        // (e.g. single-file moves that completed right after cancel or safe-mode activation).
        if cancel.is_cancelled() {
            let rb_fail =
                rollback_transfer_async(transfer.transferred_pairs, transfer.staged_backups).await;
            return Err(append_rollback_warning(
                CoreError::Conflict("Target move cancelled".to_string()),
                &rb_fail,
            ));
        }
        let pre_commit_cfg = load_media_management_config(&self.config_store).await;
        let destructive_pending =
            (req.move_files && transfer.files_moved > 0) || plan.replaced_target.is_some();
        if destructive_pending {
            match &pre_commit_cfg {
                Ok(live_cfg) if live_cfg.read_only_mode => {
                    let rb_fail =
                        rollback_transfer_async(transfer.transferred_pairs, transfer.staged_backups)
                            .await;
                    return Err(append_rollback_warning(
                        CoreError::Forbidden(
                            "Read-Only Safe Mode was enabled during relocation".to_string(),
                        ),
                        &rb_fail,
                    ));
                }
                Err(err) => {
                    let rb_fail =
                        rollback_transfer_async(transfer.transferred_pairs, transfer.staged_backups)
                            .await;
                    return Err(append_rollback_warning(
                        CoreError::Internal(anyhow::anyhow!(
                            "Failed reloading media management config before move commit: {err}"
                        )),
                        &rb_fail,
                    ));
                }
                Ok(_) => {}
            }
        }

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
                let rb_fail =
                    rollback_transfer_async(transfer.transferred_pairs, transfer.staged_backups)
                        .await;
                return Err(append_rollback_warning(err, &rb_fail));
            }
        };

        // 4. Post-commit cleanup: re-check live Read-Only Mode (fail closed on reload error).
        let live_cleanup_cfg = load_media_management_config(&self.config_store)
            .await
            .ok()
            .filter(|c| !c.read_only_mode);
        if let Some(cleanup_cfg) = live_cleanup_cfg
            && (req.move_files || plan.replaced_target.is_some())
        {
            let effective_dest_dir = resolve_target_dir_async(
                plan.dest_root_path.clone(),
                transfer
                    .updated_standalone_folder_path
                    .clone()
                    .unwrap_or_else(|| plan.dest_folder_path.clone()),
            )
            .await
            .unwrap_or_else(|_| plan.dest_target_dir.clone());
            let updated_rel_map: HashMap<i64, &str> = transfer
                .updated_rel_paths
                .iter()
                .map(|(fid, rel)| (*fid, rel.as_str()))
                .collect();
            let mut owned_dest_paths: Vec<PathBuf> = Vec::with_capacity(plan.owned_files.len() * 2);
            for f in &plan.owned_files {
                if transfer.skipped_file_ids.contains(&f.id) {
                    continue;
                }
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
                &cleanup_cfg,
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
        publish_deduped_request_events(&self.events, reconciled_requests);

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
        let mut req: MoveTargetRequest = serde_json::from_value(ctx.payload.clone())
            .map_err(|e| anyhow::anyhow!("Invalid target_move payload: {e}"))?;

        // System-queued auto-retag moves leave `created_by_user_id: None` and `routing_mode: None`
        // (so a queued auto move cannot overwrite a concurrent manual `Pinned` toggle).
        // Respect a concurrent `Pinned` toggle by skipping cleanly, and if the rule was deleted
        // while queued, clear the reference cleanly (matching `RoutingReconcileApplyJobHandler`),
        // while keeping explicit user moves strict.
        let is_auto_job = req.routing_mode.is_none()
            && jobs::Entity::find_by_id(ctx.job_id.as_i64())
                .one(ctx.runtime.db.read().conn())
                .await?
                .is_some_and(|j| j.created_by_user_id.is_none());
        if is_auto_job
            && let Some(live_target) =
                version_targets::Entity::find_by_id(req.version_target_id.as_i64())
                    .one(ctx.runtime.db.read().conn())
                    .await?
            && live_target.routing_mode != RoutingMode::Auto.as_str()
        {
            return Ok(Some(serde_json::json!({
                "skipped": true,
                "reason": "target_pinned",
                "version_target_id": req.version_target_id.as_i64(),
            })));
        }
        if let Some(Some(rid)) = req.routed_by_rule_id
            && is_auto_job
            && library_routing_rules::Entity::find_by_id(rid.as_i64())
                .one(ctx.runtime.db.read().conn())
                .await?
                .is_none()
        {
            req.routed_by_rule_id = Some(None);
        }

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
    use super::remap_folder_path_for_dest_root;

    #[test]
    fn remap_folder_path_preserves_nested_subdirs_across_posix_drive_and_unc() {
        assert_eq!(
            remap_folder_path_for_dest_root(
                "/media/movies/Collection/Film (2024)",
                "/media/movies",
                "/media/movies-4k",
            ),
            "/media/movies-4k/Collection/Film (2024)"
        );
        assert_eq!(
            remap_folder_path_for_dest_root(
                r"c:\Movies\Collection\Film (2024)",
                r"C:\Movies",
                r"D:\Movies4K",
            ),
            r"D:\Movies4K\Collection\Film (2024)"
        );
        assert_eq!(
            remap_folder_path_for_dest_root(
                r"\\nas\Media\Collection\Film (2024)",
                r"\\NAS\media",
                r"\\nas\Media4K",
            ),
            r"\\nas\Media4K\Collection\Film (2024)"
        );
        assert_eq!(
            remap_folder_path_for_dest_root("Film (2024)", "/media/movies", "/media/movies-4k"),
            "Film (2024)"
        );
    }
}
