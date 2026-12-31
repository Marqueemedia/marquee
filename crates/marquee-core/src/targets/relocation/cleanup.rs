//! Post-commit relocation cleanup: retiring staged backups, replaced files, and empty dirs.
//!
//! Owns `post_commit_move_cleanup`, `prune_empty_relocated_dir`, and
//! `prune_empty_ancestors_protected` bounded to root folders.
//! Does *not* own pre-commit transfers or rollbacks (`relocation::disk`).
//! Invariant: never deletes protected destination paths, matching sidecars, symlinks,
//! sibling folders under `src_parents`, or Read-Only roots.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::error::CoreError;
use crate::media_fs::{
    ensure_within_root, is_same_or_ancestor_path, move_to_recycle_bin, move_to_recycle_bin_as,
    resolve_target_dir,
};

use super::ReplacedTargetFiles;
use super::rollback::{collect_matching_sidecars, paths_refer_to_same_file};

fn is_non_symlink_dir_within_root(dir: &Path, stop_at_root: &Path) -> bool {
    std::fs::symlink_metadata(dir)
        .ok()
        .is_some_and(|m| !m.file_type().is_symlink() && m.file_type().is_dir())
        && ensure_within_root(stop_at_root, dir).is_ok()
}

/// Removes empty non-symlink directories walking upward from `dir` toward `stop_at_root`,
/// stopping before `stop_at_root`, `protected_dir`, or any ancestor of `protected_dir`.
fn prune_empty_ancestors_protected(dir: &Path, stop_at_root: &Path, protected_dir: Option<&Path>) {
    if !is_non_symlink_dir_within_root(dir, stop_at_root) {
        return;
    }
    let mut cur = dir.to_path_buf();
    for _ in 0..32 {
        if is_same_or_ancestor_path(&cur, stop_at_root) {
            break;
        }
        if protected_dir.is_some_and(|prot| is_same_or_ancestor_path(&cur, prot)) {
            break;
        }
        if ensure_within_root(stop_at_root, &cur).is_err() {
            break;
        }
        let is_non_symlink = std::fs::symlink_metadata(&cur)
            .ok()
            .is_some_and(|m| !m.file_type().is_symlink() && m.file_type().is_dir());
        if !is_non_symlink {
            break;
        }
        if std::fs::remove_dir(&cur).is_err() {
            break;
        }
        let Some(parent) = cur.parent() else {
            break;
        };
        cur = parent.to_path_buf();
    }
}

/// Recursively removes empty non-symlink subdirectories under `dir` (bottom-up),
/// never touching `protected_dir` or any ancestor of `protected_dir`, never following symlinks,
/// and never descending outside `stop_at_root`. Then prunes empty ancestors up to `stop_at_root`.
fn prune_empty_relocated_dir(dir: &Path, stop_at_root: &Path, protected_dir: Option<&Path>) {
    if !is_non_symlink_dir_within_root(dir, stop_at_root) {
        return;
    }
    if is_same_or_ancestor_path(dir, stop_at_root) {
        return;
    }
    if protected_dir.is_some_and(|prot| is_same_or_ancestor_path(dir, prot)) {
        return;
    }
    prune_empty_children_recursive(dir, stop_at_root, protected_dir, 0);
    prune_empty_ancestors_protected(dir, stop_at_root, protected_dir);
}

fn prune_empty_children_recursive(
    dir: &Path,
    stop_at_root: &Path,
    protected_dir: Option<&Path>,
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
        if ensure_within_root(stop_at_root, &path).is_err() {
            continue;
        }
        if protected_dir.is_some_and(|prot| is_same_or_ancestor_path(&path, prot)) {
            continue;
        }
        prune_empty_children_recursive(&path, stop_at_root, protected_dir, depth + 1);
        let _ = std::fs::remove_dir(&path);
    }
}

fn is_path_protected(
    candidate: &Path,
    protected_set: &HashSet<PathBuf>,
    protected_list: &[PathBuf],
) -> bool {
    if protected_set.contains(candidate) {
        return true;
    }
    if let Ok(canon) = std::fs::canonicalize(candidate)
        && protected_set.contains(&canon)
    {
        return true;
    }
    protected_list
        .iter()
        .any(|prot| paths_refer_to_same_file(prot, candidate))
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
    is_standalone: bool,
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

    let join_res = tokio::task::spawn_blocking(move || {
        // Protect every destination path written by the moved target (media files and sidecars),
        // all surviving target owned paths (even when `old_target_dir == dest_target_dir` or
        // `move_files == false`), plus every staged backup's original path so cleanup never
        // deletes live files across POSIX, case-insensitive, or bind-mounted roots.
        let mut protected_set: HashSet<PathBuf> = HashSet::new();
        let mut protected_list: Vec<PathBuf> = Vec::new();
        let mut add_protected = |p: PathBuf| {
            if let Ok(c) = std::fs::canonicalize(&p) {
                protected_set.insert(c);
            }
            protected_set.insert(p.clone());
            protected_list.push(p);
        };

        for (_, dst) in &transferred_pairs {
            add_protected(dst.clone());
        }
        for owned in &owned_dest_paths {
            add_protected(owned.clone());
            for sc in collect_matching_sidecars(owned) {
                add_protected(sc);
            }
        }
        for (_, logical_orig_path, _) in &staged_backups {
            add_protected(logical_orig_path.clone());
        }

        // Retire staged `.marquee-bak-*` backups of overwritten replaced-target files first.
        for (bak_path, logical_orig_path, rep_root) in staged_backups {
            if let Ok(meta) = std::fs::symlink_metadata(&bak_path)
                && !meta.file_type().is_symlink()
                && meta.file_type().is_file()
            {
                let res = if let Some(ref rb) = recycle_bin_opt {
                    move_to_recycle_bin_as(&bak_path, &logical_orig_path, &rep_root, rb)
                        .map(|_| ())
                } else {
                    std::fs::remove_file(&bak_path).map_err(|e| CoreError::Internal(e.into()))
                };
                if let Err(e) = res {
                    tracing::warn!(
                        backup_path = %bak_path.display(),
                        error = %e,
                        "Failed retiring staged relocation backup"
                    );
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
                        let abs_protected = is_path_protected(&safe_abs, &protected_set, &protected_list)
                            || is_path_protected(&abs, &protected_set, &protected_list);
                        let sidecars = collect_matching_sidecars(&safe_abs);
                        if !abs_protected {
                            let res = if let Some(ref rb) = recycle_bin_opt {
                                move_to_recycle_bin(&safe_abs, &rep_root, rb).map(|_| ())
                            } else {
                                std::fs::remove_file(&safe_abs).map_err(|e| CoreError::Internal(e.into()))
                            };
                            if let Err(e) = res {
                                tracing::warn!(
                                    path = %safe_abs.display(),
                                    error = %e,
                                    "Failed removing replaced target file after relocation"
                                );
                            }
                        }
                        for sc in sidecars {
                            if let Ok(safe_sc) = ensure_within_root(&rep_root, &sc) {
                                let sc_protected =
                                    is_path_protected(&safe_sc, &protected_set, &protected_list)
                                        || is_path_protected(&sc, &protected_set, &protected_list);
                                if sc_protected {
                                    continue;
                                }
                                let res = if let Some(ref rb) = recycle_bin_opt {
                                    move_to_recycle_bin(&safe_sc, &rep_root, rb).map(|_| ())
                                } else {
                                    std::fs::remove_file(&safe_sc).map_err(|e| CoreError::Internal(e.into()))
                                };
                                if let Err(e) = res {
                                    tracing::warn!(
                                        path = %safe_sc.display(),
                                        error = %e,
                                        "Failed removing replaced target sidecar after relocation"
                                    );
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
                // Only prune empty ancestors upward for src_parents — never recurse into sibling
                // folders (e.g. standalone movie in `/movies/2024/Dune.mkv`).
                prune_empty_ancestors_protected(&parent, &old_root_path, Some(&dest_target_dir));
            }
            if !is_standalone {
                prune_empty_relocated_dir(&old_target_dir, &old_root_path, Some(&dest_target_dir));
            }
        }
    })
    .await;

    if let Err(e) = join_res {
        tracing::warn!(error = %e, "Post-commit relocation cleanup task panicked");
    }
}

#[cfg(test)]
mod tests {
    use super::super::rollback::{
        append_rollback_warning, collect_matching_sidecars, rollback_transferred_pairs,
    };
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

        // Occupied original path and occupied backup original path must both be reported,
        // never silently dropping `.marquee-bak-*`.
        let src_occ = tmp.path().join("src_occ.mkv");
        let dst_occ = tmp.path().join("dst_occ.mkv");
        let bak_occ = tmp.path().join(".marquee-bak-test");
        std::fs::write(&src_occ, b"new-src").unwrap();
        std::fs::write(&dst_occ, b"moved").unwrap();
        std::fs::write(&bak_occ, b"replaced-backup").unwrap();
        let occ_failures = rollback_transferred_pairs(
            &[(src_occ.clone(), dst_occ.clone())],
            &[(bak_occ.clone(), src_occ.clone(), tmp.path().to_path_buf())],
        );
        assert_eq!(occ_failures.len(), 2);
        assert!(src_occ.exists());
        assert!(dst_occ.exists());
        assert!(bak_occ.exists());
    }

    #[test]
    fn collect_matching_sidecars_excludes_longer_sibling_video_sidecars() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dune = tmp.path().join("Dune.mkv");
        let dune_sub = tmp.path().join("Dune.en.srt");
        let dune2 = tmp.path().join("Dune.Part.Two.2024.mkv");
        let dune2_sub = tmp.path().join("Dune.Part.Two.2024.en.srt");
        let dune2_nfo = tmp.path().join("Dune.Part.Two.2024.nfo");
        for p in [&dune, &dune_sub, &dune2, &dune2_sub, &dune2_nfo] {
            std::fs::write(p, b"data").unwrap();
        }
        let sidecars = collect_matching_sidecars(&dune);
        assert_eq!(sidecars, vec![dune_sub]);
    }

    #[test]
    fn collect_matching_sidecars_includes_subs_and_subtitles_subdirs() {
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(tmp.path().join("Subs")).unwrap();
        std::fs::create_dir_all(tmp.path().join("Subtitles")).unwrap();
        let movie = tmp.path().join("Movie.mkv");
        let en = tmp.path().join("Movie.en.srt");
        let es = tmp.path().join("Subs/Movie.es.srt");
        let fr = tmp.path().join("Subtitles/Movie.fr.srt");
        let other = tmp.path().join("Subs/Other.en.srt");
        for p in [&movie, &en, &es, &fr, &other] {
            std::fs::write(p, b"data").unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(&other, tmp.path().join("Subs/Movie.de.srt")).unwrap();

        let sidecars = collect_matching_sidecars(&movie);
        assert!(sidecars.contains(&en));
        assert!(sidecars.contains(&es));
        assert!(sidecars.contains(&fr));
        assert!(!sidecars.contains(&other));
        #[cfg(unix)]
        assert!(!sidecars.contains(&tmp.path().join("Subs/Movie.de.srt")));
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

        // 4. Upward prune stops before protected parent dir
        let prot_parent = old_root.join("ParentShow");
        let child_sub = prot_parent.join("OldSub");
        std::fs::create_dir_all(&child_sub).unwrap();
        prune_empty_relocated_dir(&child_sub, &old_root, Some(&prot_parent));
        assert!(
            prot_parent.exists(),
            "protected parent dir must never be deleted when pruning child upward"
        );

        // 5. prune_empty_ancestors_protected never deletes empty sibling folders
        let year_dir = old_root.join("2024");
        let sibling_empty = year_dir.join("Upcoming (2024)");
        std::fs::create_dir_all(&sibling_empty).unwrap();
        prune_empty_ancestors_protected(&year_dir, &old_root, Some(&new_show));
        assert!(
            sibling_empty.exists(),
            "empty sibling folder under src_parent must never be recursively deleted"
        );

        // 6. Symlinked directory under root is never followed or pruned
        #[cfg(unix)]
        {
            let real_dir = old_root.join("RealTarget");
            let link_dir = old_root.join("LinkTarget");
            std::fs::create_dir_all(&real_dir).unwrap();
            std::os::unix::fs::symlink(&real_dir, &link_dir).unwrap();
            prune_empty_relocated_dir(&link_dir, &old_root, Some(&new_show));
            assert!(real_dir.exists(), "symlink target must not be pruned");
            assert!(link_dir.exists(), "symlink itself must not be pruned");
        }
    }
}
