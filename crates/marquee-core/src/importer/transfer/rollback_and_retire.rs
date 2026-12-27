//! Post-commit retirement of superseded files and rollback on import DB commit failure.
//!
//! Owns `RetireFilesInput`, `retire_import_files`, `rollback_disk_transfer`, and
//! `append_rollback_warning`. Does *not* own primary or sidecar transfers (`transfer::mod`,
//! `transfer::sidecars`).
//! Invariants: uses `is_case_only_same_file` so distinct hardlinks are retired cleanly while
//! case-only SMB/APFS aliases of `dest_abs` or `same_path_backup` remain protected.

use std::path::{Path, PathBuf};

use marquee_domain::naming::MediaManagementConfig;

use super::DiskTransferResult;
use crate::error::CoreError;
use crate::media_fs::{
    TransferMode, TransferOutcome, atomic_transfer_file, ensure_within_root,
    is_case_only_same_file, move_to_recycle_bin, move_to_recycle_bin_as, prune_empty_dirs_up_to,
};

pub(in crate::importer) struct RetireFilesInput {
    pub(in crate::importer) cfg: MediaManagementConfig,
    pub(in crate::importer) root_path: PathBuf,
    pub(in crate::importer) old_root_path: PathBuf,
    pub(in crate::importer) dest_abs: PathBuf,
    pub(in crate::importer) same_path_backup: Option<(PathBuf, PathBuf)>,
    pub(in crate::importer) extra_backups: Vec<(PathBuf, PathBuf)>,
    pub(in crate::importer) replaced_abs_paths: Vec<PathBuf>,
    pub(in crate::importer) reloc_replace_files: Vec<(PathBuf, PathBuf)>,
}

pub(in crate::importer) fn append_rollback_warning(err: CoreError, rollback_failures: &[String]) -> CoreError {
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

fn rollback_disk_transfer_sync(
    source_path: &Path,
    dest_abs: &Path,
    disk_transfer: DiskTransferResult,
) -> Vec<String> {
    let mut failures = Vec::new();
    for extra in disk_transfer.extras.into_iter().rev() {
        match extra.outcome {
            TransferOutcome::Moved => {
                if let Err(e) =
                    atomic_transfer_file(&extra.dest_abs, &extra.src_abs, TransferMode::Move, None)
                {
                    tracing::error!(
                        source_path = %extra.dest_abs.display(),
                        dest_path = %extra.src_abs.display(),
                        error = %e,
                        "Failed rolling back moved extra sidecar file"
                    );
                    failures.push(format!(
                        "restore sidecar '{}' -> '{}': {e}",
                        extra.dest_abs.display(),
                        extra.src_abs.display()
                    ));
                }
            }
            TransferOutcome::Copied | TransferOutcome::Reflinked | TransferOutcome::Hardlinked => {
                if let Err(e) = std::fs::remove_file(&extra.dest_abs)
                    && e.kind() != std::io::ErrorKind::NotFound
                {
                    tracing::error!(
                        source_path = %extra.src_abs.display(),
                        dest_path = %extra.dest_abs.display(),
                        error = %e,
                        "Failed removing copied/hardlinked extra sidecar during rollback"
                    );
                    failures.push(format!(
                        "remove sidecar '{}': {e}",
                        extra.dest_abs.display()
                    ));
                }
            }
            TransferOutcome::AlreadyInPlace => {}
        }
        if let Some((bak, orig)) = extra.overwritten_backup
            && bak.exists()
            && let Err(e) = atomic_transfer_file(&bak, &orig, TransferMode::Move, None)
        {
            tracing::error!(
                source_path = %bak.display(),
                dest_path = %orig.display(),
                error = %e,
                "Failed restoring overwritten sidecar backup during rollback"
            );
            failures.push(format!(
                "restore sidecar backup '{}' -> '{}': {e}",
                bak.display(),
                orig.display()
            ));
        }
    }
    match disk_transfer.outcome {
        TransferOutcome::Moved => {
            if let Err(e) = atomic_transfer_file(dest_abs, source_path, TransferMode::Move, None) {
                tracing::error!(
                    source_path = %dest_abs.display(),
                    dest_path = %source_path.display(),
                    error = %e,
                    "Failed rolling back moved primary media file"
                );
                failures.push(format!(
                    "restore primary '{}' -> '{}': {e}",
                    dest_abs.display(),
                    source_path.display()
                ));
            }
        }
        TransferOutcome::Copied | TransferOutcome::Reflinked | TransferOutcome::Hardlinked => {
            if let Err(e) = std::fs::remove_file(dest_abs)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                tracing::error!(
                    source_path = %source_path.display(),
                    dest_path = %dest_abs.display(),
                    error = %e,
                    "Failed removing copied/hardlinked primary media file during rollback"
                );
                failures.push(format!("remove primary '{}': {e}", dest_abs.display()));
            }
        }
        TransferOutcome::AlreadyInPlace => {}
    }
    if let Some((bak, orig)) = disk_transfer.same_path_backup
        && bak.exists()
        && let Err(e) = atomic_transfer_file(&bak, &orig, TransferMode::Move, None)
    {
        tracing::error!(
            source_path = %bak.display(),
            dest_path = %orig.display(),
            error = %e,
            "Failed restoring overwritten primary backup during rollback"
        );
        failures.push(format!(
            "restore primary backup '{}' -> '{}': {e}",
            bak.display(),
            orig.display()
        ));
    }
    failures
}

pub(in crate::importer) async fn rollback_disk_transfer(
    source_path: PathBuf,
    dest_abs: PathBuf,
    disk_transfer: DiskTransferResult,
) -> Vec<String> {
    match tokio::task::spawn_blocking(move || {
        rollback_disk_transfer_sync(&source_path, &dest_abs, disk_transfer)
    })
    .await
    {
        Ok(failures) => {
            if !failures.is_empty() {
                tracing::error!(
                    failure_count = failures.len(),
                    details = %failures.join("; "),
                    "Import disk rollback completed with partial failures; manual inspection required"
                );
            }
            failures
        }
        Err(join_err) => {
            tracing::error!(
                error = %join_err,
                "Import disk rollback task panicked"
            );
            vec![format!("rollback task panicked: {join_err}")]
        }
    }
}

/// Retires overwritten backups, superseded files, and replaced sibling files
/// strictly after the database transaction has committed.
pub(in crate::importer) async fn retire_import_files(input: RetireFilesInput) -> Vec<PathBuf> {
    tokio::task::spawn_blocking(move || {
        let mut recycled = Vec::new();
        let recycle_bin = input.cfg.recycle_bin_path.as_deref().map(PathBuf::from);
        let same_path_backup_orig = input
            .same_path_backup
            .as_ref()
            .map(|(_, orig)| orig.clone());

        for (bak_path, orig_path) in input
            .same_path_backup
            .into_iter()
            .chain(input.extra_backups)
        {
            if !bak_path.exists() {
                continue;
            }
            if let Some(ref bin) = recycle_bin {
                match move_to_recycle_bin_as(&bak_path, &orig_path, &input.root_path, bin) {
                    Ok(rec_path) => recycled.push(rec_path),
                    Err(e) => tracing::warn!(
                        error = %e,
                        backup_path = %bak_path.display(),
                        "Failed moving overwritten backup file to recycle bin"
                    ),
                }
            } else if let Err(e) = std::fs::remove_file(&bak_path) {
                tracing::warn!(
                    error = %e,
                    backup_path = %bak_path.display(),
                    "Failed removing temporary overwritten backup file"
                );
            }
        }

        let retire_targets = input
            .replaced_abs_paths
            .into_iter()
            .map(|p| (p, input.old_root_path.clone(), "superseded"))
            .chain(
                input
                    .reloc_replace_files
                    .into_iter()
                    .map(|(p, r)| (p, r, "replaced sibling")),
            );

        for (old_path, old_root, label) in retire_targets {
            if is_case_only_same_file(&old_path, &input.dest_abs) {
                continue;
            }
            if same_path_backup_orig
                .as_ref()
                .is_some_and(|orig| is_case_only_same_file(&old_path, orig))
            {
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(&old_path) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                tracing::warn!(
                    old_path = %old_path.display(),
                    kind = label,
                    "Refusing to retire non-regular or symlink path"
                );
                continue;
            }
            let safe_old = match ensure_within_root(&old_root, &old_path) {
                Ok(p) => p,
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        old_path = %old_path.display(),
                        kind = label,
                        "Refusing to retire path outside root folder"
                    );
                    continue;
                }
            };
            if is_case_only_same_file(&safe_old, &input.dest_abs) {
                continue;
            }
            if let Some(ref bin) = recycle_bin {
                match move_to_recycle_bin(&safe_old, &old_root, bin) {
                    Ok(rec_path) => recycled.push(rec_path),
                    Err(e) => tracing::warn!(
                        error = %e,
                        old_path = %safe_old.display(),
                        kind = label,
                        "Failed moving retired file to recycle bin"
                    ),
                }
            } else if let Err(e) = std::fs::remove_file(&safe_old) {
                tracing::warn!(
                    error = %e,
                    old_path = %safe_old.display(),
                    kind = label,
                    "Failed deleting retired file"
                );
            }
            if input.cfg.delete_empty_folders
                && let Some(parent) = safe_old.parent()
            {
                prune_empty_dirs_up_to(parent, &old_root);
            }
        }

        recycled
    })
    .await
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn retire_import_files_protects_case_alias_and_retires_distinct_hardlink() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("root");
        let target_dir = root.join("Movie (2025)");
        let recycle_dir = tmp.path().join("recycle");
        std::fs::create_dir_all(&target_dir).unwrap();
        std::fs::create_dir_all(&recycle_dir).unwrap();

        let dest_abs = target_dir.join("Movie (2025).mkv");
        std::fs::write(&dest_abs, b"newly-imported-4k-remux").unwrap();

        let case_alias = target_dir.join("movie (2025).mkv");
        std::fs::hard_link(&dest_abs, &case_alias).unwrap();
        assert!(is_case_only_same_file(&case_alias, &dest_abs));

        // Distinct hardlink at a different filename shares (dev, ino) but MUST still be retired.
        let distinct_hardlink = target_dir.join("Movie (2025) - Old Hardlink.mkv");
        std::fs::hard_link(&dest_abs, &distinct_hardlink).unwrap();
        assert!(!is_case_only_same_file(&distinct_hardlink, &dest_abs));

        let genuine_old = target_dir.join("Movie (2025) - 720p.mkv");
        std::fs::write(&genuine_old, b"old-720p").unwrap();

        let bak_file = target_dir.join(".marquee-bak-1234");
        std::fs::write(&bak_file, b"backed-up-old").unwrap();
        let protected_orig = target_dir.join("Movie (2025) - Protected.mkv");
        std::fs::write(&protected_orig, b"protected-dest").unwrap();

        let cfg = MediaManagementConfig {
            recycle_bin_path: Some(recycle_dir.to_string_lossy().to_string()),
            delete_empty_folders: false,
            ..Default::default()
        };

        let recycled = retire_import_files(RetireFilesInput {
            cfg,
            root_path: root.clone(),
            old_root_path: root.clone(),
            dest_abs: dest_abs.clone(),
            same_path_backup: Some((bak_file.clone(), protected_orig.clone())),
            extra_backups: Vec::new(),
            replaced_abs_paths: vec![
                case_alias.clone(),
                protected_orig.clone(),
                distinct_hardlink.clone(),
                genuine_old.clone(),
            ],
            reloc_replace_files: Vec::new(),
        })
        .await;

        assert!(dest_abs.exists());
        assert_eq!(std::fs::read(&dest_abs).unwrap(), b"newly-imported-4k-remux");
        assert!(case_alias.exists(), "same-inode case alias must be skipped");
        assert!(protected_orig.exists());
        assert!(!distinct_hardlink.exists(), "distinct hardlink must be retired");
        assert!(!bak_file.exists());
        assert!(!genuine_old.exists());
        assert_eq!(recycled.len(), 3);
    }

    #[test]
    fn rollback_disk_transfer_sync_reports_partial_failures_and_logs() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let missing_dest = tmp.path().join("nonexistent-dest.mkv");
        let missing_src = tmp.path().join("no-such-dir").join("source.mkv");

        let failures = rollback_disk_transfer_sync(
            &missing_src,
            &missing_dest,
            DiskTransferResult {
                outcome: TransferOutcome::Moved,
                actual_dest_abs: missing_dest.clone(),
                extra_rel_paths: Vec::new(),
                extras: Vec::new(),
                same_path_backup: None,
            },
        );
        assert_eq!(failures.len(), 1);
        assert!(failures[0].contains("restore primary"));

        let err = append_rollback_warning(CoreError::Conflict("DB commit failed".into()), &failures);
        assert!(err.to_string().contains("partial disk rollback failed"));
    }
}
