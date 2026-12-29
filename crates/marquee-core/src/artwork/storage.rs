//! Atomic, root-confined disk storage for cached JPEG/PNG artwork under `<data_dir>/media_cover/`.
//!
//! Owns deterministic path resolution (`media/{id}/...`, `media/{id}/seasons/{n}/...`,
//! `collections/{id}/...`), atomic `.tmp-{uuid}` write + `sync_all` + `rename`, symlink-safe
//! bounded reads (`open_regular_file_nofollow`), owner directory removal, cache clearing, and
//! TOCTOU-safe orphan pruning.
//! Does *not* own DB rows (`artwork::sync`) or HTTP fetching (`marquee-integrations::artwork`).
//! Invariant: every disk read/write/delete is confined inside `media_cover_dir` via `ensure_within_root`.

use std::collections::HashSet;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use marquee_domain::{ArtworkKind, ArtworkVariant};
use marquee_integrations::{MAX_ARTWORK_DOWNLOAD_BYTES, ProcessedArtworkVariant};
use uuid::Uuid;

use crate::error::CoreError;
use crate::media_fs::{ensure_within_root, open_regular_file_nofollow, sync_parent_dir};

pub(super) const MEDIA_COVER_SUBDIR: &str = "media_cover";
const MEDIA_DIR: &str = "media";
const COLLECTIONS_DIR: &str = "collections";
const SEASONS_DIR: &str = "seasons";

/// Builds the expected relative path inside `media_cover_dir` for a media item cover variant.
pub(super) fn media_variant_rel(
    media_item_id: i64,
    kind: ArtworkKind,
    variant: ArtworkVariant,
) -> PathBuf {
    PathBuf::from(MEDIA_DIR)
        .join(media_item_id.to_string())
        .join(ArtworkVariant::disk_filename(kind, variant))
}

/// Builds the expected relative path inside `media_cover_dir` for a season poster variant.
pub(super) fn season_variant_rel(
    media_item_id: i64,
    season_number: i32,
    variant: ArtworkVariant,
) -> PathBuf {
    PathBuf::from(MEDIA_DIR)
        .join(media_item_id.to_string())
        .join(SEASONS_DIR)
        .join(season_number.to_string())
        .join(ArtworkVariant::disk_filename(ArtworkKind::Poster, variant))
}

/// Builds the expected relative path inside `media_cover_dir` for a collection cover variant.
pub(super) fn collection_variant_rel(
    collection_id: i64,
    kind: ArtworkKind,
    variant: ArtworkVariant,
) -> PathBuf {
    PathBuf::from(COLLECTIONS_DIR)
        .join(collection_id.to_string())
        .join(ArtworkVariant::disk_filename(kind, variant))
}

fn check_root_not_symlink(root: &Path) -> Result<(), CoreError> {
    if let Ok(meta) = std::fs::symlink_metadata(root)
        && meta.file_type().is_symlink()
    {
        return Err(CoreError::Forbidden(
            "media_cover directory must not be a symlink".to_string(),
        ));
    }
    Ok(())
}

/// Confines `root.join(rel)` without creating any directories (strictly read-only).
fn resolve_confined_existing(root: &Path, rel: &Path) -> Result<PathBuf, CoreError> {
    check_root_not_symlink(root)?;
    if !root.exists() {
        return Err(CoreError::NotFound(
            "media_cover directory does not exist".to_string(),
        ));
    }
    ensure_within_root(root, &root.join(rel))
}

/// Ensures `root` exists (without following a symlink leaf) and confines `root.join(rel)`.
fn resolve_confined_for_write(root: &Path, rel: &Path) -> Result<PathBuf, CoreError> {
    check_root_not_symlink(root)?;
    if !root.exists() {
        std::fs::create_dir_all(root).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!("Failed creating media_cover dir: {e}"))
        })?;
    }
    ensure_within_root(root, &root.join(rel))
}

/// Atomically writes all encoded variants for an owner slot into `media_cover_dir`.
pub(super) fn write_variants_atomic(
    root: &Path,
    owner_rel_dir: &Path,
    kind: ArtworkKind,
    variants: &[ProcessedArtworkVariant],
) -> Result<(), CoreError> {
    let dir = resolve_confined_for_write(root, owner_rel_dir)?;
    std::fs::create_dir_all(&dir).map_err(|e| {
        CoreError::Internal(anyhow::anyhow!(
            "Failed creating artwork directory '{}': {e}",
            dir.display()
        ))
    })?;
    let dir_canon = ensure_within_root(root, &dir)?;

    // Stage all temp files and validate all destinations before renaming so a mid-loop error
    // never leaves half-updated variants on disk.
    let mut staged: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(variants.len());
    let stage_res = (|| -> Result<(), CoreError> {
        for item in variants {
            let filename = ArtworkVariant::disk_filename(kind, item.variant);
            let dest = ensure_within_root(root, &dir_canon.join(filename))?;
            let tmp_name = format!(".tmp-{}-{filename}", Uuid::new_v4().simple());
            let tmp_path = dir_canon.join(tmp_name);
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp_path)
                .map_err(|e| {
                    CoreError::Internal(anyhow::anyhow!(
                        "Failed creating temp artwork file '{}': {e}",
                        tmp_path.display()
                    ))
                })?;
            if let Err(err) = file.write_all(&item.bytes).and_then(|()| file.sync_all()) {
                drop(file);
                let _ = std::fs::remove_file(&tmp_path);
                return Err(CoreError::Internal(anyhow::anyhow!(
                    "Failed writing temp artwork file '{}': {err}",
                    tmp_path.display()
                )));
            }
            drop(file);
            staged.push((tmp_path, dest));
        }
        Ok(())
    })();
    if let Err(err) = stage_res {
        for (tmp_path, _) in staged {
            let _ = std::fs::remove_file(tmp_path);
        }
        return Err(err);
    }

    let mut last_dest: Option<PathBuf> = None;
    let mut iter = staged.into_iter();
    while let Some((tmp_path, dest)) = iter.next() {
        if let Err(err) = std::fs::rename(&tmp_path, &dest) {
            let _ = std::fs::remove_file(&tmp_path);
            for (rem_tmp, _) in iter {
                let _ = std::fs::remove_file(rem_tmp);
            }
            return Err(CoreError::Internal(anyhow::anyhow!(
                "Failed renaming temp artwork file to '{}': {err}",
                dest.display()
            )));
        }
        last_dest = Some(dest);
    }
    // Pass a file path inside `dir_canon` so `sync_parent_dir` fsyncs `dir_canon` itself
    // rather than its grandparent (`media_cover/media` or `media_cover/collections`).
    if let Some(ref dest) = last_dest {
        let _ = sync_parent_dir(dest);
    }
    Ok(())
}

/// Reads an existing cached artwork file without following symlinks, capped at
/// `MAX_ARTWORK_DOWNLOAD_BYTES`. Returns `Ok(None)` if missing.
pub(super) fn read_variant_bytes(root: &Path, rel: &Path) -> Result<Option<Vec<u8>>, CoreError> {
    let path = match resolve_confined_existing(root, rel) {
        Ok(p) => p,
        Err(_) => return Ok(None),
    };
    let file = match open_regular_file_nofollow(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "failed opening cached artwork file");
            return Ok(None);
        }
    };
    let mut buf = Vec::new();
    let max_bytes = MAX_ARTWORK_DOWNLOAD_BYTES as u64;
    file.take(max_bytes + 1).read_to_end(&mut buf).map_err(|e| {
        CoreError::Internal(anyhow::anyhow!(
            "Failed reading cached artwork '{}': {e}",
            path.display()
        ))
    })?;
    if buf.len() as u64 > max_bytes {
        tracing::warn!(path = %path.display(), "cached artwork file exceeded max byte limit");
        return Ok(None);
    }
    Ok(Some(buf))
}

/// Checks whether a cached variant file currently exists as a regular file on disk.
pub(super) fn variant_exists(root: &Path, rel: &Path) -> bool {
    let Ok(path) = resolve_confined_existing(root, rel) else {
        return false;
    };
    std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_file())
}

/// Removes all variant files for a specific `(owner_rel_dir, kind)` slot and best-effort prunes
/// the owner directory if it is now an empty `seasons/{n}` directory.
pub(super) fn remove_kind_variants(root: &Path, owner_rel_dir: &Path, kind: ArtworkKind) {
    let Ok(dir) = resolve_confined_existing(root, owner_rel_dir) else {
        return;
    };
    for &variant in ArtworkVariant::variants_for_kind(kind) {
        let filename = ArtworkVariant::disk_filename(kind, variant);
        if let Ok(path) = ensure_within_root(root, &dir.join(filename)) {
            let _ = std::fs::remove_file(path);
        }
    }
    if owner_rel_dir
        .parent()
        .and_then(|p| p.file_name())
        .is_some_and(|n| n == SEASONS_DIR)
    {
        let _ = std::fs::remove_dir(&dir);
    }
}

/// Removes a media item's cached artwork directory (best-effort, root-confined).
pub(super) fn remove_media_dir_sync(root: &Path, media_item_id: i64) {
    remove_owner_dir_sync(
        root,
        &PathBuf::from(MEDIA_DIR).join(media_item_id.to_string()),
    );
}

/// Removes a collection's cached artwork directory (best-effort, root-confined).
pub(super) fn remove_collection_dir_sync(root: &Path, collection_id: i64) {
    remove_owner_dir_sync(
        root,
        &PathBuf::from(COLLECTIONS_DIR).join(collection_id.to_string()),
    );
}

fn remove_owner_dir_sync(root: &Path, rel_dir: &Path) {
    let Ok(dir) = resolve_confined_existing(root, rel_dir) else {
        return;
    };
    if let Ok(meta) = std::fs::symlink_metadata(&dir)
        && meta.file_type().is_dir()
    {
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Removes all cached artwork directories under `media_cover_dir` (keeps the root dir intact).
/// Atomically renames each bucket before `remove_dir_all` so concurrent background worker writes
/// cannot trigger `ENOTEMPTY` races mid-deletion.
pub(super) fn clear_all_cache_files(root: &Path) -> Result<(), CoreError> {
    check_root_not_symlink(root)?;
    if !root.exists() {
        return Ok(());
    }
    for subdir in [MEDIA_DIR, COLLECTIONS_DIR] {
        let path = root.join(subdir);
        if let Ok(meta) = std::fs::symlink_metadata(&path)
            && meta.file_type().is_dir()
        {
            let staging = root.join(format!(".clearing-{subdir}-{}", Uuid::new_v4().simple()));
            match std::fs::rename(&path, &staging) {
                Ok(()) => match std::fs::remove_dir_all(&staging) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => {
                        return Err(CoreError::Internal(anyhow::anyhow!(
                            "Failed clearing artwork directory '{}': {e}",
                            staging.display()
                        )));
                    }
                },
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(CoreError::Internal(anyhow::anyhow!(
                        "Failed staging artwork directory '{}' for removal: {e}",
                        path.display()
                    )));
                }
            }
        }
    }
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name
                .to_str()
                .is_some_and(|s| s.starts_with(".clearing-"))
                && entry.file_type().is_ok_and(|t| t.is_dir())
            {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
    Ok(())
}

/// Deletes orphaned numeric directories under `media_cover/{media,collections}/` whose IDs are no
/// longer present in `existing_media_ids` / `existing_collection_ids`.
/// Guards against TOCTOU races with concurrent inserts by skipping directories with IDs greater than
/// the snapshot maximum or modified at/after `snapshot_started_at`.
pub(super) fn prune_orphan_dirs(
    root: &Path,
    existing_media_ids: &HashSet<i64>,
    existing_collection_ids: &HashSet<i64>,
    snapshot_started_at: SystemTime,
) -> u64 {
    if !root.exists() || check_root_not_symlink(root).is_err() {
        return 0;
    }
    let max_media_id = existing_media_ids.iter().copied().max().unwrap_or(0);
    let max_collection_id = existing_collection_ids.iter().copied().max().unwrap_or(0);
    let mut pruned = 0u64;
    pruned += prune_bucket_dir(
        &root.join(MEDIA_DIR),
        existing_media_ids,
        max_media_id,
        snapshot_started_at,
    );
    pruned += prune_bucket_dir(
        &root.join(COLLECTIONS_DIR),
        existing_collection_ids,
        max_collection_id,
        snapshot_started_at,
    );
    pruned
}

fn prune_bucket_dir(
    bucket: &Path,
    valid_ids: &HashSet<i64>,
    max_snapshot_id: i64,
    snapshot_started_at: SystemTime,
) -> u64 {
    let Ok(bucket_meta) = std::fs::symlink_metadata(bucket) else {
        return 0;
    };
    if !bucket_meta.file_type().is_dir() || bucket_meta.file_type().is_symlink() {
        return 0;
    }
    let Ok(entries) = std::fs::read_dir(bucket) else {
        return 0;
    };
    let mut pruned = 0u64;
    for entry in entries.flatten() {
        let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
            continue;
        };
        let ft = meta.file_type();
        if !ft.is_dir() || ft.is_symlink() {
            continue;
        }
        if meta
            .modified()
            .is_ok_and(|modified| modified >= snapshot_started_at)
        {
            continue;
        }
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if let Ok(id) = name_str.parse::<i64>()
            && id <= max_snapshot_id
            && !valid_ids.contains(&id)
            && std::fs::remove_dir_all(entry.path()).is_ok()
        {
            pruned += 1;
        }
    }
    pruned
}

pub(super) fn owner_rel_dir_for_media(media_item_id: i64) -> PathBuf {
    PathBuf::from(MEDIA_DIR).join(media_item_id.to_string())
}

pub(super) fn owner_rel_dir_for_season(media_item_id: i64, season_number: i32) -> PathBuf {
    PathBuf::from(MEDIA_DIR)
        .join(media_item_id.to_string())
        .join(SEASONS_DIR)
        .join(season_number.to_string())
}

pub(super) fn owner_rel_dir_for_collection(collection_id: i64) -> PathBuf {
    PathBuf::from(COLLECTIONS_DIR).join(collection_id.to_string())
}
