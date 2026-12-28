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
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use walkdir::WalkDir;

use super::os_primitives::open_regular_file_nofollow;
use super::paths::{
    ensure_recycle_bin_disjoint_from_root, ensure_within_root, normalize_rel_path,
    validate_recycle_bin_path, validate_recycle_bin_path_with_data_dir,
};
use super::permissions::create_dir_all_with_perms;
use super::transfer::{atomic_move_noreplace_with_group_fallback, ensure_regular_non_symlink_file};
use crate::error::CoreError;

const MAX_RECYCLE_WALK_DEPTH: usize = 64;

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

fn disambiguated_recycle_dest(
    recycle_bin_path: &Path,
    base_dest: &Path,
) -> Result<PathBuf, CoreError> {
    let ts = Utc::now().format("%Y%m%d%H%M%S").to_string();
    let short = &Uuid::new_v4().simple().to_string()[..8];
    let stem = base_dest
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let ext = base_dest.extension().and_then(|e| e.to_str());
    let renamed = match ext {
        Some(e) if !e.is_empty() => format!("{stem}.{ts}.{short}.{e}"),
        _ => format!("{stem}.{ts}.{short}"),
    };
    let parent_dir = base_dest.parent().unwrap_or(recycle_bin_path);
    ensure_within_root(recycle_bin_path, &parent_dir.join(renamed))
}

fn touch_mtime_nofollow(path: &Path) {
    let now = SystemTime::now();
    #[cfg(unix)]
    {
        use rustix::fs::{Mode, OFlags, open};
        if let Ok(fd) = open(
            path,
            OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        ) {
            let file = std::fs::File::from(fd);
            if file.metadata().is_ok_and(|m| m.file_type().is_file()) {
                let _ = file.set_modified(now);
            }
            return;
        }
    }
    #[cfg(not(unix))]
    {
        if let Ok(meta) = std::fs::symlink_metadata(path)
            && !meta.file_type().is_symlink()
            && meta.file_type().is_file()
            && let Ok(file) = std::fs::OpenOptions::new().write(true).open(path)
            && file.metadata().is_ok_and(|m| m.file_type().is_file())
        {
            let _ = file.set_modified(now);
            return;
        }
    }
    if let Ok(file) = open_regular_file_nofollow(path) {
        let _ = file.set_modified(now);
    }
}

pub fn move_to_recycle_bin_as(
    src_path: &Path,
    logical_path: &Path,
    root_path: &Path,
    recycle_bin_path: &Path,
) -> Result<PathBuf, CoreError> {
    ensure_regular_non_symlink_file(src_path, "recycle source")?;
    validate_recycle_bin_path(recycle_bin_path)?;
    ensure_recycle_bin_disjoint_from_root(recycle_bin_path, root_path, "recycle_bin_path")?;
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

    let base_dest = ensure_within_root(recycle_bin_path, &recycle_bin_path.join(&safe_rel))?;
    let mut candidate = base_dest.clone();
    let mut last_err = None;
    let mut actual_dest = None;
    for attempt in 0..4 {
        if attempt > 0 {
            candidate = disambiguated_recycle_dest(recycle_bin_path, &base_dest)?;
        }
        match atomic_move_noreplace_with_group_fallback(src_path, &candidate, None, None) {
            Ok((_, moved_to)) => {
                actual_dest = Some(moved_to);
                break;
            }
            Err(err @ CoreError::Conflict(_)) => {
                last_err = Some(err);
                continue;
            }
            Err(err) => return Err(err),
        }
    }
    let actual_dest = match actual_dest {
        Some(p) => p,
        None => {
            return Err(last_err.unwrap_or_else(|| {
                CoreError::Conflict(format!(
                    "Failed placing recycled file at '{}'",
                    base_dest.display()
                ))
            }));
        }
    };
    // Touch mtime so recycle-bin expiration counts from deletion time even on read-only files.
    touch_mtime_nofollow(&actual_dest);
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
    cleanup_expired_recycle_bin_with_cancel(recycle_bin_path, cleanup_days, data_dir, None)
}

pub fn cleanup_expired_recycle_bin_with_cancel(
    recycle_bin_path: &Path,
    cleanup_days: u32,
    data_dir: Option<&Path>,
    cancel: Option<&CancellationToken>,
) -> Result<RecycleBinCleanupSummary, CoreError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(CoreError::BadRequest(
            "Recycle bin cleanup cancelled".to_string(),
        ));
    }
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
        .max_depth(MAX_RECYCLE_WALK_DEPTH)
        .follow_links(false)
        .contents_first(true)
        .into_iter()
        .filter_map(Result::ok)
    {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(CoreError::BadRequest(
                "Recycle bin cleanup cancelled".to_string(),
            ));
        }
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

    #[test]
    fn move_to_recycle_bin_disambiguates_existing_and_rejects_overlap() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("lib");
        let bin = tmp.path().join("recycle");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&bin).unwrap();

        let f1 = root.join("movie.mkv");
        std::fs::write(&f1, b"first").unwrap();
        let r1 = move_to_recycle_bin(&f1, &root, &bin).unwrap();

        let f2 = root.join("movie.mkv");
        std::fs::write(&f2, b"second").unwrap();
        let r2 = move_to_recycle_bin(&f2, &root, &bin).unwrap();

        assert_ne!(r1, r2);
        assert_eq!(std::fs::read(&r1).unwrap(), b"first");
        assert_eq!(std::fs::read(&r2).unwrap(), b"second");

        // Recycle bin overlapping library root must be rejected.
        let f3 = root.join("nested.mkv");
        std::fs::write(&f3, b"third").unwrap();
        assert!(move_to_recycle_bin(&f3, &root, &root).is_err());
        assert!(f3.exists());
    }

    #[test]
    fn cleanup_expired_recycle_bin_with_cancel_stops_immediately() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("recycle");
        std::fs::create_dir_all(&bin).unwrap();
        let old_file = bin.join("expired.mkv");
        std::fs::write(&old_file, b"expired").unwrap();
        let old_time = SystemTime::now() - Duration::from_secs(30 * 86_400);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&old_file)
            .unwrap()
            .set_modified(old_time)
            .unwrap();

        let token = CancellationToken::new();
        token.cancel();
        let err =
            cleanup_expired_recycle_bin_with_cancel(&bin, 7, None, Some(&token)).unwrap_err();
        assert!(err.to_string().to_lowercase().contains("cancel"));
        assert!(old_file.exists());
    }
}
