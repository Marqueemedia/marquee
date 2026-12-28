//! Copy, CoW reflink, `EXDEV` cross-device move, and `ENAMETOOLONG` filename fallback helpers.
//!
//! Owns `copy_to_tmp_verified`, `copy_to_tmp_and_rename`, `cross_device_copy_and_unlink`,
//! `rename_with_retry_and_fallback`, and `TempFileGuard`. Does *not* own top-level transfer mode
//! dispatch (`transfer::mod`) or Unix permission parsing (`media_fs::permissions`).
//! Invariants: applies `fchmod`/`fchown` on the open temp FD before rename, verifies copied byte
//! length, and syncs parent directory before unlinking source on `EXDEV` moves.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::super::os_primitives::{
    is_name_too_long_error, is_transient_rename_lock_error, open_regular_file_nofollow,
    rename_noreplace_with_retry, rename_with_retry, sync_parent_dir, try_ficlone,
};
use super::super::permissions::fapply_file_perms_and_group;
use crate::error::CoreError;

pub(super) const ECRYPTFS_FALLBACK_MAX_BYTES: usize = 140;

pub(super) struct TempFileGuard<'a>(pub(super) &'a Path);

impl Drop for TempFileGuard<'_> {
    fn drop(&mut self) {
        if std::fs::symlink_metadata(self.0).is_ok() {
            let _ = std::fs::remove_file(self.0);
        }
    }
}

pub(super) fn format_rename_error(
    context: &str,
    src: &Path,
    dest: &Path,
    err: &std::io::Error,
) -> CoreError {
    if err.kind() == std::io::ErrorKind::AlreadyExists {
        CoreError::Conflict(format!(
            "{context} '{}' -> '{}': {err}",
            src.display(),
            dest.display()
        ))
    } else if is_transient_rename_lock_error(err) {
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

pub(super) fn build_shortened_dest_on_enametoolong(dest: &Path) -> Option<PathBuf> {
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

pub(super) fn rename_with_retry_and_fallback(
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

pub(super) fn rename_noreplace_with_retry_and_fallback(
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

pub(super) fn verify_copied_length(
    src: &Path,
    expected_len: u64,
    copied_len: u64,
) -> Result<(), CoreError> {
    if copied_len != expected_len {
        return Err(CoreError::Internal(anyhow::anyhow!(
            "Copied size mismatch for '{}': expected {expected_len} bytes, wrote {copied_len} bytes; refusing to finalize transfer",
            src.display()
        )));
    }
    Ok(())
}

fn copy_cancellable(
    src_file: &mut std::fs::File,
    tmp_file: &mut std::fs::File,
    src: &Path,
    tmp: &Path,
    cancel: &CancellationToken,
) -> Result<u64, CoreError> {
    let mut buf = vec![0u8; 256 * 1024];
    let mut total = 0u64;
    loop {
        if cancel.is_cancelled() {
            return Err(CoreError::Conflict("Transfer cancelled".to_string()));
        }
        let n = src_file.read(&mut buf).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "Failed reading source '{}' during copy: {e}",
                src.display()
            ))
        })?;
        if n == 0 {
            return Ok(total);
        }
        tmp_file.write_all(&buf[..n]).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "Failed writing temp '{}' during copy: {e}",
                tmp.display()
            ))
        })?;
        total += n as u64;
    }
}

fn copy_to_tmp_verified(
    src: &Path,
    tmp: &Path,
    sync_file: bool,
    perms: Option<(&str, &str)>,
    chown_group: Option<&str>,
    cancel: Option<&CancellationToken>,
) -> Result<(u64, bool), CoreError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(CoreError::Conflict("Transfer cancelled".to_string()));
    }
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
    } else if let Some(token) = cancel {
        let n = copy_cancellable(&mut src_file, &mut tmp_file, src, tmp, token)?;
        (n, false)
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
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(CoreError::Conflict("Transfer cancelled".to_string()));
    }
    // Apply target mode and group ownership on the open temp FD before rename (zero TOCTOU window).
    fapply_file_perms_and_group(&tmp_file, perms, chown_group);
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

#[allow(clippy::too_many_arguments)]
pub(super) fn copy_to_tmp_and_rename(
    src: &Path,
    tmp: &Path,
    dest: &Path,
    sync_file: bool,
    allow_enametoolong_fallback: bool,
    perms: Option<(&str, &str)>,
    chown_group: Option<&str>,
    cancel: Option<&CancellationToken>,
) -> Result<(PathBuf, bool), CoreError> {
    let (_, reflinked) = copy_to_tmp_verified(src, tmp, sync_file, perms, chown_group, cancel)?;
    let actual = rename_with_retry_and_fallback(
        tmp,
        dest,
        allow_enametoolong_fallback,
        "Failed renaming temp",
    )?;
    Ok((actual, reflinked))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn cross_device_copy_and_unlink(
    src: &Path,
    tmp: &Path,
    dest: &Path,
    allow_enametoolong_fallback: bool,
    perms: Option<(&str, &str)>,
    chown_group: Option<&str>,
    noreplace: bool,
    cancel: Option<&CancellationToken>,
) -> Result<PathBuf, CoreError> {
    if noreplace && std::fs::symlink_metadata(dest).is_ok() {
        return Err(CoreError::Conflict(format!(
            "Destination '{}' already exists",
            dest.display()
        )));
    }

    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(CoreError::Conflict("Transfer cancelled".to_string()));
    }

    // Copy & fsync into temp BEFORE staging any backup of `dest` so an existing file stays
    // visible at its real path for the entire duration of a slow cross-device copy and is
    // untouched if the copy fails or the process crashes mid-copy.
    if let Err(err) = copy_to_tmp_verified(src, tmp, true, perms, chown_group, cancel) {
        let _ = std::fs::remove_file(tmp);
        return Err(err);
    }
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        let _ = std::fs::remove_file(tmp);
        return Err(CoreError::Conflict("Transfer cancelled".to_string()));
    }

    let mut existing_backup: Option<PathBuf> = None;
    if !noreplace
        && let Ok(meta) = std::fs::symlink_metadata(dest)
        && !meta.file_type().is_symlink()
        && meta.file_type().is_file()
        && let Some(parent) = dest.parent()
    {
        let bak = parent.join(format!(".marquee-xdev-bak-{}", Uuid::new_v4().simple()));
        if let Err(e) = super::super::os_primitives::rename_noreplace(dest, &bak) {
            let _ = std::fs::remove_file(tmp);
            return Err(CoreError::Internal(anyhow::anyhow!(
                "Failed staging backup of existing destination '{}' before cross-device move: {e}",
                dest.display()
            )));
        }
        existing_backup = Some(bak);
    }

    let rename_res = if noreplace {
        rename_noreplace_with_retry_and_fallback(
            tmp,
            dest,
            allow_enametoolong_fallback,
            "Failed renaming temp",
        )
    } else {
        rename_with_retry_and_fallback(
            tmp,
            dest,
            allow_enametoolong_fallback,
            "Failed renaming temp",
        )
    };
    let actual_dest = match rename_res {
        Ok(p) => p,
        Err(err) => {
            let _ = std::fs::remove_file(tmp);
            if let Some(bak) = existing_backup {
                let _ = rename_noreplace_with_retry(&bak, dest);
            }
            return Err(err);
        }
    };

    if let Err(e) = sync_parent_dir(&actual_dest) {
        let _ = std::fs::remove_file(&actual_dest);
        if let Some(bak) = existing_backup {
            let _ = rename_noreplace_with_retry(&bak, dest);
        }
        return Err(CoreError::Internal(anyhow::anyhow!(
            "Moved file copied to '{}' but failed syncing parent directory before unlinking '{}': {e}",
            actual_dest.display(),
            src.display()
        )));
    }
    if let Err(rm_err) = std::fs::remove_file(src) {
        if rm_err.kind() == std::io::ErrorKind::NotFound {
            // `src` disappeared mid-copy while our fd kept its inode alive: `actual_dest` is now
            // the only surviving copy, so never delete it.
            tracing::warn!(
                src = %src.display(),
                dest = %actual_dest.display(),
                "Cross-device move source disappeared before unlink; keeping copied destination"
            );
        } else {
            let _ = std::fs::remove_file(&actual_dest);
            if let Some(bak) = existing_backup {
                let _ = rename_noreplace_with_retry(&bak, dest);
            }
            return Err(CoreError::Internal(anyhow::anyhow!(
                "Moved file copied to '{}' but failed removing source '{}': {rm_err}",
                actual_dest.display(),
                src.display()
            )));
        }
    }
    if let Some(bak) = existing_backup {
        let _ = std::fs::remove_file(&bak);
    }
    Ok(actual_dest)
}
