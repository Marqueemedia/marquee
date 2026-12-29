//! Atomic file transfer, hardlink/reflink/copy/move dispatch, and same-file detection.
//!
//! Owns `TransferMode`, `TransferOutcome`, `atomic_transfer_file*`, `is_case_only_same_file`, and
//! `ensure_regular_non_symlink_file`. Delegates copy/reflink/`EXDEV`/`ENAMETOOLONG` fallback to
//! `transfer::copy_and_fallback` and Unix permission/group helpers to `media_fs::permissions`.
//! Invariants: refuses symlinks/non-regular files, unlinks distinct hardlink source on `Move`,
//! and verifies `symlink_metadata` after `hard_link`.

mod copy_and_fallback;

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use self::copy_and_fallback::{
    TempFileGuard, build_shortened_dest_on_enametoolong, copy_to_tmp_and_rename,
    cross_device_copy_and_unlink, format_rename_error, rename_noreplace_with_retry_and_fallback,
    rename_with_retry_and_fallback,
};
use super::os_primitives::{
    is_cross_device_error, is_name_too_long_error, rename_noreplace_with_retry, rename_with_retry,
    sync_parent_dir,
};
use super::permissions::{
    apply_file_permissions, apply_group_ownership, create_dir_all_with_perms_and_group,
};
use crate::error::CoreError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferMode {
    HardlinkOrCopy,
    Copy,
    Move,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferOutcome {
    Hardlinked,
    Reflinked,
    Copied,
    Moved,
    AlreadyInPlace,
}

pub(super) fn ensure_regular_non_symlink_file(path: &Path, role: &str) -> Result<(), CoreError> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| {
        CoreError::Internal(anyhow::anyhow!(
            "Failed reading metadata for {role} '{}': {e}",
            path.display()
        ))
    })?;
    let ft = meta.file_type();
    if ft.is_symlink() {
        return Err(CoreError::validation(
            format!("Refusing to operate on symlink {role} '{}'", path.display()),
            Some("path"),
        ));
    }
    if !ft.is_file() {
        return Err(CoreError::validation(
            format!(
                "Refusing to operate on non-regular {role} '{}' (directories are not allowed)",
                path.display()
            ),
            Some("path"),
        ));
    }
    Ok(())
}

pub fn atomic_transfer_file(
    src: &Path,
    dest: &Path,
    mode: TransferMode,
    perms: Option<(&str, &str)>,
) -> Result<TransferOutcome, CoreError> {
    atomic_transfer_file_inner(src, dest, mode, perms, None, false, false, None)
        .map(|(outcome, _)| outcome)
}

/// Transfers `src` to `dest`, returning both the [`TransferOutcome`] and the actual final
/// destination path (which may have been truncated to 140 UTF-8 bytes preserving its extension
/// if the target filesystem rejected the original filename with `ENAMETOOLONG`, e.g. eCryptfs).
pub fn atomic_transfer_file_with_fallback(
    src: &Path,
    dest: &Path,
    mode: TransferMode,
    perms: Option<(&str, &str)>,
) -> Result<(TransferOutcome, PathBuf), CoreError> {
    atomic_transfer_file_inner(src, dest, mode, perms, None, true, false, None)
}

/// Variant of [`atomic_transfer_file_with_fallback`] that also applies optional best-effort
/// Unix group ownership (`chown_group`, numeric GID or `/etc/group` name) to newly created
/// directories and moved/copied/reflinked files (never hardlinks).
pub fn atomic_transfer_file_with_group_fallback(
    src: &Path,
    dest: &Path,
    mode: TransferMode,
    perms: Option<(&str, &str)>,
    chown_group: Option<&str>,
) -> Result<(TransferOutcome, PathBuf), CoreError> {
    atomic_transfer_file_inner(src, dest, mode, perms, chown_group, true, false, None)
}

/// Non-overwriting move variant used by Organize Phase 2 so a TOCTOU destination collision can
/// never silently overwrite an existing regular file.
pub fn atomic_move_noreplace_with_group_fallback(
    src: &Path,
    dest: &Path,
    perms: Option<(&str, &str)>,
    chown_group: Option<&str>,
) -> Result<(TransferOutcome, PathBuf), CoreError> {
    atomic_transfer_file_inner(src, dest, TransferMode::Move, perms, chown_group, true, true, None)
}

/// Non-overwriting move variant that also honors a [`CancellationToken`] during chunked
/// cross-device (`EXDEV`) copies so large relocations can abort cleanly and drop temp files.
pub fn atomic_move_noreplace_with_group_fallback_cancel(
    src: &Path,
    dest: &Path,
    perms: Option<(&str, &str)>,
    chown_group: Option<&str>,
    cancel: Option<&CancellationToken>,
) -> Result<(TransferOutcome, PathBuf), CoreError> {
    atomic_transfer_file_inner(
        src,
        dest,
        TransferMode::Move,
        perms,
        chown_group,
        true,
        true,
        cancel,
    )
}

/// Applies file permissions and group ownership only when the target is not a shared hardlink
/// (`nlink <= 1`) so moving a seeding torrent's hardlink never mutates the shared inode.
fn apply_moved_perms_if_unshared(
    path: &Path,
    perms: Option<(&str, &str)>,
    chown_group: Option<&str>,
) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return;
        };
        if meta.nlink() > 1 {
            return;
        }
    }
    apply_file_permissions(path, perms);
    apply_group_ownership(path, chown_group);
}

/// Returns `true` when `a` and `b` refer to the same file path (including case-only aliases on
/// case-insensitive mounts such as Linux SMB/CIFS, NTFS-3G, exFAT, or casefold ext4, where
/// `std::fs::canonicalize` may preserve the requested casing instead of normalizing it).
///
/// Distinct hardlinks at different filenames return `false`.
pub fn is_case_only_same_file(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    if let (Ok(ca), Ok(cb)) = (std::fs::canonicalize(a), std::fs::canonicalize(b))
        && ca == cb
    {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(ma), Ok(mb)) = (std::fs::symlink_metadata(a), std::fs::symlink_metadata(b))
            && ma.dev() == mb.dev()
            && ma.ino() == mb.ino()
            && a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
        {
            return true;
        }
    }
    false
}

fn is_distinct_hardlink(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(ma), Ok(mb)) = (std::fs::symlink_metadata(a), std::fs::symlink_metadata(b))
            && ma.file_type().is_file()
            && mb.file_type().is_file()
            && ma.dev() == mb.dev()
            && ma.ino() == mb.ino()
            && !is_case_only_same_file(a, b)
        {
            return true;
        }
    }
    #[cfg(not(unix))]
    let _ = (a, b);
    false
}

#[allow(clippy::too_many_arguments)]
fn atomic_transfer_file_inner(
    src: &Path,
    dest: &Path,
    mode: TransferMode,
    perms: Option<(&str, &str)>,
    chown_group: Option<&str>,
    allow_enametoolong_fallback: bool,
    noreplace: bool,
    cancel: Option<&CancellationToken>,
) -> Result<(TransferOutcome, PathBuf), CoreError> {
    ensure_regular_non_symlink_file(src, "transfer source")?;

    let dest_meta = std::fs::symlink_metadata(dest).ok();
    if let Some(ref meta) = dest_meta
        && !meta.file_type().is_symlink()
        && meta.file_type().is_dir()
    {
        return Err(CoreError::validation(
            format!(
                "Refusing to transfer file onto existing directory '{}'",
                dest.display()
            ),
            Some("path"),
        ));
    }
    let dest_is_symlink = dest_meta
        .as_ref()
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false);

    if !dest_is_symlink && is_case_only_same_file(src, dest) {
        let same_parent = matches!(
            (
                src.parent().and_then(|p| std::fs::canonicalize(p).ok()),
                dest.parent().and_then(|p| std::fs::canonicalize(p).ok()),
            ),
            (Some(sp), Some(dp)) if sp == dp
        );
        let casing_matches = src.file_name() == dest.file_name();
        if mode != TransferMode::Move || (same_parent && casing_matches) {
            return Ok((TransferOutcome::AlreadyInPlace, dest.to_path_buf()));
        }
        // Handle true case-only rename safely via intermediate temp sibling.
        let parent = dest.parent().ok_or_else(|| {
            CoreError::Internal(anyhow::anyhow!("Destination path has no parent directory"))
        })?;
        let tmp = parent.join(format!(".marquee-tmp-{}", Uuid::new_v4().simple()));
        rename_noreplace_with_retry(src, &tmp)
            .map_err(|e| format_rename_error("Failed staging case-only rename", src, &tmp, &e))?;
        // On a case-sensitive filesystem, two distinct hardlinks with case-differing names both
        // match `is_case_only_same_file`, so `dest` still exists after staging `src -> tmp` and
        // POSIX `rename(tmp, dest)` would be a silent no-op leaving `.marquee-tmp-*` orphaned.
        // Only treat `dest` as that same hardlinked inode when both are regular non-symlink files
        // sharing `(st_dev, st_ino)` so a concurrent unrelated file at `dest` never causes us to
        // unlink `tmp` and destroy `src`'s data.
        let dest_is_same_hardlink = {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                matches!(
                    (std::fs::symlink_metadata(&tmp), std::fs::symlink_metadata(dest)),
                    (Ok(tm), Ok(dm))
                        if !tm.file_type().is_symlink()
                            && !dm.file_type().is_symlink()
                            && tm.file_type().is_file()
                            && dm.file_type().is_file()
                            && tm.dev() == dm.dev()
                            && tm.ino() == dm.ino()
                )
            }
            #[cfg(not(unix))]
            {
                false
            }
        };
        if dest_is_same_hardlink {
            if noreplace {
                let _ = rename_noreplace_with_retry(&tmp, src);
                return Err(CoreError::Conflict(format!(
                    "Destination '{}' already exists",
                    dest.display()
                )));
            }
            if let Err(e) = std::fs::remove_file(&tmp) {
                let _ = rename_noreplace_with_retry(&tmp, src);
                return Err(CoreError::Internal(anyhow::anyhow!(
                    "Failed unlinking staged hardlink source '{}': {e}",
                    tmp.display()
                )));
            }
            let _ = sync_parent_dir(&tmp);
            apply_moved_perms_if_unshared(dest, perms, chown_group);
            return Ok((TransferOutcome::Moved, dest.to_path_buf()));
        }
        let final_dest_res = if noreplace {
            rename_noreplace_with_retry_and_fallback(
                &tmp,
                dest,
                allow_enametoolong_fallback,
                "Failed finishing case-only rename",
            )
        } else {
            rename_with_retry_and_fallback(
                &tmp,
                dest,
                allow_enametoolong_fallback,
                "Failed finishing case-only rename",
            )
        };
        let final_dest = match final_dest_res {
            Ok(p) => p,
            Err(err) => {
                let _ = rename_with_retry(&tmp, src);
                return Err(err);
            }
        };
        apply_moved_perms_if_unshared(&final_dest, perms, chown_group);
        return Ok((TransferOutcome::Moved, final_dest));
    }

    // On POSIX, `rename(2)` between two distinct hardlinks to the same inode is a silent no-op
    // leaving `src` behind. When overwriting (`!noreplace`), explicitly unlink `src`.
    if mode == TransferMode::Move
        && !dest_is_symlink
        && !noreplace
        && is_distinct_hardlink(src, dest)
    {
        std::fs::remove_file(src).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "Failed unlinking duplicate hardlink source '{}' for destination '{}': {e}",
                src.display(),
                dest.display()
            ))
        })?;
        let _ = sync_parent_dir(src);
        apply_moved_perms_if_unshared(dest, perms, chown_group);
        return Ok((TransferOutcome::Moved, dest.to_path_buf()));
    }

    let parent = dest.parent().ok_or_else(|| {
        CoreError::Internal(anyhow::anyhow!("Destination path has no parent directory"))
    })?;
    create_dir_all_with_perms_and_group(
        parent,
        perms.map(|(dir_mode, _)| dir_mode),
        chown_group,
    )?;

    let tmp = parent.join(format!(".marquee-tmp-{}", Uuid::new_v4().simple()));
    let _cleanup = TempFileGuard(&tmp);

    let (outcome, final_dest) = match mode {
        TransferMode::HardlinkOrCopy => match std::fs::hard_link(src, &tmp) {
            Ok(())
                if std::fs::symlink_metadata(&tmp)
                    .is_ok_and(|m| !m.file_type().is_symlink() && m.file_type().is_file()) =>
            {
                let actual = rename_with_retry_and_fallback(
                    &tmp,
                    dest,
                    allow_enametoolong_fallback,
                    "Failed renaming hardlinked temp",
                )?;
                (TransferOutcome::Hardlinked, actual)
            }
            Ok(()) | Err(_) => {
                let _ = std::fs::remove_file(&tmp);
                let (actual, reflinked) = copy_to_tmp_and_rename(
                    src,
                    &tmp,
                    dest,
                    false,
                    allow_enametoolong_fallback,
                    perms,
                    chown_group,
                    cancel,
                )?;
                let outcome = if reflinked {
                    TransferOutcome::Reflinked
                } else {
                    TransferOutcome::Copied
                };
                (outcome, actual)
            }
        },
        TransferMode::Copy => {
            let (actual, reflinked) = copy_to_tmp_and_rename(
                src,
                &tmp,
                dest,
                false,
                allow_enametoolong_fallback,
                perms,
                chown_group,
                cancel,
            )?;
            let outcome = if reflinked {
                TransferOutcome::Reflinked
            } else {
                TransferOutcome::Copied
            };
            (outcome, actual)
        }
        TransferMode::Move => {
            let mut move_dest = dest.to_path_buf();
            let first_attempt = if noreplace {
                rename_noreplace_with_retry(src, &move_dest)
            } else {
                rename_with_retry(src, &move_dest)
            };
            let actual = match first_attempt {
                Ok(()) => move_dest,
                Err(e) if allow_enametoolong_fallback && is_name_too_long_error(&e) => {
                    if let Some(short_dest) = build_shortened_dest_on_enametoolong(&move_dest) {
                        tracing::warn!(
                            original_dest = %move_dest.display(),
                            shortened_dest = %short_dest.display(),
                            "Move destination filename hit ENAMETOOLONG; retrying noreplace with 140-byte truncated filename"
                        );
                        move_dest = short_dest;
                        match rename_noreplace_with_retry(src, &move_dest) {
                            Ok(()) => move_dest,
                            Err(e2) if is_cross_device_error(&e2) => cross_device_copy_and_unlink(
                                src,
                                &tmp,
                                &move_dest,
                                allow_enametoolong_fallback,
                                perms,
                                chown_group,
                                true,
                                cancel,
                            )?,
                            Err(e2) => {
                                return Err(format_rename_error(
                                    "Failed moving",
                                    src,
                                    &move_dest,
                                    &e2,
                                ));
                            }
                        }
                    } else {
                        return Err(format_rename_error("Failed moving", src, &move_dest, &e));
                    }
                }
                Err(e) if is_cross_device_error(&e) => cross_device_copy_and_unlink(
                    src,
                    &tmp,
                    &move_dest,
                    allow_enametoolong_fallback,
                    perms,
                    chown_group,
                    noreplace,
                    cancel,
                )?,
                Err(e) => {
                    return Err(format_rename_error("Failed moving", src, &move_dest, &e));
                }
            };
            (TransferOutcome::Moved, actual)
        }
    };

    // Never chmod/chown a hardlinked file: mutating its shared inode can break seeding
    // torrent clients. Copied/reflinked files already received `fchmod`/`fchown` on the temp FD.
    if outcome == TransferOutcome::Moved {
        apply_moved_perms_if_unshared(&final_dest, perms, chown_group);
    }
    Ok((outcome, final_dest))
}

#[cfg(test)]
mod tests {
    use super::super::recycle_bin::move_to_recycle_bin;
    use super::copy_and_fallback::{ECRYPTFS_FALLBACK_MAX_BYTES, verify_copied_length};
    use super::*;

    #[cfg(unix)]
    #[test]
    fn atomic_transfer_does_not_treat_symlink_to_src_as_already_in_place() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src.mkv");
        let dest = tmp.path().join("dest.mkv");
        std::fs::write(&src, b"video").unwrap();
        std::os::unix::fs::symlink(&src, &dest).unwrap();

        let outcome = atomic_transfer_file(&src, &dest, TransferMode::Copy, None).unwrap();
        assert!(matches!(
            outcome,
            TransferOutcome::Copied | TransferOutcome::Reflinked
        ));
        assert!(
            !std::fs::symlink_metadata(&dest)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[cfg(unix)]
    #[test]
    fn move_distinct_hardlink_unlinks_source() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("old_name.mkv");
        let dest = tmp.path().join("new_name.mkv");
        std::fs::write(&src, b"video-data").unwrap();
        std::fs::hard_link(&src, &dest).unwrap();

        let outcome = atomic_transfer_file(&src, &dest, TransferMode::Move, None).unwrap();
        assert_eq!(outcome, TransferOutcome::Moved);
        assert!(!src.exists(), "distinct hardlink source must be unlinked");
        assert_eq!(std::fs::read(&dest).unwrap(), b"video-data");
    }

    #[cfg(unix)]
    #[test]
    fn atomic_transfer_and_recycle_bin_reject_directories_and_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("lib");
        let subdir = root.join("Movie (2024)");
        let bin = tmp.path().join("recycle");
        std::fs::create_dir_all(&subdir).unwrap();
        let real_file = subdir.join("movie.mkv");
        std::fs::write(&real_file, b"video").unwrap();
        let link_file = subdir.join("link.mkv");
        std::os::unix::fs::symlink(&real_file, &link_file).unwrap();

        assert!(
            atomic_transfer_file(&subdir, &tmp.path().join("out"), TransferMode::Move, None)
                .is_err()
        );
        assert!(move_to_recycle_bin(&subdir, &root, &bin).is_err());
        assert!(subdir.exists());

        assert!(
            atomic_transfer_file(
                &link_file,
                &tmp.path().join("out.mkv"),
                TransferMode::Move,
                None
            )
            .is_err()
        );
        assert!(move_to_recycle_bin(&link_file, &root, &bin).is_err());
        assert!(std::fs::symlink_metadata(&link_file).is_ok());

        assert!(atomic_transfer_file(&real_file, &subdir, TransferMode::Move, None).is_err());
        assert!(real_file.exists());
    }

    #[cfg(unix)]
    #[test]
    fn hardlink_skips_chmod_to_preserve_seeding_inode_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("seeding.mkv");
        let dest_hl = tmp.path().join("linked.mkv");
        let dest_cp = tmp.path().join("copied.mkv");
        std::fs::write(&src, b"seeding-bytes").unwrap();
        std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o600)).unwrap();

        let hl_outcome = atomic_transfer_file(
            &src,
            &dest_hl,
            TransferMode::HardlinkOrCopy,
            Some(("755", "644")),
        )
        .unwrap();
        assert_eq!(hl_outcome, TransferOutcome::Hardlinked);
        assert_eq!(
            std::fs::metadata(&src).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(&dest_hl).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let cp_outcome =
            atomic_transfer_file(&src, &dest_cp, TransferMode::Copy, Some(("755", "644"))).unwrap();
        assert!(matches!(
            cp_outcome,
            TransferOutcome::Copied | TransferOutcome::Reflinked
        ));
        assert_eq!(
            std::fs::metadata(&dest_cp).unwrap().permissions().mode() & 0o777,
            0o644
        );
        assert_eq!(
            std::fs::metadata(&src).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn cross_device_move_verifies_copied_length_and_syncs_before_unlink() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src.mkv");
        let tmp_copy = tmp.path().join(".marquee-tmp-test");
        let dest = tmp.path().join("dest.mkv");
        std::fs::write(&src, b"complete-video-payload-1234567890").unwrap();

        assert!(verify_copied_length(&src, 100, 99).is_err());
        assert!(verify_copied_length(&src, 100, 100).is_ok());

        let actual =
            cross_device_copy_and_unlink(&src, &tmp_copy, &dest, true, None, None, false, None).unwrap();
        assert_eq!(actual, dest);
        assert!(!src.exists());
        assert_eq!(
            std::fs::read(&dest).unwrap(),
            b"complete-video-payload-1234567890"
        );
    }

    #[cfg(unix)]
    #[test]
    fn case_only_move_on_distinct_hardlinks_leaves_no_tmp_orphan() {
        let tmp = tempfile::tempdir().unwrap();
        let lower = tmp.path().join("movie.mkv");
        let upper = tmp.path().join("Movie.mkv");
        std::fs::write(&lower, b"payload").unwrap();
        std::fs::hard_link(&lower, &upper).unwrap();

        // `noreplace = true` must reject and restore `lower`.
        let err = atomic_transfer_file_inner(&lower, &upper, TransferMode::Move, None, None, false, true, None);
        assert!(matches!(err, Err(CoreError::Conflict(_))));
        assert!(lower.exists());
        assert!(upper.exists());

        // `noreplace = false` must unlink `lower` without leaking `.marquee-tmp-*`.
        let (outcome, actual) =
            atomic_transfer_file_inner(&lower, &upper, TransferMode::Move, None, None, false, false, None)
                .unwrap();
        assert_eq!(outcome, TransferOutcome::Moved);
        assert_eq!(actual, upper);
        assert!(!lower.exists());
        assert_eq!(std::fs::read(&upper).unwrap(), b"payload");
        let entries: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["Movie.mkv".to_string()]);
    }

    #[cfg(unix)]
    #[test]
    fn cross_device_move_failure_preserves_existing_dest_and_missing_src_preserves_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("dest.mkv");
        let missing_src = tmp.path().join("nonexistent.mkv");
        let tmp_copy = tmp.path().join(".marquee-tmp-fail");
        std::fs::write(&dest, b"existing-movie").unwrap();

        let err = cross_device_copy_and_unlink(&missing_src, &tmp_copy, &dest, true, None, None, false, None);
        assert!(err.is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"existing-movie");
        assert!(!tmp_copy.exists());
    }

    #[cfg(unix)]
    #[test]
    fn enametoolong_fallback_truncates_filename_preserving_extension() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src.mkv");
        std::fs::write(&src, b"video").unwrap();

        let long_name = format!("{}.mkv", "A".repeat(276));
        let dest = tmp.path().join(&long_name);
        let (outcome, actual_dest) =
            atomic_transfer_file_with_fallback(&src, &dest, TransferMode::Copy, None).unwrap();
        assert!(matches!(
            outcome,
            TransferOutcome::Copied | TransferOutcome::Reflinked
        ));
        let actual_name = actual_dest.file_name().unwrap().to_str().unwrap();
        assert!(actual_name.len() <= ECRYPTFS_FALLBACK_MAX_BYTES);
        assert!(actual_name.ends_with(".mkv"));
        assert!(actual_dest.exists());

        let src2 = tmp.path().join("src2.mkv");
        std::fs::write(&src2, b"second-video").unwrap();
        let long_name2 = format!("{}B.mkv", "A".repeat(275));
        let dest2 = tmp.path().join(&long_name2);
        let (_, actual_dest2) =
            atomic_transfer_file_with_fallback(&src2, &dest2, TransferMode::Copy, None).unwrap();
        assert_ne!(actual_dest2, actual_dest);
        assert_eq!(std::fs::read(&actual_dest).unwrap(), b"video");
        assert_eq!(std::fs::read(&actual_dest2).unwrap(), b"second-video");
    }

    #[test]
    fn atomic_move_noreplace_refuses_to_overwrite_existing_regular_file() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src.mkv");
        let dest = tmp.path().join("dest.mkv");
        std::fs::write(&src, b"new").unwrap();
        std::fs::write(&dest, b"existing").unwrap();

        assert!(atomic_move_noreplace_with_group_fallback(&src, &dest, None, None).is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"existing");
        assert_eq!(std::fs::read(&src).unwrap(), b"new");
    }

    #[cfg(unix)]
    #[test]
    fn move_hardlinked_inode_preserves_shared_mode() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let seed = tmp.path().join("seed.mkv");
        let src = tmp.path().join("src.mkv");
        let dest = tmp.path().join("dest.mkv");
        std::fs::write(&seed, b"video").unwrap();
        std::fs::set_permissions(&seed, std::fs::Permissions::from_mode(0o640)).unwrap();
        std::fs::hard_link(&seed, &src).unwrap();

        let (outcome, _) =
            atomic_move_noreplace_with_group_fallback(&src, &dest, Some(("0775", "0666")), None)
                .unwrap();
        assert_eq!(outcome, TransferOutcome::Moved);
        let mode = std::fs::metadata(&seed).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o640,
            "moving a hardlink must not mutate the shared inode's mode"
        );
    }

    #[cfg(unix)]
    #[test]
    fn atomic_move_noreplace_case_differing_distinct_hardlinks_returns_conflict() {
        let tmp = tempfile::tempdir().unwrap();
        let dir_lower = tmp.path().join("dune (2021)");
        let dir_upper = tmp.path().join("Dune (2021)");
        std::fs::create_dir_all(&dir_lower).unwrap();
        std::fs::create_dir_all(&dir_upper).unwrap();
        let src = dir_lower.join("Dune.mkv");
        let dst = dir_upper.join("Dune.mkv");
        std::fs::write(&src, b"video").unwrap();
        std::fs::hard_link(&src, &dst).unwrap();

        // Only applies on case-sensitive filesystems where both directories coexist.
        if dir_lower.exists() && dir_upper.exists() && src.exists() && dst.exists() {
            let err = atomic_move_noreplace_with_group_fallback(&src, &dst, None, None)
                .expect_err("noreplace must reject distinct hardlink at case-differing path");
            assert!(matches!(err, CoreError::Conflict(_)));
            assert!(src.exists(), "source hardlink must be restored on conflict");
            assert!(dst.exists(), "destination hardlink must remain untouched");
        }
    }

    #[test]
    fn cancellable_copy_aborts_when_token_pre_cancelled() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src.mkv");
        let dest = tmp.path().join("dest.mkv");
        let temp_file = tmp.path().join(".marquee-tmp-cancel");
        std::fs::write(&src, b"video-payload").unwrap();

        let cancel = CancellationToken::new();
        cancel.cancel();
        let err = copy_and_fallback::cross_device_copy_and_unlink(
            &src,
            &temp_file,
            &dest,
            false,
            None,
            None,
            true,
            Some(&cancel),
        )
        .expect_err("cancelled copy must return Conflict");
        assert!(matches!(err, CoreError::Conflict(_)));
        assert!(src.exists());
        assert!(!dest.exists());
        assert!(!temp_file.exists());
    }
}
