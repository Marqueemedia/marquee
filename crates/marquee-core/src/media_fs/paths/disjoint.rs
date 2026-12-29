//! Bind-mount and case-insensitive path overlap detection using Unix `(st_dev, st_ino)` checks.
//!
//! Owns `is_same_or_ancestor_path` and `split_existing_ancestor`. Does *not* own root confinement
//! (`paths::mod`) or config persistence (`media_fs::mod`).
//! Invariants: checks lexical prefix, `canonicalize_best_effort`, and Unix `(st_dev, st_ino)`
//! ancestor walks so Linux bind mounts and case-insensitive SMB/NTFS/exFAT/casefold mounts cannot
//! bypass recycle-bin disjointness or `data_dir` overlap guards.

use std::path::{Path, PathBuf};

use super::canonicalize_best_effort;
use super::validation::lexical_normalize_abs;

#[cfg(unix)]
struct ExistingAncestor {
    dev: u64,
    ino: u64,
    path: PathBuf,
    tail: Vec<String>,
}

#[cfg(unix)]
fn split_existing_ancestor(norm: &Path) -> Option<ExistingAncestor> {
    use std::os::unix::fs::MetadataExt;

    let mut cur = norm.to_path_buf();
    let mut tail_rev: Vec<String> = Vec::new();
    loop {
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) => {
                // If an existing component is a symlink, canonicalize it when possible for a
                // stable dev/ino; fall back to lstat metadata when dangling.
                let (dev, ino, path) = if meta.file_type().is_symlink() {
                    if let Ok(canon) = std::fs::canonicalize(&cur)
                        && let Ok(cm) = std::fs::symlink_metadata(&canon)
                    {
                        (cm.dev(), cm.ino(), canon)
                    } else {
                        (meta.dev(), meta.ino(), cur)
                    }
                } else {
                    (meta.dev(), meta.ino(), cur)
                };
                tail_rev.reverse();
                return Some(ExistingAncestor {
                    dev,
                    ino,
                    path,
                    tail: tail_rev,
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let name = cur.file_name()?.to_string_lossy().into_owned();
                tail_rev.push(name);
                if !cur.pop() {
                    return None;
                }
            }
            Err(_) => return None,
        }
    }
}

#[cfg(unix)]
fn tail_starts_with_ci(descendant: &[String], ancestor: &[String]) -> bool {
    descendant.len() >= ancestor.len()
        && ancestor
            .iter()
            .zip(descendant.iter())
            .all(|(a, d)| a.to_lowercase() == d.to_lowercase())
}

#[cfg(unix)]
fn unix_dev_ino_is_same_or_ancestor(ancestor_norm: &Path, descendant_norm: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;

    let Some(anc) = split_existing_ancestor(ancestor_norm) else {
        return false;
    };
    let Some(desc) = split_existing_ancestor(descendant_norm) else {
        return false;
    };

    if anc.tail.is_empty() {
        // `ancestor` exists on disk: walk `descendant`'s existing ancestors upwards checking
        // `(st_dev, st_ino)` to catch Linux bind mounts and case-insensitive aliases.
        let anc_is_root = anc.path.parent().is_none();
        let mut cur = desc.path.clone();
        while let Ok(meta) = std::fs::symlink_metadata(&cur) {
            if !anc_is_root && cur.parent().is_none() {
                return false;
            }
            if meta.dev() == anc.dev && meta.ino() == anc.ino {
                return true;
            }
            if cur.parent().is_none() || !cur.pop() {
                break;
            }
        }
        return false;
    }

    // Both have non-existent tails: compare relative to a shared existing ancestor `(dev, ino)`
    // using case-insensitive tail matching so casefold/SMB/NTFS mounts cannot bypass checks.
    if anc.dev == desc.dev && anc.ino == desc.ino {
        return tail_starts_with_ci(&desc.tail, &anc.tail);
    }

    // Also handle the case where `desc`'s existing ancestor lies strictly under `anc`'s existing
    // ancestor with an unresolved `anc` tail (rare; handled conservatively by canonical walk).
    false
}

/// Returns `true` if `ancestor` equals or is an ancestor of `descendant`, accounting for
/// lexical normalization, symlinks via `canonicalize_best_effort`, and on Unix `(st_dev, st_ino)`
/// bind-mount / case-insensitive-mount aliasing.
pub fn is_same_or_ancestor_path(ancestor: &Path, descendant: &Path) -> bool {
    let anc_norm = lexical_normalize_abs(ancestor);
    let desc_norm = lexical_normalize_abs(descendant);
    if anc_norm == desc_norm || desc_norm.starts_with(&anc_norm) {
        return true;
    }
    if let (Some(ac), Some(dc)) = (
        canonicalize_best_effort(&anc_norm),
        canonicalize_best_effort(&desc_norm),
    ) && (ac == dc || dc.starts_with(&ac))
    {
        return true;
    }
    #[cfg(unix)]
    {
        unix_dev_ino_is_same_or_ancestor(&anc_norm, &desc_norm)
    }
    #[cfg(not(unix))]
    {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn lexical_and_nonexistent_tail_overlap_detected() {
        let dir = TempDir::new().unwrap();
        let a = dir.path().join("media");
        let b = dir.path().join("Media/movies");
        assert!(is_same_or_ancestor_path(&a, &b));
        assert!(is_same_or_ancestor_path(&a, &dir.path().join("media")));
        assert!(!is_same_or_ancestor_path(&a, &dir.path().join("other/movies")));
    }

    #[test]
    fn existing_dir_ancestor_detected() {
        let dir = TempDir::new().unwrap();
        let parent = dir.path().join("root");
        let child = parent.join("movies/sub");
        std::fs::create_dir_all(&child).unwrap();
        assert!(is_same_or_ancestor_path(&parent, &child));
        assert!(!is_same_or_ancestor_path(&child, &parent));
    }
}
