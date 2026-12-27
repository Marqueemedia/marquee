//! Media recycle-bin relocation, empty-directory pruning, and TTL-based expiration cleanup.
//!
//! Owns `RecycleBinCleanupSummary`, `move_to_recycle_bin`, `move_to_recycle_bin_as`,
//! `prune_empty_dirs_up_to`, and `cleanup_expired_recycle_bin*`. Does *not* own low-level
//! atomic file transfers (`media_fs::transfer`) or path confinement rules (`media_fs::paths`).
//! Invariants: validates recycle-bin path safety, refuses symlinks, and touches mtime on move.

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
use super::permissions::create_dir_all_with_perms;
use super::transfer::{
    TransferMode, atomic_transfer_file_with_fallback, ensure_regular_non_symlink_file,
};
use crate::error::CoreError;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RecycleBinCleanupSummary {
    pub deleted_files: usize,
    pub freed_bytes: u64,
    pub pruned_dirs: usize,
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
}
