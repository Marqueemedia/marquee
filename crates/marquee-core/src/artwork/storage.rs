//! Atomic, root-confined disk storage for cached JPEG artwork under `<data_dir>/media_cover/`.
//!
//! Owns deterministic path resolution (`media/{id}/...`, `media/{id}/seasons/{n}/...`,
//! `collections/{id}/...`), atomic `.tmp-{uuid}` write + `sync_all` + `rename`, symlink-safe
//! reads (`open_regular_file_nofollow`), owner directory removal, cache clearing, and orphan pruning.
//! Does *not* own DB rows (`artwork::sync`) or HTTP fetching (`marquee-integrations::artwork`).
//! Invariant: every disk read/write/delete is confined inside `media_cover_dir` via `ensure_within_root`.

use std::collections::HashSet;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use marquee_domain::{ArtworkKind, ArtworkVariant};
use marquee_integrations::ProcessedArtworkVariant;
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

/// Ensures `root` exists (without following a symlink leaf) and confines `root.join(rel)`.
fn resolve_confined(root: &Path, rel: &Path) -> Result<PathBuf, CoreError> {
    if let Ok(meta) = std::fs::symlink_metadata(root)
        && meta.file_type().is_symlink()
    {
        return Err(CoreError::Forbidden(
            "media_cover directory must not be a symlink".to_string(),
        ));
    }
    let joined = root.join(rel);
    if !root.exists() {
        std::fs::create_dir_all(root).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!("Failed creating media_cover dir: {e}"))
        })?;
    }
    ensure_within_root(root, &joined)
}

/// Atomically writes all encoded variants for an owner slot into `media_cover_dir`.
pub(super) fn write_variants_atomic(
    root: &Path,
    owner_rel_dir: &Path,
    kind: ArtworkKind,
    variants: &[ProcessedArtworkVariant],
) -> Result<(), CoreError> {
    let dir = resolve_confined(root, owner_rel_dir)?;
    std::fs::create_dir_all(&dir).map_err(|e| {
        CoreError::Internal(anyhow::anyhow!(
            "Failed creating artwork directory '{}': {e}",
            dir.display()
        ))
    })?;
    let dir_canon = ensure_within_root(root, &dir)?;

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
        if let Err(err) = std::fs::rename(&tmp_path, &dest) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(CoreError::Internal(anyhow::anyhow!(
                "Failed renaming temp artwork file to '{}': {err}",
                dest.display()
            )));
        }
    }
    let _ = sync_parent_dir(&dir_canon);
    Ok(())
}

/// Reads an existing cached artwork file without following symlinks. Returns `Ok(None)` if missing.
pub(super) fn read_variant_bytes(root: &Path, rel: &Path) -> Result<Option<Vec<u8>>, CoreError> {
    if !root.exists() {
        return Ok(None);
    }
    let path = match resolve_confined(root, rel) {
        Ok(p) => p,
        Err(_) => return Ok(None),
    };
    let mut file = match open_regular_file_nofollow(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "failed opening cached artwork file");
            return Ok(None);
        }
    };
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).map_err(|e| {
        CoreError::Internal(anyhow::anyhow!(
            "Failed reading cached artwork '{}': {e}",
            path.display()
        ))
    })?;
    Ok(Some(buf))
}

/// Checks whether a cached variant file currently exists as a regular file on disk.
pub(super) fn variant_exists(root: &Path, rel: &Path) -> bool {
    if !root.exists() {
        return false;
    }
    let Ok(path) = resolve_confined(root, rel) else {
        return false;
    };
    std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_file())
}

/// Removes all variant files for a specific `(owner_rel_dir, kind)` slot (best-effort).
pub(super) fn remove_kind_variants(root: &Path, owner_rel_dir: &Path, kind: ArtworkKind) {
    if !root.exists() {
        return;
    }
    let Ok(dir) = resolve_confined(root, owner_rel_dir) else {
        return;
    };
    for &variant in ArtworkVariant::variants_for_kind(kind) {
        let filename = ArtworkVariant::disk_filename(kind, variant);
        if let Ok(path) = ensure_within_root(root, &dir.join(filename)) {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Removes a media item's cached artwork directory (best-effort, root-confined).
pub(super) fn remove_media_dir_sync(root: &Path, media_item_id: i64) {
    remove_owner_dir_sync(root, &PathBuf::from(MEDIA_DIR).join(media_item_id.to_string()));
}

/// Removes a collection's cached artwork directory (best-effort, root-confined).
pub(super) fn remove_collection_dir_sync(root: &Path, collection_id: i64) {
    remove_owner_dir_sync(
        root,
        &PathBuf::from(COLLECTIONS_DIR).join(collection_id.to_string()),
    );
}

fn remove_owner_dir_sync(root: &Path, rel_dir: &Path) {
    if !root.exists() {
        return;
    }
    let Ok(dir) = resolve_confined(root, rel_dir) else {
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
    if !root.exists() {
        return Ok(());
    }
    if let Ok(meta) = std::fs::symlink_metadata(root)
        && meta.file_type().is_symlink()
    {
        return Err(CoreError::Forbidden(
            "media_cover directory must not be a symlink".to_string(),
        ));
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
    // Best-effort sweep of any leftover `.clearing-*` directories from an interrupted prior clear.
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
pub(super) fn prune_orphan_dirs(
    root: &Path,
    existing_media_ids: &HashSet<i64>,
    existing_collection_ids: &HashSet<i64>,
) -> u64 {
    if !root.exists() {
        return 0;
    }
    let mut pruned = 0u64;
    pruned += prune_bucket_dir(&root.join(MEDIA_DIR), existing_media_ids);
    pruned += prune_bucket_dir(&root.join(COLLECTIONS_DIR), existing_collection_ids);
    pruned
}

fn prune_bucket_dir(bucket: &Path, valid_ids: &HashSet<i64>) -> u64 {
    let Ok(entries) = std::fs::read_dir(bucket) else {
        return 0;
    };
    let mut pruned = 0u64;
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_dir() || ft.is_symlink() {
            continue;
        }
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if let Ok(id) = name_str.parse::<i64>()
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
