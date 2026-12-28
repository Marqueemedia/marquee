//! Post-commit retirement of superseded files and rollback on import DB commit failure.
//!
//! Owns `RetireFilesInput`, `retire_import_files`, `rollback_disk_transfer`, and
//! `append_rollback_warning`. Does *not* own primary or sidecar transfers (`transfer::mod`,
//! `transfer::sidecars`).
//! Invariants: uses `is_case_only_same_file` so distinct hardlinks are retired cleanly while
//! case-only SMB/APFS aliases of `dest_abs` or `same_path_backup` remain protected.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use marquee_domain::naming::MediaManagementConfig;
use marquee_domain::parser::is_video_file;

use super::DiskTransferResult;
use super::sidecars::sidecar_belongs_to_sibling_video;
use crate::error::CoreError;
use crate::media_fs::{
    TransferOutcome, atomic_move_noreplace_with_group_fallback, ensure_within_root,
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
        let mut vacated = true;
        match extra.outcome {
            TransferOutcome::Moved => {
                if let Err(e) = atomic_move_noreplace_with_group_fallback(
                    &extra.dest_abs,
                    &extra.src_abs,
                    None,
                    None,
                ) {
                    vacated = false;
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
                    vacated = false;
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
            TransferOutcome::AlreadyInPlace => {
                vacated = false;
            }
        }
        if let Some((bak, orig)) = extra.overwritten_backup
            && bak.exists()
        {
            if vacated && std::fs::symlink_metadata(&orig).is_err() {
                if let Err(e) = atomic_move_noreplace_with_group_fallback(&bak, &orig, None, None) {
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
            } else {
                tracing::error!(
                    backup_path = %bak.display(),
                    dest_path = %orig.display(),
                    vacated,
                    "Preserving sidecar backup during rollback to avoid overwriting surviving file"
                );
                failures.push(format!(
                    "preserve sidecar backup '{}' because '{}' was not vacated",
                    bak.display(),
                    orig.display()
                ));
            }
        }
    }
    let mut primary_vacated = true;
    match disk_transfer.outcome {
        TransferOutcome::Moved => {
            if let Err(e) =
                atomic_move_noreplace_with_group_fallback(dest_abs, source_path, None, None)
            {
                primary_vacated = false;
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
                primary_vacated = false;
                tracing::error!(
                    source_path = %source_path.display(),
                    dest_path = %dest_abs.display(),
                    error = %e,
                    "Failed removing copied/hardlinked primary media file during rollback"
                );
                failures.push(format!("remove primary '{}': {e}", dest_abs.display()));
            }
        }
        TransferOutcome::AlreadyInPlace => {
            primary_vacated = false;
        }
    }
    if let Some((bak, orig)) = disk_transfer.same_path_backup
        && bak.exists()
    {
        if primary_vacated && std::fs::symlink_metadata(&orig).is_err() {
            if let Err(e) = atomic_move_noreplace_with_group_fallback(&bak, &orig, None, None) {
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
        } else {
            tracing::error!(
                backup_path = %bak.display(),
                dest_path = %orig.display(),
                vacated = primary_vacated,
                "Preserving primary backup during rollback to avoid overwriting surviving file"
            );
            failures.push(format!(
                "preserve primary backup '{}' because '{}' was not vacated",
                bak.display(),
                orig.display()
            ));
        }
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
            let mut old_removed = false;
            if let Some(ref bin) = recycle_bin {
                match move_to_recycle_bin(&safe_old, &old_root, bin) {
                    Ok(rec_path) => {
                        recycled.push(rec_path);
                        old_removed = true;
                    }
                    Err(e) => tracing::warn!(
                        error = %e,
                        old_path = %safe_old.display(),
                        kind = label,
                        "Failed moving retired file to recycle bin"
                    ),
                }
            } else {
                match std::fs::remove_file(&safe_old) {
                    Ok(()) => old_removed = true,
                    Err(e) => tracing::warn!(
                        error = %e,
                        old_path = %safe_old.display(),
                        kind = label,
                        "Failed deleting retired file"
                    ),
                }
            }
            if old_removed {
                retire_orphan_sidecars_for_old_video(
                    &safe_old,
                    &old_root,
                    &input.dest_abs,
                    &input.cfg,
                    recycle_bin.as_deref(),
                    &mut recycled,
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

fn retire_orphan_sidecars_for_old_video(
    safe_old: &Path,
    old_root: &Path,
    dest_abs: &Path,
    cfg: &MediaManagementConfig,
    recycle_bin: Option<&Path>,
    recycled: &mut Vec<PathBuf>,
) {
    if cfg.extra_file_extensions.is_empty() {
        return;
    }
    let (Some(parent), Some(old_stem)) = (
        safe_old.parent(),
        safe_old.file_stem().and_then(|s| s.to_str()),
    ) else {
        return;
    };
    let old_stem_lower = old_stem.to_ascii_lowercase();
    let dest_stem_lower = dest_abs
        .file_stem()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase());
    let same_parent = dest_abs.parent() == Some(parent);
    if same_parent && dest_stem_lower.as_deref() == Some(old_stem_lower.as_str()) {
        return;
    }
    let allowed_exts: HashSet<String> = cfg
        .extra_file_extensions
        .iter()
        .map(|e| e.trim().trim_start_matches('.').to_ascii_lowercase())
        .filter(|e| !e.is_empty())
        .collect();
    if allowed_exts.is_empty() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    let sibling_files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|ft| !ft.is_symlink() && ft.is_file()))
        .map(|e| e.path())
        .collect();
    let mut remaining_video_stems_lower = Vec::new();
    for p in &sibling_files {
        if is_case_only_same_file(p, safe_old) || !is_video_file(p) {
            continue;
        }
        if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
            let sl = stem.to_ascii_lowercase();
            if sl == old_stem_lower {
                // Another video file still shares this stem; preserve its sidecars.
                return;
            }
            remaining_video_stems_lower.push(sl);
        }
    }
    if same_parent
        && let Some(ref dsl) = dest_stem_lower
        && !remaining_video_stems_lower.contains(dsl)
    {
        remaining_video_stems_lower.push(dsl.clone());
    }
    let old_prefix = format!("{old_stem_lower}.");
    for cand in sibling_files {
        if is_case_only_same_file(&cand, dest_abs) {
            continue;
        }
        let Some(name) = cand.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let name_lower = name.to_ascii_lowercase();
        if !name_lower.starts_with(&old_prefix) {
            continue;
        }
        let Some(ext) = cand.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if !allowed_exts.contains(&ext.to_ascii_lowercase()) {
            continue;
        }
        if sidecar_belongs_to_sibling_video(
            &name_lower,
            &old_stem_lower,
            &remaining_video_stems_lower,
        ) {
            continue;
        }
        let Ok(safe_sidecar) = ensure_within_root(old_root, &cand) else {
            continue;
        };
        if let Some(bin) = recycle_bin {
            match move_to_recycle_bin(&safe_sidecar, old_root, bin) {
                Ok(rec_path) => recycled.push(rec_path),
                Err(e) => tracing::warn!(
                    error = %e,
                    sidecar_path = %safe_sidecar.display(),
                    "Failed moving orphaned sidecar file to recycle bin"
                ),
            }
        } else if let Err(e) = std::fs::remove_file(&safe_sidecar) {
            tracing::warn!(
                error = %e,
                sidecar_path = %safe_sidecar.display(),
                "Failed deleting orphaned sidecar file"
            );
        }
    }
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

    #[test]
    fn rollback_disk_transfer_sync_move_failure_preserves_primary_sidecar_and_backups() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let blocker = tmp.path().join("blocker-file");
        std::fs::write(&blocker, b"not-a-directory").unwrap();

        let src_primary = blocker.join("src.mkv");
        let src_sidecar = blocker.join("src.en.srt");
        let dest_primary = tmp.path().join("dest.mkv");
        let bak_primary = tmp.path().join(".marquee-bak-primary");
        let dest_sidecar = tmp.path().join("dest.en.srt");
        let bak_sidecar = tmp.path().join(".marquee-bak-sidecar");

        std::fs::write(&dest_primary, b"new-primary").unwrap();
        std::fs::write(&bak_primary, b"old-primary").unwrap();
        std::fs::write(&dest_sidecar, b"new-sub").unwrap();
        std::fs::write(&bak_sidecar, b"old-sub").unwrap();

        let failures = rollback_disk_transfer_sync(
            &src_primary,
            &dest_primary,
            DiskTransferResult {
                outcome: TransferOutcome::Moved,
                actual_dest_abs: dest_primary.clone(),
                extra_rel_paths: vec!["dest.en.srt".to_string()],
                extras: vec![super::super::TransferredExtra {
                    src_abs: src_sidecar,
                    dest_abs: dest_sidecar.clone(),
                    outcome: TransferOutcome::Moved,
                    overwritten_backup: Some((bak_sidecar.clone(), dest_sidecar.clone())),
                }],
                same_path_backup: Some((bak_primary.clone(), dest_primary.clone())),
            },
        );

        assert_eq!(failures.len(), 4, "expected move-back + preserve-backup failures: {failures:?}");
        assert!(failures.iter().any(|f| f.contains("restore sidecar")));
        assert!(failures.iter().any(|f| f.contains("preserve sidecar backup")));
        assert!(failures.iter().any(|f| f.contains("restore primary")));
        assert!(failures.iter().any(|f| f.contains("preserve primary backup")));
        assert_eq!(std::fs::read(&dest_primary).unwrap(), b"new-primary");
        assert_eq!(std::fs::read(&bak_primary).unwrap(), b"old-primary");
        assert_eq!(std::fs::read(&dest_sidecar).unwrap(), b"new-sub");
        assert_eq!(std::fs::read(&bak_sidecar).unwrap(), b"old-sub");
    }

    #[test]
    fn rollback_disk_transfer_sync_move_and_copy_success_restores_backups() {
        let tmp = tempfile::tempdir().expect("tempdir");

        // 1. Move rollback succeeds and restores overwritten backup.
        let src_move = tmp.path().join("src-move.mkv");
        let dest_move = tmp.path().join("dest-move.mkv");
        let bak_move = tmp.path().join(".marquee-bak-move");
        std::fs::write(&dest_move, b"new-move").unwrap();
        std::fs::write(&bak_move, b"old-move").unwrap();
        let move_failures = rollback_disk_transfer_sync(
            &src_move,
            &dest_move,
            DiskTransferResult {
                outcome: TransferOutcome::Moved,
                actual_dest_abs: dest_move.clone(),
                extra_rel_paths: Vec::new(),
                extras: Vec::new(),
                same_path_backup: Some((bak_move.clone(), dest_move.clone())),
            },
        );
        assert!(move_failures.is_empty(), "unexpected failures: {move_failures:?}");
        assert_eq!(std::fs::read(&src_move).unwrap(), b"new-move");
        assert_eq!(std::fs::read(&dest_move).unwrap(), b"old-move");
        assert!(!bak_move.exists());

        // 2. Copy rollback removes destination copy and restores overwritten backup.
        let src_copy = tmp.path().join("src-copy.mkv");
        let dest_copy = tmp.path().join("dest-copy.mkv");
        let bak_copy = tmp.path().join(".marquee-bak-copy");
        std::fs::write(&src_copy, b"new-copy").unwrap();
        std::fs::write(&dest_copy, b"new-copy").unwrap();
        std::fs::write(&bak_copy, b"old-copy").unwrap();
        let copy_failures = rollback_disk_transfer_sync(
            &src_copy,
            &dest_copy,
            DiskTransferResult {
                outcome: TransferOutcome::Copied,
                actual_dest_abs: dest_copy.clone(),
                extra_rel_paths: Vec::new(),
                extras: Vec::new(),
                same_path_backup: Some((bak_copy.clone(), dest_copy.clone())),
            },
        );
        assert!(copy_failures.is_empty(), "unexpected failures: {copy_failures:?}");
        assert_eq!(std::fs::read(&src_copy).unwrap(), b"new-copy");
        assert_eq!(std::fs::read(&dest_copy).unwrap(), b"old-copy");
        assert!(!bak_copy.exists());
    }

    #[tokio::test]
    async fn retire_import_files_removes_orphan_sidecars_and_preserves_new_and_sibling_sidecars() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("root");
        let target_dir = root.join("Show");
        let recycle_dir = tmp.path().join("recycle");
        std::fs::create_dir_all(&target_dir).unwrap();
        std::fs::create_dir_all(&recycle_dir).unwrap();

        let old_video = target_dir.join("Show.S01E01.720p.mkv");
        let old_srt = target_dir.join("Show.S01E01.720p.en.srt");
        let dest_abs = target_dir.join("Show.S01E01.1080p.mkv");
        let new_srt = target_dir.join("Show.S01E01.1080p.en.srt");
        let sib_video = target_dir.join("Show.S01E01.720p.EXT.mkv");
        let sib_srt = target_dir.join("Show.S01E01.720p.EXT.en.srt");
        std::fs::write(&old_video, b"old").unwrap();
        std::fs::write(&old_srt, b"old-sub").unwrap();
        std::fs::write(&dest_abs, b"new").unwrap();
        std::fs::write(&new_srt, b"new-sub").unwrap();
        std::fs::write(&sib_video, b"sib").unwrap();
        std::fs::write(&sib_srt, b"sib-sub").unwrap();

        let cfg = MediaManagementConfig {
            recycle_bin_path: Some(recycle_dir.to_string_lossy().to_string()),
            extra_file_extensions: vec!["srt".to_string()],
            delete_empty_folders: false,
            ..Default::default()
        };

        let recycled = retire_import_files(RetireFilesInput {
            cfg,
            root_path: root.clone(),
            old_root_path: root,
            dest_abs,
            same_path_backup: None,
            extra_backups: Vec::new(),
            replaced_abs_paths: vec![old_video.clone()],
            reloc_replace_files: Vec::new(),
        })
        .await;

        assert!(!old_video.exists());
        assert!(!old_srt.exists());
        assert!(new_srt.exists());
        assert!(sib_video.exists());
        assert!(sib_srt.exists());
        assert_eq!(recycled.len(), 2);
    }
}
