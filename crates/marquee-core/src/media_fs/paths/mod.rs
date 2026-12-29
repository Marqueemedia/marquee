//! Root-confined path checks, target base-dir resolution, and disk-space probing.
//!
//! Owns `ensure_within_root`, `normalize_rel_path`, `resolve_target_dir*`, `resolve_target_base_dir*`,
//! `probe_disk_usage`, `check_minimum_free_space`, `canonicalize_best_effort`, and `is_within_recycle_bin`,
//! re-exporting `validation`, `disjoint`, and `filters`. Does *not* transfer files (`media_fs::transfer`).
//! Invariants: rejects relative/traversal paths and symlinks inside roots; `canonicalize_best_effort` never pops past dangling symlinks.

mod disjoint;
mod filters;
mod validation;

pub use disjoint::is_same_or_ancestor_path;
pub use filters::{
    is_ignored_dir_name, is_ignored_extra_subdir_name, is_ignored_system_dir_name,
    is_ignored_video_extra_filename, is_probable_sample_filename,
};
pub use validation::{
    ensure_recycle_bin_disjoint_from_root, ensure_recycle_bin_disjoint_from_root_async,
    is_forbidden_system_path, is_forbidden_system_path_async, is_within_data_dir,
    lexical_normalize_abs, overlaps_data_dir, reject_ancestor_symlinks,
    reject_ancestor_symlinks_for_field, validate_non_root_non_system_path,
    validate_recycle_bin_path, validate_recycle_bin_path_async,
    validate_recycle_bin_path_async_with_data_dir, validate_recycle_bin_path_with_data_dir,
};

use std::collections::VecDeque;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use crate::error::CoreError;

pub fn normalize_rel_path(rel: &Path) -> Result<String, CoreError> {
    let mut parts: Vec<String> = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(s) => {
                let s = s.to_str().ok_or_else(|| {
                    CoreError::validation("Path contains invalid UTF-8", Some("relative_path"))
                })?;
                if s.chars().any(char::is_control) {
                    return Err(CoreError::validation(
                        "Path contains control characters or NUL bytes",
                        Some("relative_path"),
                    ));
                }
                parts.push(s.to_string());
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(CoreError::validation(
                    "Relative path cannot be absolute or contain '..'",
                    Some("relative_path"),
                ));
            }
        }
    }
    if parts.is_empty() {
        return Err(CoreError::validation(
            "Relative path cannot be empty",
            Some("relative_path"),
        ));
    }
    Ok(parts.join("/"))
}

pub fn ensure_within_root(root: &Path, candidate: &Path) -> Result<PathBuf, CoreError> {
    let root_canon = std::fs::canonicalize(root).map_err(|e| {
        CoreError::validation(
            format!("Root folder '{}' is not accessible: {e}", root.display()),
            Some("root_folder"),
        )
    })?;
    if !root_canon.is_dir() {
        return Err(CoreError::validation(
            format!("Root folder '{}' is not a directory", root.display()),
            Some("root_folder"),
        ));
    }

    let raw_str = candidate.to_string_lossy();
    if raw_str.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "Path contains control characters or NUL bytes",
            Some("path"),
        ));
    }
    if !candidate.is_absolute() {
        return Err(CoreError::validation(
            format!(
                "Path '{}' must be an absolute path inside root '{}'",
                candidate.display(),
                root_canon.display()
            ),
            Some("path"),
        ));
    }
    for comp in candidate.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(CoreError::validation(
                "Path cannot contain '..' traversal segments",
                Some("path"),
            ));
        }
    }

    // Fast path when `candidate` is directly rooted under `root` or `root_canon`:
    // inspect every component below `root_canon` using `symlink_metadata` so neither
    // existing in-root symlinks nor dangling symlinks can pass.
    if let Ok(rel) = candidate
        .strip_prefix(root)
        .or_else(|_| candidate.strip_prefix(&root_canon))
    {
        return resolve_no_symlink_tail(&root_canon, rel, candidate, &root_canon);
    }

    // General path: walk upward using `symlink_metadata` (never `exists()`, which
    // misclassifies dangling symlinks as non-existent ancestors).
    let mut existing = candidate.to_path_buf();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    loop {
        match std::fs::symlink_metadata(&existing) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(CoreError::validation(
                        format!(
                            "Symlink '{}' is not permitted inside root '{}'",
                            existing.display(),
                            root_canon.display()
                        ),
                        Some("path"),
                    ));
                }
                break;
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                let Some(name) = existing.file_name().map(|n| n.to_os_string()) else {
                    return Err(CoreError::validation(
                        format!("Path '{}' has no existing ancestor", candidate.display()),
                        Some("path"),
                    ));
                };
                tail.push(name);
                if !existing.pop() {
                    return Err(CoreError::validation(
                        format!("Path '{}' has no existing ancestor", candidate.display()),
                        Some("path"),
                    ));
                }
            }
            Err(e) => {
                return Err(CoreError::validation(
                    format!("Path '{}' cannot be inspected: {e}", existing.display()),
                    Some("path"),
                ));
            }
        }
    }

    // Reject any symlink component inside or at the boundary of `root_canon` along `existing`,
    // while still tolerating OS-level symlinks strictly above `root` (e.g. `/var -> /private/var`).
    let mut cur = PathBuf::new();
    let mut inside_root_subtree = false;
    for comp in existing.components() {
        match comp {
            Component::CurDir => continue,
            Component::Prefix(p) => {
                cur.push(p.as_os_str());
                continue;
            }
            Component::RootDir => {
                cur.push(comp.as_os_str());
                continue;
            }
            Component::ParentDir => {
                return Err(CoreError::validation(
                    "Path cannot contain '..' traversal segments",
                    Some("path"),
                ));
            }
            Component::Normal(part) => {
                cur.push(part);
                if let Ok(meta) = std::fs::symlink_metadata(&cur) {
                    if inside_root_subtree && meta.file_type().is_symlink() {
                        return Err(CoreError::validation(
                            format!(
                                "Symlink '{}' is not permitted inside root '{}'",
                                cur.display(),
                                root_canon.display()
                            ),
                            Some("path"),
                        ));
                    }
                    if !inside_root_subtree
                        && let Ok(c) = std::fs::canonicalize(&cur)
                        && c == root_canon
                    {
                        inside_root_subtree = true;
                    }
                }
            }
        }
    }

    let ancestor_canon = std::fs::canonicalize(&existing).map_err(|e| {
        CoreError::validation(
            format!(
                "Path ancestor '{}' cannot be resolved: {e}",
                existing.display()
            ),
            Some("path"),
        )
    })?;
    let rel_anc = ancestor_canon.strip_prefix(&root_canon).map_err(|_| {
        CoreError::validation(
            format!(
                "Path '{}' escapes root folder '{}'",
                candidate.display(),
                root_canon.display()
            ),
            Some("path"),
        )
    })?;
    if !inside_root_subtree {
        return Err(CoreError::validation(
            format!(
                "Path '{}' traverses a symlink outside root '{}'",
                candidate.display(),
                root_canon.display()
            ),
            Some("path"),
        ));
    }
    let checked_anc = resolve_no_symlink_tail(&root_canon, rel_anc, candidate, &root_canon)?;
    let mut tail_path = PathBuf::new();
    for part in tail.into_iter().rev() {
        tail_path.push(part);
    }
    resolve_no_symlink_tail(&checked_anc, &tail_path, candidate, &root_canon)
}

fn resolve_no_symlink_tail(
    base: &Path,
    tail: &Path,
    orig_candidate: &Path,
    root_canon: &Path,
) -> Result<PathBuf, CoreError> {
    let mut cur = base.to_path_buf();
    let mut missing_started = false;
    for comp in tail.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(part) => {
                cur.push(part);
                if !missing_started {
                    match std::fs::symlink_metadata(&cur) {
                        Ok(meta) => {
                            if meta.file_type().is_symlink() {
                                return Err(CoreError::validation(
                                    format!(
                                        "Symlink '{}' is not permitted inside root '{}'",
                                        cur.display(),
                                        root_canon.display()
                                    ),
                                    Some("path"),
                                ));
                            }
                        }
                        Err(e) if e.kind() == ErrorKind::NotFound => {
                            missing_started = true;
                        }
                        Err(e) => {
                            return Err(CoreError::validation(
                                format!("Path '{}' cannot be inspected: {e}", cur.display()),
                                Some("path"),
                            ));
                        }
                    }
                }
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(CoreError::validation(
                    format!(
                        "Path '{}' escapes root folder '{}'",
                        orig_candidate.display(),
                        root_canon.display()
                    ),
                    Some("path"),
                ));
            }
        }
    }
    if !cur.starts_with(root_canon) {
        return Err(CoreError::validation(
            format!(
                "Path '{}' escapes root folder '{}'",
                orig_candidate.display(),
                root_canon.display()
            ),
            Some("path"),
        ));
    }
    Ok(cur)
}

pub fn resolve_target_dir(root_path: &Path, folder_path: &str) -> Result<PathBuf, CoreError> {
    if folder_path.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "Target folder_path cannot contain control characters or NUL bytes",
            Some("folder_path"),
        ));
    }
    let trimmed = folder_path.trim();
    if trimmed.is_empty() {
        return Err(CoreError::validation(
            "Target folder_path cannot be empty",
            Some("folder_path"),
        ));
    }
    let p = Path::new(trimmed);
    if p.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(CoreError::validation(
            "Target folder_path must not contain '..' segments",
            Some("folder_path"),
        ));
    }
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        root_path.join(p)
    };
    ensure_within_root(root_path, &joined)
}

/// Resolves the effective base directory for a target's `folder_path` inside `root_path`.
/// For standalone movie targets where `folder_path` points to an existing regular file
/// (e.g. `"Movie.2024.mkv"` or `"Collection/Movie.2024.mkv"`), returns `(parent_dir, true)`.
pub fn resolve_target_base_dir(
    root_path: &Path,
    folder_path: &str,
) -> Result<(PathBuf, bool), CoreError> {
    let target_path = resolve_target_dir(root_path, folder_path)?;
    let is_standalone_file = std::fs::symlink_metadata(&target_path)
        .map(|m| m.file_type().is_file())
        .unwrap_or(false);
    if is_standalone_file {
        let parent = target_path.parent().unwrap_or(root_path).to_path_buf();
        let checked_parent = ensure_within_root(root_path, &parent)?;
        Ok((checked_parent, true))
    } else {
        Ok((target_path, false))
    }
}

/// Async wrapper around [`resolve_target_dir`] executed on `spawn_blocking`.
pub async fn resolve_target_dir_async(
    root_path: PathBuf,
    folder_path: String,
) -> Result<PathBuf, CoreError> {
    tokio::task::spawn_blocking(move || resolve_target_dir(&root_path, &folder_path))
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("resolve_target_dir panicked: {e}")))?
}

/// Async wrapper around [`resolve_target_base_dir`] executed on `spawn_blocking`.
pub async fn resolve_target_base_dir_async(
    root_path: PathBuf,
    folder_path: String,
) -> Result<(PathBuf, bool), CoreError> {
    tokio::task::spawn_blocking(move || resolve_target_base_dir(&root_path, &folder_path))
        .await
        .map_err(|e| {
            CoreError::Internal(anyhow::anyhow!("resolve_target_base_dir panicked: {e}"))
        })?
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskUsage {
    pub total_bytes: u64,
    pub available_bytes: u64,
}

/// Probes total and non-privileged available disk bytes for the filesystem backing `path`
/// using the native Unix `statvfs(2)` syscall (walking up to the nearest existing ancestor
/// when `path` does not yet exist on disk).
pub fn probe_disk_usage(path: &Path) -> Option<DiskUsage> {
    #[cfg(unix)]
    {
        let mut cur = path.to_path_buf();
        while !cur.exists() {
            if !cur.pop() {
                return None;
            }
        }
        let st = rustix::fs::statvfs(&cur).ok()?;
        let frsize = st.f_frsize;
        let bsize = st.f_bsize;
        let block_size = if frsize > 0 { frsize } else { bsize };
        if block_size == 0 {
            return None;
        }
        let total_bytes = st.f_blocks.saturating_mul(block_size);
        let available_bytes = st.f_bavail.saturating_mul(block_size);
        Some(DiskUsage {
            total_bytes,
            available_bytes,
        })
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

fn probe_available_disk_bytes(path: &Path) -> Option<u64> {
    probe_disk_usage(path).map(|u| u.available_bytes)
}

pub fn check_minimum_free_space(
    dest_dir: &Path,
    minimum_free_space_mb: u64,
    extra_required_bytes: u64,
) -> Result<(), CoreError> {
    if minimum_free_space_mb == 0 && extra_required_bytes == 0 {
        return Ok(());
    }
    let Some(avail_bytes) = probe_available_disk_bytes(dest_dir) else {
        return Ok(());
    };
    let min_bytes = minimum_free_space_mb.saturating_mul(1024 * 1024);
    let needed_bytes = min_bytes.saturating_add(extra_required_bytes);
    if avail_bytes < needed_bytes {
        let avail_mb = avail_bytes / (1024 * 1024);
        let needed_mb = needed_bytes.div_ceil(1024 * 1024);
        return Err(CoreError::BadRequest(format!(
            "Insufficient free disk space at '{}': {} MB available, {} MB required (minimum free space: {} MB)",
            dest_dir.display(),
            avail_mb,
            needed_mb,
            minimum_free_space_mb
        )));
    }
    Ok(())
}

/// Canonicalizes `path` component-by-component using `symlink_metadata` so dangling symlinks
/// (including trailing `/` or `/.`) are never popped as non-existent ancestors and `..` after a
/// symlink expands the symlink target first. Caps chained symlink expansion at 40 hops and returns
/// `None` on symlink loops or unexpected OS errors.
pub fn canonicalize_best_effort(path: &Path) -> Option<PathBuf> {
    const MAX_SYMLINK_HOPS: usize = 40;
    if let Ok(canon) = std::fs::canonicalize(path) {
        return Some(canon);
    }

    #[derive(Clone)]
    enum OwnedComp {
        Prefix(std::ffi::OsString),
        RootDir,
        CurDir,
        ParentDir,
        Normal(std::ffi::OsString),
    }
    fn push_front_components(q: &mut VecDeque<OwnedComp>, p: &Path) {
        let comps: Vec<OwnedComp> = p
            .components()
            .map(|c| match c {
                Component::Prefix(pr) => OwnedComp::Prefix(pr.as_os_str().to_os_string()),
                Component::RootDir => OwnedComp::RootDir,
                Component::CurDir => OwnedComp::CurDir,
                Component::ParentDir => OwnedComp::ParentDir,
                Component::Normal(s) => OwnedComp::Normal(s.to_os_string()),
            })
            .collect();
        for c in comps.into_iter().rev() {
            q.push_front(c);
        }
    }

    let mut pending: VecDeque<OwnedComp> = VecDeque::new();
    push_front_components(&mut pending, path);

    let mut resolved = PathBuf::new();
    let mut missing_depth = 0usize;
    let mut hops = 0usize;

    while let Some(comp) = pending.pop_front() {
        match comp {
            OwnedComp::Prefix(pr) => {
                resolved = PathBuf::from(pr);
                missing_depth = 0;
            }
            OwnedComp::RootDir => {
                resolved.push(Component::RootDir.as_os_str());
                missing_depth = 0;
            }
            OwnedComp::CurDir => {}
            OwnedComp::ParentDir => {
                // Pop a segment if possible; never pop past filesystem root.
                if resolved.parent().is_some() {
                    resolved.pop();
                    missing_depth = missing_depth.saturating_sub(1);
                }
            }
            OwnedComp::Normal(seg) => {
                if missing_depth > 0 {
                    resolved.push(seg);
                    missing_depth += 1;
                    continue;
                }
                let cand = resolved.join(&seg);
                match std::fs::symlink_metadata(&cand) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        hops += 1;
                        if hops > MAX_SYMLINK_HOPS {
                            return None;
                        }
                        let link_target = std::fs::read_link(&cand).ok()?;
                        if link_target.is_absolute() {
                            resolved.clear();
                            missing_depth = 0;
                        }
                        push_front_components(&mut pending, &link_target);
                    }
                    Ok(_) => {
                        if let Ok(canon) = std::fs::canonicalize(&cand) {
                            resolved = canon;
                        } else {
                            resolved = cand;
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::NotFound => {
                        missing_depth = 1;
                        resolved = cand;
                    }
                    Err(_) => return None,
                }
            }
        }
    }

    if resolved.as_os_str().is_empty() {
        None
    } else {
        Some(resolved)
    }
}

pub fn is_within_recycle_bin(candidate: &Path, recycle_bin: Option<&Path>) -> bool {
    let Some(bin) = recycle_bin else {
        return false;
    };
    is_same_or_ancestor_path(bin, candidate)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_rel_path_rejects_control_chars_and_traversal() {
        assert_eq!(
            normalize_rel_path(Path::new("Season 01/Ep1.mkv")).unwrap(),
            "Season 01/Ep1.mkv"
        );
        assert!(normalize_rel_path(Path::new("Season\n01/Ep1.mkv")).is_err());
        assert!(normalize_rel_path(Path::new("../escape.mkv")).is_err());
        assert!(normalize_rel_path(Path::new("/abs/path.mkv")).is_err());
    }

    #[test]
    fn is_within_recycle_bin_handles_non_existent_child_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("recycle");
        std::fs::create_dir_all(&bin).unwrap();
        let nested_missing = bin.join("Movie (2024)").join("Movie.mkv");
        assert!(is_within_recycle_bin(&nested_missing, Some(&bin)));
        assert!(!is_within_recycle_bin(
            &tmp.path().join("other/Movie.mkv"),
            Some(&bin)
        ));
    }

    #[test]
    fn ensure_within_root_rejects_relative_and_dangling_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        std::fs::create_dir_all(&root).unwrap();
        assert!(ensure_within_root(&root, Path::new("movie.mkv")).is_err());
        #[cfg(unix)]
        {
            let link = root.join("dangling.mkv");
            std::os::unix::fs::symlink("/etc/nonexistent", &link).unwrap();
            assert!(ensure_within_root(&root, &link).is_err());
            assert_eq!(
                canonicalize_best_effort(&link),
                Some(PathBuf::from("/etc/nonexistent"))
            );

            // Relative `../` dangling symlink must collapse `..` instead of preserving it literally.
            let sub = root.join("a/b");
            std::fs::create_dir_all(&sub).unwrap();
            let rel_link = sub.join("rel_missing.mkv");
            std::os::unix::fs::symlink("../../target_missing.mkv", &rel_link).unwrap();
            assert_eq!(
                canonicalize_best_effort(&rel_link),
                Some(std::fs::canonicalize(&root).unwrap().join("target_missing.mkv"))
            );

            // 2-hop dangling symlink chain resolves through both hops.
            let hop2 = root.join("hop2.mkv");
            let hop1 = root.join("hop1.mkv");
            std::os::unix::fs::symlink("/etc/chained_missing", &hop2).unwrap();
            std::os::unix::fs::symlink(&hop2, &hop1).unwrap();
            assert_eq!(
                canonicalize_best_effort(&hop1),
                Some(PathBuf::from("/etc/chained_missing"))
            );

            // Symlink cycle terminates cleanly with None.
            let cyc_a = root.join("cyc_a");
            let cyc_b = root.join("cyc_b");
            std::os::unix::fs::symlink(&cyc_b, &cyc_a).unwrap();
            std::os::unix::fs::symlink(&cyc_a, &cyc_b).unwrap();
            assert_eq!(canonicalize_best_effort(&cyc_a), None);
        }
    }

    #[cfg(unix)]
    #[test]
    fn probe_disk_usage_uses_statvfs_and_walks_up_missing_leaf_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let usage = probe_disk_usage(tmp.path()).expect("statvfs should succeed on tempdir");
        assert!(usage.total_bytes > 0);
        assert!(usage.available_bytes <= usage.total_bytes);

        let missing_leaf = tmp.path().join("does/not/exist/yet/Movie (2025)");
        let ancestor_usage =
            probe_disk_usage(&missing_leaf).expect("statvfs should walk up to existing ancestor");
        assert_eq!(ancestor_usage.total_bytes, usage.total_bytes);
        assert!(ancestor_usage.available_bytes <= ancestor_usage.total_bytes);
    }
}
