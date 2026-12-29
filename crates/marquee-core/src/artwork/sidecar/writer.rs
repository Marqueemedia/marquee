//! Pure synchronous, root-confined sidecar artwork writer for media folders.
//!
//! Owns `OwnedSidecarPerms`, `SidecarItem`, `SidecarSlot`, `SidecarWriteOutcome`,
//! `resolve_sidecar_target`, `write_sidecar_artwork_atomic`, and `export_items_into_target`.
//! Does *not* own DB queries (`artwork::sidecar::mod`) or upstream HTTP fetching.
//! Invariants: uses `rename_noreplace_with_retry` when `overwrite == false` to eliminate TOCTOU
//! clobbers; rejects symlinks and bare library-root writes; resolves chown GID once per batch;
//! guards standalone movie filename stems against `ENAMETOOLONG`.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use marquee_domain::naming::MediaManagementConfig;
use marquee_domain::{ArtworkKind, sidecar_artwork_filename, sidecar_season_poster_filename};
use uuid::Uuid;

use crate::error::CoreError;
use crate::media_fs::{
    ensure_within_root, is_forbidden_system_path, open_regular_file_nofollow, parse_safe_unix_mode,
    rename_noreplace_with_retry, rename_with_retry, resolve_target_base_dir, resolve_target_dir,
    resolve_unix_gid, sync_parent_dir,
};

use super::super::storage;
use super::SidecarExportSummary;

const MAX_FILENAME_BYTES: usize = 255;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::artwork) enum SidecarWriteOutcome {
    Written,
    SkippedExisting,
    Unchanged,
    SourceMissing,
}

/// Pre-resolved Unix permission bits and group ID so bulk exports never re-parse `/etc/group`
/// per file.
#[derive(Clone)]
pub(in crate::artwork) struct OwnedSidecarPerms {
    file_mode: Option<u32>,
    chown_gid: Option<u32>,
    pub(super) overwrite: bool,
}

impl OwnedSidecarPerms {
    pub(in crate::artwork) fn from_config(cfg: &MediaManagementConfig) -> Self {
        let file_mode = if cfg.set_permissions {
            parse_safe_unix_mode(&cfg.chmod_file)
        } else {
            None
        };
        let chown_gid = cfg
            .chown_group
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(resolve_unix_gid);
        Self {
            file_mode,
            chown_gid,
            overwrite: cfg.metadata_artwork_overwrite,
        }
    }
}

#[derive(Clone)]
pub(in crate::artwork) struct SidecarItem {
    pub(in crate::artwork) cache_rel: PathBuf,
    pub(in crate::artwork) slot: SidecarSlot,
}

#[derive(Clone, Copy)]
pub(in crate::artwork) enum SidecarSlot {
    Media(ArtworkKind),
    Season(i32),
}

fn clamp_stem_for_suffix(stem: &str, max_stem_bytes: usize) -> String {
    if stem.len() <= max_stem_bytes {
        return stem.to_string();
    }
    let mut end = max_stem_bytes;
    while end > 0 && !stem.is_char_boundary(end) {
        end -= 1;
    }
    stem[..end].trim_end().to_string()
}

fn validate_sidecar_root(root_path: &Path) -> Result<(), CoreError> {
    if is_forbidden_system_path(root_path) {
        return Err(CoreError::validation(
            format!(
                "Refusing to write artwork sidecars under forbidden system path '{}'",
                root_path.display()
            ),
            Some("artwork_path"),
        ));
    }
    let meta = std::fs::symlink_metadata(root_path).map_err(|e| {
        CoreError::validation(
            format!(
                "Artwork sidecar root folder '{}' is inaccessible: {e}",
                root_path.display()
            ),
            Some("artwork_path"),
        )
    })?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(CoreError::validation(
            format!(
                "Refusing to write artwork sidecars into symlink or non-directory root '{}'",
                root_path.display()
            ),
            Some("artwork_path"),
        ));
    }
    Ok(())
}

fn apply_resolved_perms(file: &std::fs::File, opts: &OwnedSidecarPerms) {
    #[cfg(unix)]
    {
        if let Some(mode) = opts.file_mode {
            use std::os::unix::fs::PermissionsExt;
            let _ = file.set_permissions(std::fs::Permissions::from_mode(mode));
        }
        if let Some(gid) = opts.chown_gid {
            let _ = rustix::fs::fchown(file, None, Some(rustix::fs::Gid::from_raw(gid)));
        }
    }
    #[cfg(not(unix))]
    let _ = (file, opts);
}

/// Atomically copies one locally cached `media_cover/` variant into an existing media folder
/// destination, enforcing root confinement, symlink rejection, idempotency, and Unix permissions.
pub(in crate::artwork) fn write_sidecar_artwork_atomic(
    media_cover_dir: &Path,
    cache_rel: &Path,
    root_path: &Path,
    dest_path: &Path,
    opts: &OwnedSidecarPerms,
) -> Result<SidecarWriteOutcome, CoreError> {
    validate_sidecar_root(root_path)?;
    let Some(bytes) = storage::read_variant_bytes(media_cover_dir, cache_rel)? else {
        return Ok(SidecarWriteOutcome::SourceMissing);
    };

    let safe_dest = ensure_within_root(root_path, dest_path)?;
    let Some(parent) = safe_dest.parent() else {
        return Err(CoreError::Internal(anyhow::anyhow!(
            "Artwork sidecar destination '{}' has no parent directory",
            safe_dest.display()
        )));
    };
    let parent_meta = match std::fs::symlink_metadata(parent) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SidecarWriteOutcome::SkippedExisting);
        }
        Err(e) => {
            return Err(CoreError::Internal(anyhow::anyhow!(
                "Failed inspecting artwork sidecar parent '{}': {e}",
                parent.display()
            )));
        }
    };
    if !parent_meta.file_type().is_dir() || parent_meta.file_type().is_symlink() {
        return Err(CoreError::validation(
            format!(
                "Refusing to write artwork sidecar into non-directory or symlink '{}'",
                parent.display()
            ),
            Some("artwork_path"),
        ));
    }

    if let Ok(existing_meta) = std::fs::symlink_metadata(&safe_dest) {
        if existing_meta.file_type().is_symlink() {
            return Err(CoreError::validation(
                format!(
                    "Refusing to overwrite symlink artwork sidecar '{}'",
                    safe_dest.display()
                ),
                Some("artwork_path"),
            ));
        }
        if !existing_meta.file_type().is_file() {
            return Err(CoreError::validation(
                format!(
                    "Refusing to overwrite non-regular artwork sidecar '{}'",
                    safe_dest.display()
                ),
                Some("artwork_path"),
            ));
        }
        if !opts.overwrite {
            return Ok(SidecarWriteOutcome::SkippedExisting);
        }
        if existing_meta.len() == bytes.len() as u64
            && let Ok(existing_file) = open_regular_file_nofollow(&safe_dest)
        {
            let mut existing_bytes = Vec::with_capacity(bytes.len());
            let max_read = (bytes.len() as u64).saturating_add(1);
            if existing_file
                .take(max_read)
                .read_to_end(&mut existing_bytes)
                .is_ok()
                && existing_bytes == bytes
            {
                return Ok(SidecarWriteOutcome::Unchanged);
            }
        }
    }

    let tmp = parent.join(format!(".marquee-art-{}", Uuid::new_v4().simple()));
    let write_res = (|| -> std::io::Result<SidecarWriteOutcome> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(&bytes)?;
        apply_resolved_perms(&f, opts);
        f.sync_all()?;
        drop(f);

        let rename_res = if opts.overwrite {
            rename_with_retry(&tmp, &safe_dest)
        } else {
            rename_noreplace_with_retry(&tmp, &safe_dest)
        };
        match rename_res {
            Ok(()) => {
                let _ = sync_parent_dir(&safe_dest);
                Ok(SidecarWriteOutcome::Written)
            }
            Err(e) if !opts.overwrite && e.kind() == std::io::ErrorKind::AlreadyExists => {
                let _ = std::fs::remove_file(&tmp);
                Ok(SidecarWriteOutcome::SkippedExisting)
            }
            Err(e) => Err(e),
        }
    })();
    match write_res {
        Ok(outcome) => Ok(outcome),
        Err(err) => {
            let _ = std::fs::remove_file(&tmp);
            Err(CoreError::Internal(anyhow::anyhow!(
                "Failed writing artwork sidecar '{}': {err}",
                safe_dest.display()
            )))
        }
    }
}

/// Resolves `(target_dir, optional_standalone_stem)` for an existing media target folder.
/// Returns `None` when `folder_path` is empty, does not exist on disk yet, points at a symlink,
/// or resolves to the top-level library `root_path` itself (for non-standalone targets).
fn resolve_sidecar_target(
    root_path: &Path,
    folder_path: &str,
    dest_abs_hint: Option<&Path>,
) -> Option<(PathBuf, Option<String>)> {
    if let Err(err) = validate_sidecar_root(root_path) {
        tracing::warn!(
            root = %root_path.display(),
            error = %err,
            "Skipping artwork sidecar export for invalid root"
        );
        return None;
    }
    let trimmed = folder_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (base_dir, is_standalone) = resolve_target_base_dir(root_path, trimmed).ok()?;
    let base_meta = std::fs::symlink_metadata(&base_dir).ok()?;
    if !base_meta.file_type().is_dir() || base_meta.file_type().is_symlink() {
        return None;
    }

    if is_standalone {
        let raw_stem = dest_abs_hint
            .and_then(|p| p.file_stem())
            .map(std::ffi::OsStr::to_os_string)
            .or_else(|| {
                resolve_target_dir(root_path, trimmed)
                    .ok()
                    .and_then(|p| p.file_stem().map(std::ffi::OsStr::to_os_string))
            })?;
        let stem = raw_stem.to_str()?.trim();
        if stem.is_empty() {
            return None;
        }
        Some((base_dir, Some(stem.to_string())))
    } else {
        let root_canon = std::fs::canonicalize(root_path).ok()?;
        let base_canon = std::fs::canonicalize(&base_dir).ok()?;
        if base_canon == root_canon {
            return None;
        }
        Some((base_dir, None))
    }
}

pub(in crate::artwork) fn export_items_into_target(
    media_cover_dir: &Path,
    root_path: &Path,
    folder_path: &str,
    dest_abs_hint: Option<&Path>,
    exports: &[SidecarItem],
    opts: &OwnedSidecarPerms,
) -> SidecarExportSummary {
    let mut summary = SidecarExportSummary::default();
    let Some((base_dir, standalone_stem)) =
        resolve_sidecar_target(root_path, folder_path, dest_abs_hint)
    else {
        return summary;
    };

    for item in exports {
        let filename = match item.slot {
            SidecarSlot::Media(kind) => {
                if let Some(stem) = standalone_stem.as_deref() {
                    // Include `+ 1` for the `-` separator in `<stem>-poster.jpg` so total filename
                    // length never exceeds NAME_MAX (255 bytes).
                    let suffix_len = sidecar_artwork_filename(kind, None).len() + 1;
                    let max_stem = MAX_FILENAME_BYTES.saturating_sub(suffix_len);
                    let clamped = clamp_stem_for_suffix(stem, max_stem);
                    if clamped.is_empty() {
                        continue;
                    }
                    sidecar_artwork_filename(kind, Some(&clamped))
                } else {
                    sidecar_artwork_filename(kind, None)
                }
            }
            SidecarSlot::Season(season_number) => {
                if standalone_stem.is_some() {
                    continue;
                }
                let Some(name) = sidecar_season_poster_filename(season_number) else {
                    continue;
                };
                name
            }
        };
        let dest = base_dir.join(&filename);
        match write_sidecar_artwork_atomic(
            media_cover_dir,
            &item.cache_rel,
            root_path,
            &dest,
            opts,
        ) {
            Ok(SidecarWriteOutcome::Written) => summary.written += 1,
            Ok(SidecarWriteOutcome::SkippedExisting | SidecarWriteOutcome::Unchanged) => {
                summary.skipped += 1;
            }
            Ok(SidecarWriteOutcome::SourceMissing) => {}
            Err(err) => {
                summary.failed += 1;
                tracing::warn!(
                    artwork_path = %dest.display(),
                    error = %err,
                    "Failed writing sidecar artwork file"
                );
            }
        }
    }
    summary
}
