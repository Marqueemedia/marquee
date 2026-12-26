//! Post-commit relocation cleanup: retiring staged backups, replaced files, and empty dirs.
//!
//! Owns `post_commit_move_cleanup` and recursive empty-directory pruning bounded to root folders.
//! Does *not* own pre-commit transfers or rollbacks (`relocation::disk`).
//! Invariant: never deletes protected destination paths, matching sidecars, or Read-Only roots.

use std::collections::HashSet;
use std::path::{Path, PathBuf};


use crate::media_fs::{
    ensure_within_root, move_to_recycle_bin, move_to_recycle_bin_as,
    prune_empty_dirs_up_to, resolve_target_dir,
};

use super::ReplacedTargetFiles;
use super::disk::collect_matching_sidecars;

/// Recursively removes empty non-symlink subdirectories under `dir` (bottom-up),
/// never touching `protected_dir` or any ancestor of `protected_dir`, and never
/// descending outside `stop_at_root`. Then prunes empty ancestors up to `stop_at_root`.
fn prune_empty_relocated_dir(dir: &Path, stop_at_root: &Path, protected_dir: Option<&Path>) {
    let Ok(root_canon) = std::fs::canonicalize(stop_at_root) else {
        return;
    };
    let Ok(dir_canon) = std::fs::canonicalize(dir) else {
        return;
    };
    if dir_canon == root_canon || !dir_canon.starts_with(&root_canon) {
        return;
    }
    let protected_canon = protected_dir.and_then(|p| std::fs::canonicalize(p).ok());
    if let Some(ref prot) = protected_canon
        && (*prot == dir_canon || prot.starts_with(&dir_canon))
    {
        return;
    }
    prune_empty_children_recursive(&dir_canon, &root_canon, protected_canon.as_deref(), 0);
    let _ = prune_empty_dirs_up_to(&dir_canon, &root_canon);
}

fn prune_empty_children_recursive(
    dir: &Path,
    root_canon: &Path,
    protected_canon: Option<&Path>,
    depth: usize,
) {
    if depth >= 16 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            continue;
        }
        let Ok(child_canon) = std::fs::canonicalize(&path) else {
            continue;
        };
        if !child_canon.starts_with(root_canon) {
            continue;
        }
        if let Some(prot) = protected_canon
            && (prot == child_canon || prot.starts_with(&child_canon))
        {
            continue;
        }
        prune_empty_children_recursive(&child_canon, root_canon, protected_canon, depth + 1);
        let _ = std::fs::remove_dir(&child_canon);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn post_commit_move_cleanup(
    cfg: &marquee_domain::naming::MediaManagementConfig,
    replaced_target: Option<ReplacedTargetFiles>,
    staged_backups: Vec<(PathBuf, PathBuf, PathBuf)>,
    transferred_pairs: Vec<(PathBuf, PathBuf)>,
    owned_dest_paths: Vec<PathBuf>,
    old_target_dir: PathBuf,
    old_root_path: PathBuf,
    dest_target_dir: PathBuf,
    prune_old_target_dir: bool,
) {
    if cfg.read_only_mode {
        return;
    }
    let recycle_bin_opt = cfg
        .recycle_bin_path
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    let delete_empty_folders = cfg.delete_empty_folders;

    let _ = tokio::task::spawn_blocking(move || {
        // Protect every destination path written by the moved target (media files and sidecars),
        // all surviving target owned paths (even when `old_target_dir == dest_target_dir`),
        // plus every staged backup's original path so cleanup never deletes live files.
        let mut protected_paths: HashSet<PathBuf> = HashSet::new();
        for (_, dst) in &transferred_pairs {
            if let Ok(c) = std::fs::canonicalize(dst) {
                protected_paths.insert(c);
            }
            protected_paths.insert(dst.clone());
        }
        for owned in &owned_dest_paths {
            if let Ok(c) = std::fs::canonicalize(owned) {
                protected_paths.insert(c);
            }
            protected_paths.insert(owned.clone());
            for sc in collect_matching_sidecars(owned) {
                if let Ok(c) = std::fs::canonicalize(&sc) {
                    protected_paths.insert(c);
                }
                protected_paths.insert(sc);
            }
        }
        for (_, logical_orig_path, _) in &staged_backups {
            if let Ok(c) = std::fs::canonicalize(logical_orig_path) {
                protected_paths.insert(c);
            }
            protected_paths.insert(logical_orig_path.clone());
        }

        // Retire staged `.marquee-bak-*` backups of overwritten replaced-target files first.
        for (bak_path, logical_orig_path, rep_root) in staged_backups {
            if let Ok(meta) = std::fs::symlink_metadata(&bak_path)
                && !meta.file_type().is_symlink()
                && meta.file_type().is_file()
            {
                if let Some(ref rb) = recycle_bin_opt {
                    let _ = move_to_recycle_bin_as(&bak_path, &logical_orig_path, &rep_root, rb);
                } else {
                    let _ = std::fs::remove_file(&bak_path);
                }
            }
        }

        if let Some(rep) = replaced_target {
            let rep_root = PathBuf::from(&rep.root_folder.path);
            if let Ok(rep_dir) = resolve_target_dir(&rep_root, &rep.target.folder_path) {
                let rep_standalone = std::fs::symlink_metadata(&rep_dir)
                    .map(|m| !m.file_type().is_symlink() && m.file_type().is_file())
                    .unwrap_or(false);
                for rf in rep.files {
                    let abs = if rep_standalone {
                        rep_dir.clone()
                    } else {
                        rep_dir.join(&rf.relative_path)
                    };
                    if let Ok(meta) = std::fs::symlink_metadata(&abs)
                        && !meta.file_type().is_symlink()
                        && meta.file_type().is_file()
                        && let Ok(safe_abs) = ensure_within_root(&rep_root, &abs)
                    {
                        let abs_protected = std::fs::canonicalize(&safe_abs)
                            .ok()
                            .is_some_and(|c| protected_paths.contains(&c))
                            || protected_paths.contains(&safe_abs)
                            || protected_paths.contains(&abs);
                        let sidecars = collect_matching_sidecars(&safe_abs);
                        if !abs_protected {
                            if let Some(ref rb) = recycle_bin_opt {
                                let _ = move_to_recycle_bin(&safe_abs, &rep_root, rb);
                            } else {
                                let _ = std::fs::remove_file(&safe_abs);
                            }
                        }
                        for sc in sidecars {
                            if let Ok(safe_sc) = ensure_within_root(&rep_root, &sc) {
                                let sc_protected = std::fs::canonicalize(&safe_sc)
                                    .ok()
                                    .is_some_and(|c| protected_paths.contains(&c))
                                    || protected_paths.contains(&safe_sc)
                                    || protected_paths.contains(&sc);
                                if sc_protected {
                                    continue;
                                }
                                if let Some(ref rb) = recycle_bin_opt {
                                    let _ = move_to_recycle_bin(&safe_sc, &rep_root, rb);
                                } else {
                                    let _ = std::fs::remove_file(&safe_sc);
                                }
                            }
                        }
                    }
                }
                if delete_empty_folders && prune_old_target_dir && !rep_standalone {
                    prune_empty_relocated_dir(&rep_dir, &rep_root, Some(&dest_target_dir));
                }
            }
        }
        if delete_empty_folders && prune_old_target_dir {
            let mut src_parents: HashSet<PathBuf> = HashSet::new();
            for (src, _) in &transferred_pairs {
                if let Some(parent) = src.parent() {
                    src_parents.insert(parent.to_path_buf());
                }
            }
            for parent in src_parents {
                if parent.is_dir() {
                    prune_empty_relocated_dir(&parent, &old_root_path, Some(&dest_target_dir));
                }
            }
            if old_target_dir.is_dir() {
                prune_empty_relocated_dir(&old_target_dir, &old_root_path, Some(&dest_target_dir));
            }
        }
    })
    .await;
}


#[cfg(test)]
mod tests {
    use super::super::disk::{append_rollback_warning, rollback_transferred_pairs};
    use super::*;
    use crate::error::CoreError;

    #[test]
    fn rollback_transferred_pairs_reports_failures_and_appends_warning() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dst = tmp.path().join("moved.mkv");
        std::fs::write(&dst, b"video").unwrap();
        // Make src point inside a regular file so moving dst back to src fails reliably.
        let blocking_file = tmp.path().join("not-a-dir");
        std::fs::write(&blocking_file, b"blocker").unwrap();
        let impossible_src = blocking_file.join("orig.mkv");

        let failures = rollback_transferred_pairs(&[(impossible_src, dst.clone())], &[]);
        assert_eq!(failures.len(), 1);
        assert!(failures[0].contains("restore"));
        assert!(dst.exists());

        let err = append_rollback_warning(CoreError::Conflict("Commit failed".into()), &failures);
        assert!(err.to_string().contains("partial disk rollback failed"));
    }

    #[test]
    fn prune_empty_relocated_dir_cleans_season_subfolders_and_empty_targets_safely() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let old_root = tmp.path().join("old_root");
        let new_root = tmp.path().join("new_root");
        std::fs::create_dir_all(&old_root).unwrap();
        std::fs::create_dir_all(&new_root).unwrap();

        // 1. Empty show folder containing empty Season 01 / Season 02 subfolders -> all pruned
        let old_show = old_root.join("Show (2024)");
        std::fs::create_dir_all(old_show.join("Season 01")).unwrap();
        std::fs::create_dir_all(old_show.join("Season 02")).unwrap();
        let new_show = new_root.join("Show (2024)");
        std::fs::create_dir_all(&new_show).unwrap();

        prune_empty_relocated_dir(&old_show, &old_root, Some(&new_show));
        assert!(
            !old_show.exists(),
            "empty show + season folders should be pruned"
        );
        assert!(old_root.exists(), "library root must never be pruned");
        assert!(new_show.exists(), "destination folder must remain intact");

        // 2. Non-empty folder (leftover unrelated file) is preserved while empty sibling season is pruned
        let keep_show = old_root.join("Keep (2024)");
        std::fs::create_dir_all(keep_show.join("Season 01")).unwrap();
        std::fs::create_dir_all(keep_show.join("Season 02")).unwrap();
        std::fs::write(keep_show.join("Season 02/extra.txt"), b"keep").unwrap();

        prune_empty_relocated_dir(&keep_show, &old_root, Some(&new_show));
        assert!(!keep_show.join("Season 01").exists());
        assert!(keep_show.join("Season 02/extra.txt").exists());

        // 3. Protected destination dir (same folder move) is never deleted even if empty
        let same_dir = old_root.join("Same (2024)");
        std::fs::create_dir_all(same_dir.join("Season 01")).unwrap();
        prune_empty_relocated_dir(&same_dir, &old_root, Some(&same_dir));
        assert!(
            same_dir.exists(),
            "protected destination dir must not be pruned"
        );
        assert!(same_dir.join("Season 01").exists());
    }
}
