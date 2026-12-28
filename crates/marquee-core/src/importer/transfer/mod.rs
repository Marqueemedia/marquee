//! Blocking disk transfer, collision resolution, and primary-file staging for imports.
//!
//! Owns `prepare_and_transfer_import`, `PreparedImportTransfer`, `DiskTransferResult`, and
//! destination de-collision. Delegates sidecar copying to `transfer::sidecars` and post-commit
//! retirement / failure rollback to `transfer::rollback_and_retire`.
//! Invariants: validates `ensure_within_root` for `target_dir` and `dest_dir` before mutating disk,
//! uses `is_case_only_same_file` so distinct hardlinks are not confused with in-place aliases,
//! and applies `resolve_chown_group` independently of `set_permissions`.

mod rollback_and_retire;
mod sidecars;

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use marquee_domain::hygiene::CompiledHygienePolicy;
use marquee_domain::naming::MediaManagementConfig;
use uuid::Uuid;

use self::sidecars::transfer_sidecars;
pub(in crate::importer) use self::sidecars::{
    sanitize_and_cap_sidecar_name, sidecar_belongs_to_sibling_video,
};
pub(in crate::importer) use self::rollback_and_retire::{
    RetireFilesInput, append_rollback_warning, retire_import_files, rollback_disk_transfer,
};
use crate::error::CoreError;
use crate::media_fs::{
    TransferMode, TransferOutcome, atomic_move_noreplace_with_group_fallback,
    atomic_transfer_file_with_group_fallback, check_minimum_free_space, ensure_within_root,
    is_case_only_same_file, normalize_rel_path, resolve_chown_group, resolve_target_base_dir,
};

pub(super) struct TransferredExtra {
    pub(super) src_abs: PathBuf,
    pub(super) dest_abs: PathBuf,
    pub(super) outcome: TransferOutcome,
    pub(super) overwritten_backup: Option<(PathBuf, PathBuf)>,
}

pub(super) struct DiskTransferResult {
    pub(super) outcome: TransferOutcome,
    pub(super) actual_dest_abs: PathBuf,
    pub(super) extra_rel_paths: Vec<String>,
    pub(super) extras: Vec<TransferredExtra>,
    pub(super) same_path_backup: Option<(PathBuf, PathBuf)>,
}

pub(super) struct PreparedImportTransfer {
    pub(super) dest_abs: PathBuf,
    pub(super) final_rel_path: String,
    pub(super) updated_standalone_folder_path: Option<String>,
    pub(super) replaced_abs_paths: Vec<PathBuf>,
    pub(super) other_superseded_ids: Vec<i64>,
    pub(super) replaced_rel_paths: Vec<String>,
    pub(super) superseded_ids: Vec<i64>,
    pub(super) disk_transfer: DiskTransferResult,
}

pub(super) struct PrepareTransferInput {
    pub(super) root_path: PathBuf,
    pub(super) old_root_path: PathBuf,
    pub(super) old_folder_rel: String,
    pub(super) target_folder_rel: String,
    pub(super) proposed_rel: String,
    pub(super) source_path: PathBuf,
    pub(super) size_bytes: i64,
    pub(super) transfer_mode: TransferMode,
    pub(super) superseded_entries: Vec<(i64, String)>,
    pub(super) replace_sibling_paths: Vec<PathBuf>,
    pub(super) cfg: MediaManagementConfig,
    pub(super) compiled_hygiene: CompiledHygienePolicy,
}

fn is_cross_device_transfer(src: &Path, dest_dir: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let Some(src_dev) = std::fs::metadata(src).ok().map(|m| m.dev()) else {
            return false;
        };
        let mut cur = dest_dir.to_path_buf();
        while !cur.exists() {
            if !cur.pop() {
                return false;
            }
        }
        let Some(dest_dev) = std::fs::metadata(&cur).ok().map(|m| m.dev()) else {
            return false;
        };
        src_dev != dest_dev
    }
    #[cfg(not(unix))]
    {
        let _ = (src, dest_dir);
        false
    }
}

fn required_extra_space_bytes(mode: TransferMode, src_size: i64, cross_device: bool) -> u64 {
    let needs_dest_space = match mode {
        TransferMode::Copy => true,
        TransferMode::HardlinkOrCopy | TransferMode::Move => cross_device,
    };
    if needs_dest_space {
        u64::try_from(src_size).unwrap_or(0)
    } else {
        0
    }
}

pub(super) async fn prepare_and_transfer_import(
    input: PrepareTransferInput,
) -> Result<PreparedImportTransfer, CoreError> {
    tokio::task::spawn_blocking(move || {
        let (mut target_dir, mut is_standalone_file) =
            resolve_target_base_dir(&input.root_path, &input.target_folder_rel)?;
        let (old_target_dir, old_is_standalone) =
            resolve_target_base_dir(&input.old_root_path, &input.old_folder_rel)?;
        // When relocating a standalone movie file to a new root where the old filename does not
        // yet exist, `resolve_target_base_dir` cannot see `is_file()`. Preserve standalone mode
        // and target the parent directory so we never create a bogus `.mkv/` directory.
        if old_is_standalone && !is_standalone_file {
            let rel_parent = Path::new(&input.target_folder_rel)
                .parent()
                .filter(|p| !p.as_os_str().is_empty());
            let dest_parent = match rel_parent {
                Some(p) if p.is_absolute() => p.to_path_buf(),
                Some(p) => input.root_path.join(p),
                None => input.root_path.clone(),
            };
            target_dir = ensure_within_root(&input.root_path, &dest_parent)?;
            is_standalone_file = true;
        }
        let cross_device = is_cross_device_transfer(&input.source_path, &target_dir);
        let extra_space_bytes =
            required_extra_space_bytes(input.transfer_mode, input.size_bytes, cross_device);
        check_minimum_free_space(
            &target_dir,
            input.cfg.minimum_free_space_mb,
            extra_space_bytes,
        )?;

        let mut superseded_paths_abs: HashSet<PathBuf> = HashSet::new();
        let mut replaced_abs_paths: Vec<PathBuf> = Vec::new();
        let mut other_superseded_ids: Vec<i64> = Vec::new();
        let mut replaced_rel_paths: Vec<String> = Vec::new();
        let mut superseded_ids: Vec<i64> = Vec::new();

        for (fid, rel) in input.superseded_entries {
            superseded_ids.push(fid);
            if let Ok(abs) = ensure_within_root(&input.old_root_path, &old_target_dir.join(&rel)) {
                let is_same_as_source = is_case_only_same_file(&input.source_path, &abs);
                if !is_same_as_source {
                    other_superseded_ids.push(fid);
                    replaced_rel_paths.push(rel);
                }
                superseded_paths_abs.insert(abs.clone());
                replaced_abs_paths.push(abs);
            } else {
                other_superseded_ids.push(fid);
                replaced_rel_paths.push(rel);
            }
        }
        // Include replaced sibling Target B's files in collision/backup detection (without adding
        // them to Target A's `superseded_ids`/`replaced_rel_paths`).
        for sib_abs in input.replace_sibling_paths {
            superseded_paths_abs.insert(sib_abs);
        }

        let (dest_abs, mut final_rel_path) = resolve_non_colliding_destination(
            &input.root_path,
            &target_dir,
            &input.proposed_rel,
            &input.source_path,
            &superseded_paths_abs,
        )?;

        let disk_transfer = transfer_primary_and_sidecars(
            &input.root_path,
            &input.source_path,
            &dest_abs,
            &target_dir,
            input.transfer_mode,
            &input.cfg,
            &input.compiled_hygiene,
            &superseded_paths_abs,
        )?;

        let final_dest_abs = disk_transfer.actual_dest_abs.clone();
        if final_dest_abs != dest_abs {
            let target_dir_canon =
                std::fs::canonicalize(&target_dir).unwrap_or_else(|_| target_dir.clone());
            if let Ok(rel) = final_dest_abs
                .strip_prefix(&target_dir_canon)
                .or_else(|_| final_dest_abs.strip_prefix(&target_dir))
                && let Ok(norm) = normalize_rel_path(rel)
            {
                final_rel_path = norm;
            }
        }

        let updated_standalone_folder_path = if is_standalone_file {
            let root_canon =
                std::fs::canonicalize(&input.root_path).unwrap_or_else(|_| input.root_path.clone());
            final_dest_abs
                .strip_prefix(&root_canon)
                .ok()
                .and_then(|p| normalize_rel_path(p).ok())
        } else {
            None
        };

        Ok::<_, CoreError>(PreparedImportTransfer {
            dest_abs: final_dest_abs,
            final_rel_path,
            updated_standalone_folder_path,
            replaced_abs_paths,
            other_superseded_ids,
            replaced_rel_paths,
            superseded_ids,
            disk_transfer,
        })
    })
    .await
    .map_err(|e| CoreError::Internal(anyhow::anyhow!("Disk transfer task panicked: {e}")))?
}

#[allow(clippy::too_many_arguments)]
fn transfer_primary_and_sidecars(
    root_path: &Path,
    source_path: &Path,
    dest_abs: &Path,
    target_dir: &Path,
    mode: TransferMode,
    cfg: &MediaManagementConfig,
    hygiene: &CompiledHygienePolicy,
    superseded_paths: &HashSet<PathBuf>,
) -> Result<DiskTransferResult, CoreError> {
    let perms = cfg
        .set_permissions
        .then_some((cfg.chmod_folder.as_str(), cfg.chmod_file.as_str()));
    let chown_group = resolve_chown_group(cfg);

    // Validate destination and target directory confinement strictly before staging backups
    // or moving the primary file so symlink escapes fail with zero filesystem side effects.
    let target_dir_canon = ensure_within_root(root_path, target_dir)?;
    let dest_parent = dest_abs.parent().ok_or_else(|| {
        CoreError::Internal(anyhow::anyhow!(
            "Destination path '{}' has no parent directory",
            dest_abs.display()
        ))
    })?;
    let dest_dir_canon = ensure_within_root(root_path, dest_parent)?;

    let is_same_file_in_place = is_case_only_same_file(source_path, dest_abs);

    let mut same_path_backup: Option<(PathBuf, PathBuf)> = None;
    if !is_same_file_in_place
        && let Ok(meta) = std::fs::symlink_metadata(dest_abs)
        && !meta.file_type().is_symlink()
        && meta.file_type().is_file()
        && superseded_paths
            .iter()
            .any(|sp| is_case_only_same_file(sp, dest_abs))
    {
        let bak = dest_dir_canon.join(format!(".marquee-bak-{}", Uuid::new_v4().simple()));
        crate::media_fs::rename_noreplace(dest_abs, &bak).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "Failed staging backup of superseded file '{}': {e}",
                dest_abs.display()
            ))
        })?;
        same_path_backup = Some((bak, dest_abs.to_path_buf()));
    }

    let (outcome, actual_dest_abs) = match atomic_transfer_file_with_group_fallback(
        source_path,
        dest_abs,
        mode,
        perms,
        chown_group,
    ) {
        Ok(pair) => pair,
        Err(err) => {
            let mut rollback_failures = Vec::new();
            if let Some((bak, orig)) = &same_path_backup
                && bak.exists()
            {
                if std::fs::symlink_metadata(orig).is_ok() {
                    let msg = format!(
                        "restore backup '{}' -> '{}' skipped because destination already exists (backup preserved)",
                        bak.display(),
                        orig.display()
                    );
                    tracing::error!(
                        source_path = %bak.display(),
                        dest_path = %orig.display(),
                        "{msg}"
                    );
                    rollback_failures.push(msg);
                } else if let Err(rb_err) =
                    atomic_move_noreplace_with_group_fallback(bak, orig, None, None)
                {
                    tracing::error!(
                        source_path = %bak.display(),
                        dest_path = %orig.display(),
                        error = %rb_err,
                        "Failed restoring primary backup after import transfer failure"
                    );
                    rollback_failures.push(format!(
                        "restore backup '{}' -> '{}': {rb_err}",
                        bak.display(),
                        orig.display()
                    ));
                }
            }
            return Err(append_rollback_warning(err, &rollback_failures));
        }
    };

    let (extra_rel_paths, extras) = transfer_sidecars(
        root_path,
        source_path,
        &actual_dest_abs,
        &dest_dir_canon,
        &target_dir_canon,
        outcome,
        mode,
        perms,
        chown_group,
        cfg,
        hygiene,
    );

    Ok(DiskTransferResult {
        outcome,
        actual_dest_abs,
        extra_rel_paths,
        extras,
        same_path_backup,
    })
}

fn resolve_non_colliding_destination(
    root_path: &Path,
    target_dir: &Path,
    proposed_rel: &str,
    source_path: &Path,
    superseded_paths: &HashSet<PathBuf>,
) -> Result<(PathBuf, String), CoreError> {
    let target_dir_canon = ensure_within_root(root_path, target_dir)?;
    let initial_checked = ensure_within_root(root_path, &target_dir_canon.join(proposed_rel))?;
    let initial_preserving_case = target_dir_canon.join(proposed_rel);
    if std::fs::symlink_metadata(&initial_checked).is_err() {
        return Ok((initial_preserving_case, proposed_rel.to_string()));
    }

    if is_case_only_same_file(source_path, &initial_checked)
        || superseded_paths
            .iter()
            .any(|sp| is_case_only_same_file(sp, &initial_checked))
    {
        return Ok((initial_preserving_case, proposed_rel.to_string()));
    }

    let rel_path = Path::new(proposed_rel);
    let parent = rel_path.parent();
    let stem = rel_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("media");
    let ext = rel_path.extension().and_then(|e| e.to_str());

    for n in 2..=99 {
        let candidate_name = match ext {
            Some(e) if !e.is_empty() => format!("{stem} ({n}).{e}"),
            _ => format!("{stem} ({n})"),
        };
        let candidate_rel_buf = match parent {
            Some(p) if !p.as_os_str().is_empty() => p.join(&candidate_name),
            _ => PathBuf::from(&candidate_name),
        };
        let candidate_rel = normalize_rel_path(&candidate_rel_buf)?;
        let candidate_abs =
            ensure_within_root(root_path, &target_dir_canon.join(&candidate_rel))?;
        if std::fs::symlink_metadata(&candidate_abs).is_err() {
            return Ok((candidate_abs, candidate_rel));
        }
    }

    Err(CoreError::Conflict(format!(
        "Too many filename collisions at '{}'",
        initial_preserving_case.display()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn resolve_non_colliding_destination_rejects_dangling_symlink_and_skips_regular_collisions() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("root");
        let target_dir = root.join("Movie (2025)");
        let src_dir = tmp.path().join("downloads");
        std::fs::create_dir_all(&target_dir).unwrap();
        std::fs::create_dir_all(&src_dir).unwrap();

        let source = src_dir.join("Movie.2025.mkv");
        std::fs::write(&source, b"video").unwrap();
        std::fs::write(target_dir.join("Movie (2025).mkv"), b"existing").unwrap();
        std::fs::write(target_dir.join("Movie (2025) (2).mkv"), b"existing2").unwrap();

        let (_dest_abs, rel) = resolve_non_colliding_destination(
            &root,
            &target_dir,
            "Movie (2025).mkv",
            &source,
            &HashSet::new(),
        )
        .expect("resolved");
        assert_eq!(rel, "Movie (2025) (3).mkv");

        symlink(
            tmp.path().join("does-not-exist.mkv"),
            target_dir.join("Movie (2025) (3).mkv"),
        )
        .unwrap();
        let err = resolve_non_colliding_destination(
            &root,
            &target_dir,
            "Movie (2025).mkv",
            &source,
            &HashSet::new(),
        )
        .unwrap_err();
        assert!(matches!(err, CoreError::Validation { .. }));
    }

    #[test]
    fn required_extra_space_bytes_accounts_for_cross_device_hardlink_and_move() {
        let size = 10_000_000_000_i64;
        assert_eq!(
            required_extra_space_bytes(TransferMode::Copy, size, false),
            size as u64
        );
        assert_eq!(
            required_extra_space_bytes(TransferMode::Copy, size, true),
            size as u64
        );
        assert_eq!(
            required_extra_space_bytes(TransferMode::HardlinkOrCopy, size, false),
            0
        );
        assert_eq!(
            required_extra_space_bytes(TransferMode::Move, size, false),
            0
        );
        assert_eq!(
            required_extra_space_bytes(TransferMode::HardlinkOrCopy, size, true),
            size as u64
        );
        assert_eq!(
            required_extra_space_bytes(TransferMode::Move, size, true),
            size as u64
        );
    }
}
