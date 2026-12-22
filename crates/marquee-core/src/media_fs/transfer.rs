//! Atomic file transfer, hardlink/reflink/copy/move execution, and recycle-bin operations.
//!
//! Owns `atomic_transfer_file`, `move_to_recycle_bin`, `cleanup_expired_recycle_bin`, and
//! `prune_empty_dirs_up_to`. Does *not* own path confinement rules (`media_fs::paths`) or DB updates.
//! Invariants: refuses symlinks/non-regular files, handles `EXDEV`/`ENAMETOOLONG` (eCryptfs) and SMB lock retries.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use walkdir::WalkDir;

use super::paths::{
    ensure_within_root, normalize_rel_path, validate_recycle_bin_path,
    validate_recycle_bin_path_with_data_dir,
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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RecycleBinCleanupSummary {
    pub deleted_files: usize,
    pub freed_bytes: u64,
    pub pruned_dirs: usize,
}

const ECRYPTFS_FALLBACK_MAX_BYTES: usize = 140;
const RENAME_LOCK_BACKOFF_MS: &[u64] = &[50, 100, 150];

fn is_cross_device_error(err: &std::io::Error) -> bool {
    if err.kind() == ErrorKind::CrossesDevices {
        return true;
    }
    #[cfg(unix)]
    {
        err.raw_os_error() == Some(rustix::io::Errno::XDEV.raw_os_error())
    }
    #[cfg(windows)]
    {
        err.raw_os_error() == Some(17) // ERROR_NOT_SAME_DEVICE
    }
    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}

fn is_name_too_long_error(err: &std::io::Error) -> bool {
    if err.kind() == ErrorKind::InvalidFilename {
        return true;
    }
    #[cfg(unix)]
    {
        err.raw_os_error() == Some(rustix::io::Errno::NAMETOOLONG.raw_os_error())
    }
    #[cfg(not(unix))]
    {
        false
    }
}

fn is_transient_rename_lock_error(err: &std::io::Error) -> bool {
    if matches!(
        err.kind(),
        ErrorKind::PermissionDenied | ErrorKind::ResourceBusy
    ) {
        return true;
    }
    #[cfg(unix)]
    {
        matches!(
            err.raw_os_error(),
            Some(code)
                if code == rustix::io::Errno::BUSY.raw_os_error()
                    || code == rustix::io::Errno::ACCESS.raw_os_error()
        )
    }
    #[cfg(windows)]
    {
        matches!(err.raw_os_error(), Some(5 | 32 | 33))
    }
    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}

/// Opens an existing regular file for reading without following symbolic links at the leaf
/// (`O_RDONLY | O_NOFOLLOW | O_CLOEXEC` on Unix), then verifies `fstat` reports a regular file.
///
/// Eliminates the TOCTOU window between `symlink_metadata` and `File::open`.
pub fn open_regular_file_nofollow(path: &Path) -> std::io::Result<std::fs::File> {
    #[cfg(unix)]
    {
        use rustix::fs::{Mode, OFlags, open};
        let fd = open(
            path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(std::io::Error::from)?;
        let file = std::fs::File::from(fd);
        let meta = file.metadata()?;
        if !meta.file_type().is_file() {
            return Err(std::io::Error::new(
                ErrorKind::InvalidInput,
                format!("'{}' is not a regular file", path.display()),
            ));
        }
        Ok(file)
    }
    #[cfg(not(unix))]
    {
        let meta = std::fs::symlink_metadata(path)?;
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err(std::io::Error::new(
                ErrorKind::InvalidInput,
                format!("'{}' is not a regular non-symlink file", path.display()),
            ));
        }
        let file = std::fs::File::open(path)?;
        if !file.metadata()?.file_type().is_file() {
            return Err(std::io::Error::new(
                ErrorKind::InvalidInput,
                format!("'{}' is not a regular file", path.display()),
            ));
        }
        Ok(file)
    }
}

/// Flushes the parent directory of `path` to durable storage (`fsync` on `O_RDONLY | O_DIRECTORY`)
/// so a newly created or renamed directory entry survives sudden power loss.
///
/// Gracefully ignores `EINVAL`, `EROFS`, `EOPNOTSUPP`, and `EBADF` on filesystems (such as
/// some SMB/CIFS or FUSE mounts) that do not support syncing directory descriptors.
pub fn sync_parent_dir(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use rustix::fs::{Mode, OFlags, fsync, open};
        let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
            return Ok(());
        };
        let dir_fd = match open(
            parent,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(
                rustix::io::Errno::INVAL
                | rustix::io::Errno::ROFS
                | rustix::io::Errno::OPNOTSUPP
                | rustix::io::Errno::ACCESS,
            ) => return Ok(()),
            Err(err) => return Err(std::io::Error::from(err)),
        };
        match fsync(&dir_fd) {
            Ok(()) => Ok(()),
            Err(
                rustix::io::Errno::INVAL
                | rustix::io::Errno::ROFS
                | rustix::io::Errno::OPNOTSUPP
                | rustix::io::Errno::BADF,
            ) => Ok(()),
            Err(err) => Err(std::io::Error::from(err)),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

fn fchmod_open_file(file: &std::fs::File, perms: Option<(&str, &str)>) {
    #[cfg(unix)]
    if let Some((_, file_mode)) = perms
        && let Some(mode) = parse_safe_unix_mode(file_mode)
    {
        let _ = rustix::fs::fchmod(file, rustix::fs::Mode::from_bits_truncate(mode as _));
    }
    #[cfg(not(unix))]
    {
        let _ = (file, perms);
    }
}

/// Atomically renames `src` to `dest`, failing with `AlreadyExists` if `dest` already exists.
///
/// Uses Linux `renameat2(RENAME_NOREPLACE)` via `rustix` when supported by the filesystem,
/// falling back to a pre-check + `std::fs::rename` only if the kernel/FS reports `ENOSYS`,
/// `EINVAL`, or `EOPNOTSUPP` (e.g. older FUSE/network mounts).
pub fn rename_noreplace(src: &Path, dest: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        match rustix::fs::renameat_with(
            rustix::fs::CWD,
            src,
            rustix::fs::CWD,
            dest,
            rustix::fs::RenameFlags::NOREPLACE,
        ) {
            Ok(()) => return Ok(()),
            Err(
                rustix::io::Errno::NOSYS | rustix::io::Errno::INVAL | rustix::io::Errno::OPNOTSUPP,
            ) => {
                // Fall through to checked std::fs::rename on filesystems without renameat2 support.
            }
            Err(err) => return Err(std::io::Error::from(err)),
        }
    }

    if std::fs::symlink_metadata(dest).is_ok() {
        return Err(std::io::Error::new(
            ErrorKind::AlreadyExists,
            format!("destination '{}' already exists", dest.display()),
        ));
    }
    std::fs::rename(src, dest)
}

fn rename_noreplace_with_retry(src: &Path, dest: &Path) -> std::io::Result<()> {
    for &delay_ms in RENAME_LOCK_BACKOFF_MS {
        match rename_noreplace(src, dest) {
            Ok(()) => return Ok(()),
            Err(err) if is_transient_rename_lock_error(&err) => {
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
            Err(err) => return Err(err),
        }
    }
    rename_noreplace(src, dest)
}

fn rename_with_retry(src: &Path, dest: &Path) -> std::io::Result<()> {
    for &delay_ms in RENAME_LOCK_BACKOFF_MS {
        match std::fs::rename(src, dest) {
            Ok(()) => return Ok(()),
            Err(err) if is_transient_rename_lock_error(&err) => {
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
            Err(err) => return Err(err),
        }
    }
    std::fs::rename(src, dest)
}

fn format_rename_error(context: &str, src: &Path, dest: &Path, err: &std::io::Error) -> CoreError {
    if is_transient_rename_lock_error(err) {
        CoreError::Internal(anyhow::anyhow!(
            "{context} '{}' -> '{}' failed after retries due to file lock/permission contention (e.g. SMB oplock or active media handle): {err}",
            src.display(),
            dest.display()
        ))
    } else {
        CoreError::Internal(anyhow::anyhow!(
            "{context} '{}' -> '{}': {err}",
            src.display(),
            dest.display()
        ))
    }
}

fn build_shortened_dest_on_enametoolong(dest: &Path) -> Option<PathBuf> {
    let parent = dest.parent()?;
    let fname = dest.file_name()?.to_str()?;
    if fname.len() <= ECRYPTFS_FALLBACK_MAX_BYTES {
        return None;
    }
    let shortened =
        marquee_domain::naming::truncate_filename_bytes(fname, ECRYPTFS_FALLBACK_MAX_BYTES);
    if shortened.is_empty() || shortened == fname {
        return None;
    }
    let candidate = parent.join(&shortened);
    if let Ok(meta) = std::fs::symlink_metadata(&candidate)
        && (meta.file_type().is_symlink() || meta.file_type().is_dir())
    {
        return None;
    }
    Some(candidate)
}

fn rename_with_retry_and_fallback(
    src: &Path,
    dest: &Path,
    allow_enametoolong_fallback: bool,
    context: &str,
) -> Result<PathBuf, CoreError> {
    match rename_with_retry(src, dest) {
        Ok(()) => Ok(dest.to_path_buf()),
        Err(e) if allow_enametoolong_fallback && is_name_too_long_error(&e) => {
            if let Some(short_dest) = build_shortened_dest_on_enametoolong(dest) {
                tracing::warn!(
                    original_dest = %dest.display(),
                    shortened_dest = %short_dest.display(),
                    "Destination filename hit ENAMETOOLONG (e.g. eCryptfs 143-byte cap); retrying with 140-byte truncated filename"
                );
                rename_with_retry(src, &short_dest)
                    .map_err(|e2| format_rename_error(context, src, &short_dest, &e2))?;
                return Ok(short_dest);
            }
            Err(format_rename_error(context, src, dest, &e))
        }
        Err(e) => Err(format_rename_error(context, src, dest, &e)),
    }
}

fn ensure_regular_non_symlink_file(path: &Path, role: &str) -> Result<(), CoreError> {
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
    atomic_transfer_file_inner(src, dest, mode, perms, false).map(|(outcome, _)| outcome)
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
    atomic_transfer_file_inner(src, dest, mode, perms, true)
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

fn atomic_transfer_file_inner(
    src: &Path,
    dest: &Path,
    mode: TransferMode,
    perms: Option<(&str, &str)>,
    allow_enametoolong_fallback: bool,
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
        let final_dest = match rename_with_retry_and_fallback(
            &tmp,
            dest,
            allow_enametoolong_fallback,
            "Failed finishing case-only rename",
        ) {
            Ok(p) => p,
            Err(err) => {
                let _ = rename_with_retry(&tmp, src);
                return Err(err);
            }
        };
        apply_file_permissions(&final_dest, perms);
        return Ok((TransferOutcome::Moved, final_dest));
    }

    let parent = dest.parent().ok_or_else(|| {
        CoreError::Internal(anyhow::anyhow!("Destination path has no parent directory"))
    })?;
    create_dir_all_with_perms(parent, perms.map(|(dir_mode, _)| dir_mode))?;

    let tmp = parent.join(format!(".marquee-tmp-{}", Uuid::new_v4().simple()));
    let _cleanup = TempFileGuard(&tmp);

    let (outcome, final_dest) = match mode {
        TransferMode::HardlinkOrCopy => match std::fs::hard_link(src, &tmp) {
            Ok(()) => {
                let actual = rename_with_retry_and_fallback(
                    &tmp,
                    dest,
                    allow_enametoolong_fallback,
                    "Failed renaming hardlinked temp",
                )?;
                (TransferOutcome::Hardlinked, actual)
            }
            Err(_) => {
                let _ = std::fs::remove_file(&tmp);
                let (actual, reflinked) = copy_to_tmp_and_rename(
                    src,
                    &tmp,
                    dest,
                    false,
                    allow_enametoolong_fallback,
                    perms,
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
            let (actual, reflinked) =
                copy_to_tmp_and_rename(src, &tmp, dest, false, allow_enametoolong_fallback, perms)?;
            let outcome = if reflinked {
                TransferOutcome::Reflinked
            } else {
                TransferOutcome::Copied
            };
            (outcome, actual)
        }
        TransferMode::Move => {
            let mut move_dest = dest.to_path_buf();
            let first_attempt = rename_with_retry(src, &move_dest);
            let rename_res = match first_attempt {
                Ok(()) => Ok(()),
                Err(e) if allow_enametoolong_fallback && is_name_too_long_error(&e) => {
                    if let Some(short_dest) = build_shortened_dest_on_enametoolong(&move_dest) {
                        tracing::warn!(
                            original_dest = %move_dest.display(),
                            shortened_dest = %short_dest.display(),
                            "Move destination filename hit ENAMETOOLONG; retrying with 140-byte truncated filename"
                        );
                        move_dest = short_dest;
                        rename_with_retry(src, &move_dest)
                    } else {
                        Err(e)
                    }
                }
                Err(e) => Err(e),
            };
            match rename_res {
                Ok(()) => (TransferOutcome::Moved, move_dest),
                Err(e) if is_cross_device_error(&e) => {
                    let actual = cross_device_copy_and_unlink(
                        src,
                        &tmp,
                        &move_dest,
                        allow_enametoolong_fallback,
                        perms,
                    )?;
                    (TransferOutcome::Moved, actual)
                }
                Err(e) => {
                    return Err(format_rename_error("Failed moving", src, &move_dest, &e));
                }
            }
        }
    };

    // Never chmod a hardlinked file: mutating its shared inode permissions can break seeding
    // torrent clients or alter permissions on files still owned by external download clients.
    // Copied/reflinked files already received `fchmod` on their temp FD before rename.
    if outcome == TransferOutcome::Moved {
        apply_file_permissions(&final_dest, perms);
    }
    Ok((outcome, final_dest))
}

struct TempFileGuard<'a>(&'a Path);

impl Drop for TempFileGuard<'_> {
    fn drop(&mut self) {
        if std::fs::symlink_metadata(self.0).is_ok() {
            let _ = std::fs::remove_file(self.0);
        }
    }
}

#[cfg(target_os = "linux")]
fn try_ficlone(src_file: &std::fs::File, dest_file: &std::fs::File) -> bool {
    rustix::fs::ioctl_ficlone(dest_file, src_file).is_ok()
}

#[cfg(not(target_os = "linux"))]
fn try_ficlone(_src_file: &std::fs::File, _dest_file: &std::fs::File) -> bool {
    false
}

fn copy_to_tmp_verified(
    src: &Path,
    tmp: &Path,
    sync_file: bool,
    perms: Option<(&str, &str)>,
) -> Result<(u64, bool), CoreError> {
    let mut src_file = open_regular_file_nofollow(src).map_err(|e| {
        CoreError::Internal(anyhow::anyhow!(
            "Failed opening source '{}' for copy: {e}",
            src.display()
        ))
    })?;
    let expected_len = src_file
        .metadata()
        .map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "Failed reading source length for '{}': {e}",
                src.display()
            ))
        })?
        .len();
    let mut tmp_file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(tmp)
        .map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "Failed creating temp file '{}': {e}",
                tmp.display()
            ))
        })?;
    // Attempt an explicit zero-copy CoW reflink (`FICLONE`) first on Linux so Btrfs, XFS
    // (`reflink=1`), and same-dataset OpenZFS 2.2+ report `TransferOutcome::Reflinked`.
    // When `FICLONE` is unavailable or returns `EXDEV` (e.g. OpenZFS 2.2+ cross-dataset same-pool
    // block cloning or NFSv4.2), fall back to `std::io::copy`, which specializes to
    // `copy_file_range(2)` on Linux while preserving `create_new(true)` symlink safety.
    let (copied, reflinked) = if expected_len > 0 && try_ficlone(&src_file, &tmp_file) {
        let cloned_len = tmp_file
            .metadata()
            .map_err(|e| {
                CoreError::Internal(anyhow::anyhow!(
                    "Failed reading cloned temp metadata '{}': {e}",
                    tmp.display()
                ))
            })?
            .len();
        (cloned_len, true)
    } else {
        let n = std::io::copy(&mut src_file, &mut tmp_file).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "Failed copying '{}' to temp '{}': {e}",
                src.display(),
                tmp.display()
            ))
        })?;
        (n, false)
    };
    verify_copied_length(src, expected_len, copied)?;
    // Apply target permissions on the open temp FD before rename (zero TOCTOU window).
    fchmod_open_file(&tmp_file, perms);
    if sync_file {
        tmp_file.sync_all().map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "Failed syncing copied temp file '{}' before finalizing move: {e}",
                tmp.display()
            ))
        })?;
    }
    Ok((copied, reflinked))
}

fn verify_copied_length(src: &Path, expected_len: u64, copied_len: u64) -> Result<(), CoreError> {
    if copied_len != expected_len {
        return Err(CoreError::Internal(anyhow::anyhow!(
            "Copied size mismatch for '{}': expected {expected_len} bytes, wrote {copied_len} bytes; refusing to finalize transfer",
            src.display()
        )));
    }
    Ok(())
}

fn copy_to_tmp_and_rename(
    src: &Path,
    tmp: &Path,
    dest: &Path,
    sync_file: bool,
    allow_enametoolong_fallback: bool,
    perms: Option<(&str, &str)>,
) -> Result<(PathBuf, bool), CoreError> {
    let (_, reflinked) = copy_to_tmp_verified(src, tmp, sync_file, perms)?;
    let actual = rename_with_retry_and_fallback(
        tmp,
        dest,
        allow_enametoolong_fallback,
        "Failed renaming temp",
    )?;
    Ok((actual, reflinked))
}

fn cross_device_copy_and_unlink(
    src: &Path,
    tmp: &Path,
    dest: &Path,
    allow_enametoolong_fallback: bool,
    perms: Option<(&str, &str)>,
) -> Result<PathBuf, CoreError> {
    let (actual_dest, _) =
        copy_to_tmp_and_rename(src, tmp, dest, true, allow_enametoolong_fallback, perms)?;
    // Ensure the new destination directory entry is durable before unlinking `src` so a sudden
    // power loss cannot persist the unlink while losing the destination entry.
    sync_parent_dir(&actual_dest).map_err(|e| {
        CoreError::Internal(anyhow::anyhow!(
            "Moved file copied to '{}' but failed syncing parent directory before unlinking '{}': {e}",
            actual_dest.display(),
            src.display()
        ))
    })?;
    if let Err(rm_err) = std::fs::remove_file(src) {
        let _ = std::fs::remove_file(&actual_dest);
        return Err(CoreError::Internal(anyhow::anyhow!(
            "Moved file copied to '{}' but failed removing source '{}': {rm_err}",
            actual_dest.display(),
            src.display()
        )));
    }
    Ok(actual_dest)
}

pub(super) fn parse_safe_unix_mode(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    if !(3..=4).contains(&trimmed.len()) || !trimmed.chars().all(|c| matches!(c, '0'..='7')) {
        return None;
    }
    let mode = u32::from_str_radix(trimmed, 8).ok()?;
    if mode <= 0o777 && (mode & 0o700) != 0 {
        Some(mode)
    } else {
        None
    }
}

pub(crate) fn create_dir_all_with_perms(
    dir: &Path,
    dir_mode: Option<&str>,
) -> Result<(), CoreError> {
    let mut to_create = Vec::new();
    let mut cur = dir.to_path_buf();
    while !cur.exists() {
        to_create.push(cur.clone());
        if !cur.pop() {
            break;
        }
    }
    if !to_create.is_empty() {
        std::fs::create_dir_all(dir).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "Failed creating directory '{}': {e}",
                dir.display()
            ))
        })?;
        #[cfg(unix)]
        if let Some(mode) = dir_mode.and_then(parse_safe_unix_mode) {
            use std::os::unix::fs::PermissionsExt;
            for created_dir in to_create.into_iter().rev() {
                if let Ok(meta) = std::fs::symlink_metadata(&created_dir)
                    && !meta.file_type().is_symlink()
                    && meta.file_type().is_dir()
                {
                    let _ = std::fs::set_permissions(
                        &created_dir,
                        std::fs::Permissions::from_mode(mode),
                    );
                }
            }
        }
    }
    #[cfg(not(unix))]
    let _ = dir_mode;
    Ok(())
}

fn apply_file_permissions(path: &Path, perms: Option<(&str, &str)>) {
    #[cfg(unix)]
    if let Some((_, file_mode)) = perms
        && let Some(mode) = parse_safe_unix_mode(file_mode)
        && let Ok(meta) = std::fs::symlink_metadata(path)
        && !meta.file_type().is_symlink()
        && meta.file_type().is_file()
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
    }
    #[cfg(not(unix))]
    let _ = (path, perms);
}

pub fn move_to_recycle_bin(
    file_path: &Path,
    root_path: &Path,
    recycle_bin_path: &Path,
) -> Result<PathBuf, CoreError> {
    move_to_recycle_bin_as(file_path, file_path, root_path, recycle_bin_path)
}

pub fn move_to_recycle_bin_as(
    src_path: &Path,
    logical_path: &Path,
    root_path: &Path,
    recycle_bin_path: &Path,
) -> Result<PathBuf, CoreError> {
    ensure_regular_non_symlink_file(src_path, "recycle source")?;
    validate_recycle_bin_path(recycle_bin_path)?;
    create_dir_all_with_perms(recycle_bin_path, None)?;

    let raw_rel = match (
        std::fs::canonicalize(logical_path),
        std::fs::canonicalize(root_path),
    ) {
        (Ok(fc), Ok(rc)) if fc.starts_with(&rc) => fc
            .strip_prefix(&rc)
            .ok()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf),
        _ => logical_path
            .strip_prefix(root_path)
            .ok()
            .map(Path::to_path_buf),
    };

    let safe_rel = raw_rel
        .as_deref()
        .and_then(|p| normalize_rel_path(p).ok())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            logical_path
                .file_name()
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("deleted_file"))
        });

    let mut dest = ensure_within_root(recycle_bin_path, &recycle_bin_path.join(&safe_rel))?;
    if std::fs::symlink_metadata(&dest).is_ok() {
        let ts = Utc::now().format("%Y%m%d%H%M%S").to_string();
        let short = &Uuid::new_v4().simple().to_string()[..8];
        let stem = dest
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("file");
        let ext = dest.extension().and_then(|e| e.to_str());
        let renamed = match ext {
            Some(e) if !e.is_empty() => format!("{stem}.{ts}.{short}.{e}"),
            _ => format!("{stem}.{ts}.{short}"),
        };
        let parent_dir = dest.parent().unwrap_or(recycle_bin_path);
        dest = ensure_within_root(recycle_bin_path, &parent_dir.join(renamed))?;
    }

    let (_, actual_dest) =
        atomic_transfer_file_with_fallback(src_path, &dest, TransferMode::Move, None)?;
    // Touch mtime so recycle-bin expiration counts from deletion time even on read-only files.
    let now = SystemTime::now();
    if let Ok(file) = std::fs::OpenOptions::new().write(true).open(&actual_dest) {
        let _ = file.set_modified(now);
    } else if let Ok(file) = std::fs::File::open(&actual_dest) {
        let _ = file.set_modified(now);
    }
    Ok(actual_dest)
}

pub fn prune_empty_dirs_up_to(start_dir: &Path, stop_at_root: &Path) -> usize {
    let Ok(root_canon) = std::fs::canonicalize(stop_at_root) else {
        return 0;
    };
    let mut removed = 0usize;
    let mut current = start_dir.to_path_buf();
    loop {
        match std::fs::symlink_metadata(&current) {
            Ok(meta) if !meta.file_type().is_symlink() && meta.file_type().is_dir() => {}
            _ => break,
        }
        let Ok(curr_canon) = std::fs::canonicalize(&current) else {
            break;
        };
        if curr_canon == root_canon || !curr_canon.starts_with(&root_canon) {
            break;
        }
        let Ok(mut entries) = std::fs::read_dir(&curr_canon) else {
            break;
        };
        if entries.next().is_some() {
            break;
        }
        if std::fs::remove_dir(&curr_canon).is_err() {
            break;
        }
        removed += 1;
        if !current.pop() {
            break;
        }
    }
    removed
}

pub fn cleanup_expired_recycle_bin(
    recycle_bin_path: &Path,
    cleanup_days: u32,
) -> Result<RecycleBinCleanupSummary, CoreError> {
    cleanup_expired_recycle_bin_with_data_dir(recycle_bin_path, cleanup_days, None)
}

pub fn cleanup_expired_recycle_bin_with_data_dir(
    recycle_bin_path: &Path,
    cleanup_days: u32,
    data_dir: Option<&Path>,
) -> Result<RecycleBinCleanupSummary, CoreError> {
    if cleanup_days == 0 {
        return Ok(RecycleBinCleanupSummary::default());
    }
    validate_recycle_bin_path_with_data_dir(recycle_bin_path, data_dir)?;
    match std::fs::symlink_metadata(recycle_bin_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return Err(CoreError::validation(
                    "recycle_bin_path must be a non-symlink directory",
                    Some("recycle_bin_path"),
                ));
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return Ok(RecycleBinCleanupSummary::default());
        }
        Err(e) => {
            return Err(CoreError::Internal(anyhow::anyhow!(
                "Failed inspecting recycle bin '{}': {e}",
                recycle_bin_path.display()
            )));
        }
    }
    let bin_canon = std::fs::canonicalize(recycle_bin_path).map_err(|e| {
        CoreError::Internal(anyhow::anyhow!(
            "Failed canonicalizing recycle bin '{}': {e}",
            recycle_bin_path.display()
        ))
    })?;
    let max_age = Duration::from_secs(u64::from(cleanup_days) * 86_400);
    let now = SystemTime::now();
    let mut summary = RecycleBinCleanupSummary::default();

    for entry in WalkDir::new(&bin_canon)
        .follow_links(false)
        .contents_first(true)
        .into_iter()
        .filter_map(Result::ok)
    {
        let path = entry.path();
        if path == bin_canon || entry.file_type().is_symlink() {
            continue;
        }
        if entry.file_type().is_file() {
            if let Ok(meta) = entry.metadata()
                && let Ok(modified) = meta.modified()
                && let Ok(elapsed) = now.duration_since(modified)
                && elapsed >= max_age
                && std::fs::remove_file(path).is_ok()
            {
                summary.deleted_files += 1;
                summary.freed_bytes = summary.freed_bytes.saturating_add(meta.len());
            }
        } else if entry.file_type().is_dir()
            && let Ok(mut rd) = std::fs::read_dir(path)
            && rd.next().is_none()
            && std::fs::remove_dir(path).is_ok()
        {
            summary.pruned_dirs += 1;
        }
    }

    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_safe_unix_mode_validates_octal_and_owner_bits() {
        assert_eq!(parse_safe_unix_mode("755"), Some(0o755));
        assert_eq!(parse_safe_unix_mode("0644"), Some(0o644));
        assert_eq!(parse_safe_unix_mode("000"), None);
        assert_eq!(parse_safe_unix_mode("4755"), None);
        assert_eq!(parse_safe_unix_mode("999"), None);
    }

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
        assert!(!std::fs::symlink_metadata(&dest).unwrap().file_type().is_symlink());
    }

    #[cfg(unix)]
    #[test]
    fn move_to_recycle_bin_refreshes_mtime_even_on_read_only_file() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("lib");
        let bin = tmp.path().join("recycle");
        std::fs::create_dir_all(&root).unwrap();
        let file_path = root.join("old.mkv");
        std::fs::write(&file_path, b"old-content").unwrap();

        let old_time = SystemTime::now() - Duration::from_secs(10 * 86_400);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&file_path)
            .unwrap()
            .set_modified(old_time)
            .unwrap();
        std::fs::set_permissions(&file_path, std::fs::Permissions::from_mode(0o444)).unwrap();

        let recycled = move_to_recycle_bin(&file_path, &root, &bin).unwrap();
        let mtime = std::fs::metadata(&recycled).unwrap().modified().unwrap();
        let age = SystemTime::now().duration_since(mtime).unwrap_or_default();
        assert!(
            age < Duration::from_secs(60),
            "recycled read-only file mtime must be refreshed to deletion time (age={age:?})"
        );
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

        // Directory sources must be rejected by both atomic_transfer_file and move_to_recycle_bin.
        assert!(atomic_transfer_file(&subdir, &tmp.path().join("out"), TransferMode::Move, None).is_err());
        assert!(move_to_recycle_bin(&subdir, &root, &bin).is_err());
        assert!(subdir.exists(), "directory must remain untouched on disk");

        // Symlink sources must be rejected by both atomic_transfer_file and move_to_recycle_bin.
        assert!(atomic_transfer_file(&link_file, &tmp.path().join("out.mkv"), TransferMode::Move, None).is_err());
        assert!(move_to_recycle_bin(&link_file, &root, &bin).is_err());
        assert!(std::fs::symlink_metadata(&link_file).is_ok());

        // Transferring a regular file onto an existing directory must also fail.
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
        let src_mode = std::fs::metadata(&src).unwrap().permissions().mode() & 0o777;
        let hl_mode = std::fs::metadata(&dest_hl).unwrap().permissions().mode() & 0o777;
        assert_eq!(src_mode, 0o600, "hardlink must not mutate seeding source mode");
        assert_eq!(hl_mode, 0o600, "hardlink shares inode mode without chmod");

        // Regular copy (or CoW reflink with independent inode) still applies requested file permissions.
        let cp_outcome =
            atomic_transfer_file(&src, &dest_cp, TransferMode::Copy, Some(("755", "644"))).unwrap();
        assert!(matches!(
            cp_outcome,
            TransferOutcome::Copied | TransferOutcome::Reflinked
        ));
        let cp_mode = std::fs::metadata(&dest_cp).unwrap().permissions().mode() & 0o777;
        assert_eq!(cp_mode, 0o644);
        assert_eq!(
            std::fs::metadata(&src).unwrap().permissions().mode() & 0o777,
            0o600,
            "copy/reflink must keep source inode permissions untouched"
        );
    }

    #[test]
    fn cross_device_move_verifies_copied_length_and_syncs_before_unlink() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src.mkv");
        let tmp_copy = tmp.path().join(".marquee-tmp-test");
        let dest = tmp.path().join("dest.mkv");
        std::fs::write(&src, b"complete-video-payload-1234567890").unwrap();

        // Size mismatch helper rejects before unlinking.
        assert!(verify_copied_length(&src, 100, 99).is_err());
        assert!(verify_copied_length(&src, 100, 100).is_ok());

        // Full cross-device copy+sync+rename+unlink path succeeds and removes source.
        let actual = cross_device_copy_and_unlink(&src, &tmp_copy, &dest, true, None).unwrap();
        assert_eq!(actual, dest);
        assert!(!src.exists());
        assert_eq!(
            std::fs::read(&dest).unwrap(),
            b"complete-video-payload-1234567890"
        );
    }

    #[cfg(unix)]
    #[test]
    fn enametoolong_fallback_truncates_filename_preserving_extension() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src.mkv");
        std::fs::write(&src, b"video").unwrap();

        // 280-byte filename exceeds POSIX NAME_MAX (255) -> kernel returns ENAMETOOLONG.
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
    }

    #[cfg(unix)]
    #[test]
    fn transient_rename_lock_classifier_detects_ebusy_and_eacces() {
        let ebusy = std::io::Error::from_raw_os_error(rustix::io::Errno::BUSY.raw_os_error());
        let eacces = std::io::Error::from_raw_os_error(rustix::io::Errno::ACCESS.raw_os_error());
        let enoent = std::io::Error::from_raw_os_error(rustix::io::Errno::NOENT.raw_os_error());
        assert!(is_transient_rename_lock_error(&ebusy));
        assert!(is_transient_rename_lock_error(&eacces));
        assert!(!is_transient_rename_lock_error(&enoent));
    }

    #[test]
    fn rename_noreplace_refuses_to_overwrite_existing_destination() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src.mkv");
        let dst = tmp.path().join("dst.mkv");
        std::fs::write(&src, b"source").unwrap();
        std::fs::write(&dst, b"existing").unwrap();

        let err = rename_noreplace(&src, &dst).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&dst).unwrap(), b"existing");
        assert!(src.exists());

        let fresh = tmp.path().join("fresh.mkv");
        rename_noreplace(&src, &fresh).unwrap();
        assert!(!src.exists());
        assert_eq!(std::fs::read(&fresh).unwrap(), b"source");
    }

    #[cfg(unix)]
    #[test]
    fn open_regular_file_nofollow_rejects_symlinks_and_dirs_and_sync_parent_dir_succeeds() {
        use std::io::Read;

        let tmp = tempfile::tempdir().unwrap();
        let file_path = tmp.path().join("real.txt");
        let link_path = tmp.path().join("link.txt");
        std::fs::write(&file_path, b"hello").unwrap();
        std::os::unix::fs::symlink(&file_path, &link_path).unwrap();

        let mut f = open_regular_file_nofollow(&file_path).unwrap();
        let mut s = String::new();
        f.read_to_string(&mut s).unwrap();
        assert_eq!(s, "hello");

        let link_err = open_regular_file_nofollow(&link_path).unwrap_err();
        assert_eq!(
            link_err.raw_os_error(),
            Some(rustix::io::Errno::LOOP.raw_os_error())
        );

        assert!(open_regular_file_nofollow(tmp.path()).is_err());
        sync_parent_dir(&file_path).unwrap();
    }
}
