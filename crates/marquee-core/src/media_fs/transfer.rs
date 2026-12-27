//! Atomic file transfer, hardlink/reflink/copy/move execution, and permission helpers.
//!
//! Owns `atomic_transfer_file`, `atomic_transfer_file_with_fallback`, `is_case_only_same_file`,
//! `create_dir_all_with_perms`, and `parse_safe_unix_mode`. Does *not* own low-level OS syscalls
//! (`media_fs::os_primitives`), recycle bin (`media_fs::recycle_bin`), or path confinement (`media_fs::paths`).
//! Invariants: refuses symlinks/non-regular files, handles `EXDEV`/`ENAMETOOLONG` (eCryptfs) and SMB lock retries.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::os_primitives::{
    is_cross_device_error, is_name_too_long_error, is_transient_rename_lock_error,
    open_regular_file_nofollow, rename_noreplace_with_retry, rename_with_retry, sync_parent_dir,
    try_ficlone,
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

const ECRYPTFS_FALLBACK_MAX_BYTES: usize = 140;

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

fn split_stem_and_compound_suffix(filename: &str) -> (&str, String) {
    const SUB_EXTS: &[&str] = &["srt", "ass", "ssa", "sub", "idx", "vtt", "sup"];
    let Some((mut stem, mut suffix)) = filename.rsplit_once('.') else {
        return (filename, String::new());
    };
    if stem.is_empty() || suffix.is_empty() || suffix.len() > 16 {
        return (filename, String::new());
    }
    if SUB_EXTS.contains(&suffix.to_ascii_lowercase().as_str()) {
        for _ in 0..2 {
            let Some((prev_stem, tag)) = stem.rsplit_once('.') else {
                break;
            };
            let tlow = tag.to_ascii_lowercase();
            let is_tag = matches!(
                tlow.as_str(),
                "forced" | "sdh" | "hi" | "cc" | "default" | "signs" | "commentary"
                    | "eng" | "spa" | "fra" | "fre" | "deu" | "ger" | "jpn" | "ita" | "por"
                    | "rus" | "kor" | "zho" | "chi" | "ara" | "hin" | "dut" | "nld" | "pol"
                    | "swe" | "nor" | "dan" | "fin" | "tur" | "heb" | "gre" | "ell" | "ces"
                    | "cze" | "hun" | "ron" | "rum" | "tha" | "vie" | "ind" | "ukr"
            ) || (tlow.len() == 2 && tlow.bytes().all(|b| b.is_ascii_lowercase()));
            if prev_stem.is_empty() || !is_tag {
                break;
            }
            stem = prev_stem;
            suffix = &filename[prev_stem.len() + 1..];
        }
    }
    (stem, format!(".{suffix}"))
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
    if std::fs::symlink_metadata(&candidate).is_err() {
        return Some(candidate);
    }
    // Initial 140-byte truncated path is already occupied (regular file, dir, or symlink).
    // Disambiguate with ` (n)` while preserving compound subtitle suffixes (`.en.forced.srt`)
    // and keeping the total component byte length <= 140 bytes.
    let (base_stem, suffix) = split_stem_and_compound_suffix(&shortened);
    for n in 2..=99 {
        let tag = format!(" ({n})");
        let budget = ECRYPTFS_FALLBACK_MAX_BYTES.saturating_sub(tag.len() + suffix.len());
        if budget == 0 {
            break;
        }
        let mut end = base_stem.len().min(budget);
        while end > 0 && !base_stem.is_char_boundary(end) {
            end -= 1;
        }
        let trimmed = base_stem[..end].trim_end_matches([' ', '.']);
        if trimmed.is_empty() {
            break;
        }
        let alt = parent.join(format!("{trimmed}{tag}{suffix}"));
        if std::fs::symlink_metadata(&alt).is_err() {
            return Some(alt);
        }
    }
    None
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
                rename_noreplace_with_retry(src, &short_dest)
                    .map_err(|e2| format_rename_error(context, src, &short_dest, &e2))?;
                return Ok(short_dest);
            }
            Err(format_rename_error(context, src, dest, &e))
        }
        Err(e) => Err(format_rename_error(context, src, dest, &e)),
    }
}

fn rename_noreplace_with_retry_and_fallback(
    src: &Path,
    dest: &Path,
    allow_enametoolong_fallback: bool,
    context: &str,
) -> Result<PathBuf, CoreError> {
    match rename_noreplace_with_retry(src, dest) {
        Ok(()) => Ok(dest.to_path_buf()),
        Err(e) if allow_enametoolong_fallback && is_name_too_long_error(&e) => {
            if let Some(short_dest) = build_shortened_dest_on_enametoolong(dest) {
                tracing::warn!(
                    original_dest = %dest.display(),
                    shortened_dest = %short_dest.display(),
                    "Destination filename hit ENAMETOOLONG (e.g. eCryptfs 143-byte cap); retrying noreplace with 140-byte truncated filename"
                );
                rename_noreplace_with_retry(src, &short_dest)
                    .map_err(|e2| format_rename_error(context, src, &short_dest, &e2))?;
                return Ok(short_dest);
            }
            Err(format_rename_error(context, src, dest, &e))
        }
        Err(e) => Err(format_rename_error(context, src, dest, &e)),
    }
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
    atomic_transfer_file_inner(src, dest, mode, perms, None, false, false).map(|(outcome, _)| outcome)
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
    atomic_transfer_file_inner(src, dest, mode, perms, None, true, false)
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
    atomic_transfer_file_inner(src, dest, mode, perms, chown_group, true, false)
}

/// Non-overwriting move variant used by Organize Phase 2 so a TOCTOU destination collision can
/// never silently overwrite an existing regular file.
pub fn atomic_move_noreplace_with_group_fallback(
    src: &Path,
    dest: &Path,
    perms: Option<(&str, &str)>,
    chown_group: Option<&str>,
) -> Result<(TransferOutcome, PathBuf), CoreError> {
    atomic_transfer_file_inner(src, dest, TransferMode::Move, perms, chown_group, true, true)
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
    chown_group: Option<&str>,
    allow_enametoolong_fallback: bool,
    noreplace: bool,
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
        apply_file_permissions(&final_dest, perms);
        apply_group_ownership(&final_dest, chown_group);
        return Ok((TransferOutcome::Moved, final_dest));
    }

    let parent = dest.parent().ok_or_else(|| {
        CoreError::Internal(anyhow::anyhow!("Destination path has no parent directory"))
    })?;
    create_dir_all_with_perms_and_group(parent, perms.map(|(dir_mode, _)| dir_mode), chown_group)?;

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
                                noreplace,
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
                    noreplace,
                )?,
                Err(e) => {
                    return Err(format_rename_error("Failed moving", src, &move_dest, &e));
                }
            };
            (TransferOutcome::Moved, actual)
        }
    };

    // Never chmod/chown a hardlinked file: mutating its shared inode can break seeding
    // torrent clients or alter permissions on files still owned by external download clients.
    // Copied/reflinked files already received `fchmod` on their temp FD before rename.
    if outcome == TransferOutcome::Moved {
        apply_file_permissions(&final_dest, perms);
        apply_group_ownership(&final_dest, chown_group);
    } else if matches!(outcome, TransferOutcome::Copied | TransferOutcome::Reflinked) {
        apply_group_ownership(&final_dest, chown_group);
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
    noreplace: bool,
) -> Result<PathBuf, CoreError> {
    if noreplace && std::fs::symlink_metadata(dest).is_ok() {
        return Err(CoreError::Conflict(format!(
            "Destination '{}' already exists",
            dest.display()
        )));
    }
    // Stage any pre-existing regular file at `dest` so rollback on unlink failure never
    // leaves a pre-existing destination file deleted.
    let mut existing_backup: Option<PathBuf> = None;
    if !noreplace
        && let Ok(meta) = std::fs::symlink_metadata(dest)
        && !meta.file_type().is_symlink()
        && meta.file_type().is_file()
        && let Some(parent) = dest.parent()
    {
        let bak = parent.join(format!(".marquee-xdev-bak-{}", Uuid::new_v4().simple()));
        super::os_primitives::rename_noreplace(dest, &bak).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "Failed staging backup of existing destination '{}' before cross-device move: {e}",
                dest.display()
            ))
        })?;
        existing_backup = Some(bak);
    }

    let copy_res = if noreplace {
        copy_to_tmp_verified(src, tmp, true, perms).and_then(|_| {
            rename_noreplace_with_retry_and_fallback(
                tmp,
                dest,
                allow_enametoolong_fallback,
                "Failed renaming temp",
            )
        })
    } else {
        copy_to_tmp_and_rename(src, tmp, dest, true, allow_enametoolong_fallback, perms)
            .map(|(p, _)| p)
    };
    let actual_dest = match copy_res {
        Ok(p) => p,
        Err(err) => {
            if let Some(bak) = existing_backup {
                let _ = rename_with_retry(&bak, dest);
            }
            return Err(err);
        }
    };

    // Ensure the new destination directory entry is durable before unlinking `src` so a sudden
    // power loss cannot persist the unlink while losing the destination entry.
    if let Err(e) = sync_parent_dir(&actual_dest) {
        let _ = std::fs::remove_file(&actual_dest);
        if let Some(bak) = existing_backup {
            let _ = rename_with_retry(&bak, dest);
        }
        return Err(CoreError::Internal(anyhow::anyhow!(
            "Moved file copied to '{}' but failed syncing parent directory before unlinking '{}': {e}",
            actual_dest.display(),
            src.display()
        )));
    }
    if let Err(rm_err) = std::fs::remove_file(src) {
        let _ = std::fs::remove_file(&actual_dest);
        if let Some(bak) = existing_backup {
            let _ = rename_with_retry(&bak, dest);
        }
        return Err(CoreError::Internal(anyhow::anyhow!(
            "Moved file copied to '{}' but failed removing source '{}': {rm_err}",
            actual_dest.display(),
            src.display()
        )));
    }
    if let Some(bak) = existing_backup {
        let _ = std::fs::remove_file(&bak);
    }
    Ok(actual_dest)
}

pub(crate) fn parse_safe_unix_mode(raw: &str) -> Option<u32> {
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
    create_dir_all_with_perms_and_group(dir, dir_mode, None)
}

pub(crate) fn create_dir_all_with_perms_and_group(
    dir: &Path,
    dir_mode: Option<&str>,
    chown_group: Option<&str>,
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
        {
            use std::os::unix::fs::PermissionsExt;
            let mode_opt = dir_mode.and_then(parse_safe_unix_mode);
            let gid_opt = chown_group.and_then(resolve_unix_gid);
            for created_dir in to_create.into_iter().rev() {
                if let Ok(meta) = std::fs::symlink_metadata(&created_dir)
                    && !meta.file_type().is_symlink()
                    && meta.file_type().is_dir()
                {
                    if let Some(mode) = mode_opt {
                        let _ = std::fs::set_permissions(
                            &created_dir,
                            std::fs::Permissions::from_mode(mode),
                        );
                    }
                    if let Some(gid) = gid_opt {
                        let _ = rustix::fs::chown(
                            &created_dir,
                            None,
                            Some(rustix::fs::Gid::from_raw(gid)),
                        );
                    }
                }
            }
        }
    }
    #[cfg(not(unix))]
    let _ = (dir_mode, chown_group);
    Ok(())
}

#[cfg(any(unix, test))]
fn parse_group_gid_from_etc_group(contents: &str, group_name: &str) -> Option<u32> {
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split(':');
        let Some(name) = parts.next() else {
            continue;
        };
        let Some(_pw) = parts.next() else {
            continue;
        };
        let Some(gid_str) = parts.next() else {
            continue;
        };
        if name == group_name {
            return gid_str.trim().parse::<u32>().ok();
        }
    }
    None
}

#[cfg(unix)]
pub(crate) fn resolve_unix_gid(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(gid) = trimmed.parse::<u32>() {
        return Some(gid);
    }
    // Pure-Rust `/etc/group` lookup (avoids unsafe libc `getgrnam`).
    let contents = std::fs::read_to_string("/etc/group").ok()?;
    parse_group_gid_from_etc_group(&contents, trimmed)
}

pub(crate) fn apply_group_ownership(path: &Path, chown_group: Option<&str>) {
    #[cfg(unix)]
    if let Some(group) = chown_group
        && let Some(gid) = resolve_unix_gid(group)
        && let Ok(meta) = std::fs::symlink_metadata(path)
        && !meta.file_type().is_symlink()
    {
        let _ = rustix::fs::chown(path, None, Some(rustix::fs::Gid::from_raw(gid)));
    }
    #[cfg(not(unix))]
    let _ = (path, chown_group);
}

pub(crate) fn apply_file_permissions(path: &Path, perms: Option<(&str, &str)>) {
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

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;
    use std::time::{Duration, SystemTime};
    use super::super::os_primitives::{is_transient_rename_lock_error, rename_noreplace};
    use super::super::recycle_bin::move_to_recycle_bin;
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
        let actual = cross_device_copy_and_unlink(&src, &tmp_copy, &dest, true, None, false).unwrap();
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

        // Second file truncating to the same 140-byte prefix must NOT overwrite the first file.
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
    fn parse_group_gid_skips_blank_and_comment_lines() {
        let sample = "\n# comment\nmalformed\nroot:x:0:\nmedia:x:1001:alice\n";
        assert_eq!(parse_group_gid_from_etc_group(sample, "media"), Some(1001));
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
