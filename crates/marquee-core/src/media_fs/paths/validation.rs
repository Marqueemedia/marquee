//! System-path, data-directory, symlink-ancestor, and recycle-bin path validation guards.
//!
//! Owns `is_forbidden_system_path`, `validate_non_root_non_system_path`, `reject_ancestor_symlinks*`,
//! `is_within_data_dir`, `overlaps_data_dir`, and `validate_recycle_bin_path*` / disjointness checks.
//! Does *not* own root containment (`paths::mod`) or media filter heuristics (`paths::filters`).
//! Invariants: handles extended Windows `\\?\` prefixes and checks best-effort canonical paths for non-existent dirs.

use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use crate::error::CoreError;

use super::canonicalize_best_effort;

const FORBIDDEN_SYSTEM_PREFIXES: &[&str] = &[
    "/etc", "/proc", "/sys", "/dev", "/bin", "/sbin", "/usr", "/boot", "/root",
];

pub fn lexical_normalize_abs(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                // Only pop normal components so root `/` or drive prefix is never popped.
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn normalize_absolute_or_cwd(path: &Path) -> Option<PathBuf> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(path)
    };
    let mut out = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out.is_absolute().then_some(out)
}

fn matches_forbidden_system_prefix(norm: &Path) -> bool {
    if norm.parent().is_none() {
        return true;
    }
    FORBIDDEN_SYSTEM_PREFIXES
        .iter()
        .any(|prefix| norm == Path::new(prefix) || norm.starts_with(prefix))
}

/// Returns `true` if `path` is a filesystem root or lies within a forbidden system directory
/// (`/etc`, `/proc`, `/sys`, `/dev`, `/bin`, `/sbin`, `/usr`, `/boot`, `/root`).
pub fn is_forbidden_system_path(path: &Path) -> bool {
    let norm = lexical_normalize_abs(path);
    if matches_forbidden_system_prefix(&norm) {
        return true;
    }
    if let Some(canon) = canonicalize_best_effort(&norm)
        && matches_forbidden_system_prefix(&canon)
    {
        return true;
    }
    false
}

/// Walks existing components of `path` from root to leaf using `symlink_metadata` and
/// rejects the path if any existing component (ancestor or leaf) is a symlink.
pub fn reject_ancestor_symlinks(path: &Path) -> Result<(), CoreError> {
    reject_ancestor_symlinks_for_field(path, "path")
}

/// Same as [`reject_ancestor_symlinks`], attaching a specific validation `field` name.
pub fn reject_ancestor_symlinks_for_field(path: &Path, field: &str) -> Result<(), CoreError> {
    let mut cur = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => continue,
            Component::ParentDir => {
                return Err(CoreError::validation(
                    format!("{field} must not contain '..' segments"),
                    Some(field),
                ));
            }
            Component::Prefix(p) => {
                cur.push(p.as_os_str());
                continue;
            }
            Component::RootDir => {
                cur.push(comp.as_os_str());
                continue;
            }
            Component::Normal(part) => {
                cur.push(part);
                match std::fs::symlink_metadata(&cur) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() {
                            return Err(CoreError::validation(
                                format!("{field} must not traverse symlink '{}'", cur.display()),
                                Some(field),
                            ));
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::NotFound => break,
                    Err(e) => {
                        return Err(CoreError::validation(
                            format!("{field} '{}' cannot be inspected: {e}", cur.display()),
                            Some(field),
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

/// Async wrapper around [`is_forbidden_system_path`] executed on `spawn_blocking`.
pub async fn is_forbidden_system_path_async(path: PathBuf) -> Result<bool, CoreError> {
    tokio::task::spawn_blocking(move || is_forbidden_system_path(&path))
        .await
        .map_err(|e| {
            CoreError::Internal(anyhow::anyhow!("is_forbidden_system_path panicked: {e}"))
        })
}

/// Returns `true` if `candidate` equals or lies inside `data_dir`.
pub fn is_within_data_dir(candidate: &Path, data_dir: &Path) -> bool {
    if !candidate.is_absolute() {
        return false;
    }
    let Some(dd_norm) = normalize_absolute_or_cwd(data_dir) else {
        return false;
    };
    super::disjoint::is_same_or_ancestor_path(&dd_norm, candidate)
}

/// Returns `true` if `candidate` equals, lies inside, or is an ancestor of `data_dir`.
pub fn overlaps_data_dir(candidate: &Path, data_dir: &Path) -> bool {
    if !candidate.is_absolute() {
        return false;
    }
    let Some(dd_norm) = normalize_absolute_or_cwd(data_dir) else {
        return false;
    };
    super::disjoint::is_same_or_ancestor_path(&dd_norm, candidate)
        || super::disjoint::is_same_or_ancestor_path(candidate, &dd_norm)
}

fn is_windows_drive_abs(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
}

/// Validates a configured filesystem directory path (e.g., library root folder, remote path
/// mapping, blackhole directory) ensuring it is absolute, non-root, non-system, free of control
/// characters, `..` traversal, and symlinks, and disjoint from Marquee's `data_dir`.
pub fn validate_non_root_non_system_path(
    raw: &str,
    data_dir: Option<&Path>,
    field: &str,
) -> Result<String, CoreError> {
    let clean = raw.trim();
    let chars = clean.chars().count();
    if chars == 0 || chars > 4096 {
        return Err(CoreError::validation(
            format!("{field} must be between 1 and 4096 characters"),
            Some(field),
        ));
    }
    if clean.chars().any(char::is_control) {
        return Err(CoreError::validation(
            format!("{field} must not contain control characters"),
            Some(field),
        ));
    }
    if clean.split(['/', '\\']).any(|seg| seg == "..")
        || Path::new(clean)
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(CoreError::validation(
            format!("{field} must not contain '..' traversal segments"),
            Some(field),
        ));
    }

    // Handle extended Windows `\\?\UNC\...` and `\\?\C:\...` prefixes explicitly before generic UNC.
    let (ext_stripped, is_ext_unc) = if let Some(rest) = clean.strip_prefix(r"\\?\UNC\") {
        (rest, true)
    } else if let Some(rest) = clean.strip_prefix(r"\\?\") {
        (rest, false)
    } else {
        (clean, false)
    };
    let is_windows_abs = is_windows_drive_abs(ext_stripped);
    let is_unc = is_ext_unc || (clean.starts_with("\\\\") && !clean.starts_with(r"\\?\"));
    let is_unix_abs = !is_ext_unc
        && !clean.starts_with(r"\\?\")
        && (clean.starts_with('/')
            || Path::new(clean).components().next() == Some(Component::RootDir));
    if !is_unix_abs && !is_windows_abs && !is_unc {
        return Err(CoreError::validation(
            format!("{field} must be an absolute path"),
            Some(field),
        ));
    }

    if is_unix_abs {
        let p = Path::new(clean);
        let norm = lexical_normalize_abs(p);
        if norm.parent().is_none() {
            return Err(CoreError::validation(
                format!("{field} cannot be the filesystem root '/'"),
                Some(field),
            ));
        }
        if is_forbidden_system_path(p) {
            return Err(CoreError::validation(
                format!(
                    "{field} '{}' points to a protected system directory",
                    p.display()
                ),
                Some(field),
            ));
        }
    } else if is_windows_abs {
        let rest = &ext_stripped[3..];
        let has_subdir = rest
            .split(['/', '\\'])
            .any(|seg| !seg.is_empty() && seg != ".");
        if !has_subdir {
            return Err(CoreError::validation(
                format!("{field} cannot be a filesystem drive root"),
                Some(field),
            ));
        }
    } else if is_unc {
        let unc_body = if is_ext_unc { ext_stripped } else { &clean[2..] };
        let seg_count = unc_body
            .split(['/', '\\'])
            .filter(|seg| !seg.is_empty() && *seg != ".")
            .count();
        if seg_count < 2 {
            return Err(CoreError::validation(
                format!("{field} must specify a valid UNC server and share"),
                Some(field),
            ));
        }
    }

    let path = Path::new(clean);
    reject_ancestor_symlinks_for_field(path, field)?;

    if let Some(dd) = data_dir
        && overlaps_data_dir(path, dd)
    {
        return Err(CoreError::validation(
            format!(
                "{field} '{}' cannot equal, be inside, or be an ancestor of Marquee's data directory",
                path.display()
            ),
            Some(field),
        ));
    }

    Ok(clean.to_string())
}

fn is_forbidden_system_recycle_root(norm: &Path) -> bool {
    let s = norm.to_string_lossy();
    let trimmed = s.trim_end_matches('/');
    let lower = trimmed.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "" | "/"
            | "/bin"
            | "/boot"
            | "/dev"
            | "/etc"
            | "/home"
            | "/lib"
            | "/lib64"
            | "/media"
            | "/mnt"
            | "/opt"
            | "/proc"
            | "/root"
            | "/run"
            | "/sbin"
            | "/share"
            | "/srv"
            | "/sys"
            | "/tmp"
            | "/usr"
            | "/var"
            | "/volumes"
    )
}

fn validate_recycle_bin_path_lexical(bin_path: &Path) -> Result<PathBuf, CoreError> {
    let raw = bin_path.to_string_lossy();
    if raw.chars().count() > 4096 {
        return Err(CoreError::validation(
            "recycle_bin_path must be at most 4096 characters",
            Some("recycle_bin_path"),
        ));
    }
    if raw.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "recycle_bin_path must not contain control characters or NUL bytes",
            Some("recycle_bin_path"),
        ));
    }
    if !bin_path.is_absolute() || bin_path.parent().is_none() {
        return Err(CoreError::validation(
            "recycle_bin_path must be an absolute non-root directory path",
            Some("recycle_bin_path"),
        ));
    }
    if bin_path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(CoreError::validation(
            "recycle_bin_path must not contain '..' segments",
            Some("recycle_bin_path"),
        ));
    }
    let norm = lexical_normalize_abs(bin_path);
    if is_forbidden_system_recycle_root(&norm) || matches_forbidden_system_prefix(&norm) {
        return Err(CoreError::validation(
            format!(
                "recycle_bin_path '{}' cannot be a top-level system, protected, or mount directory; use a dedicated subdirectory",
                bin_path.display()
            ),
            Some("recycle_bin_path"),
        ));
    }
    Ok(norm)
}

fn validate_recycle_bin_path_blocking(
    norm: &Path,
    raw_display: &Path,
    data_dir: Option<&Path>,
) -> Result<(), CoreError> {
    if is_forbidden_system_path(norm) {
        return Err(CoreError::validation(
            format!(
                "recycle_bin_path '{}' cannot be a top-level system, protected, or mount directory; use a dedicated subdirectory",
                raw_display.display()
            ),
            Some("recycle_bin_path"),
        ));
    }
    reject_ancestor_symlinks_for_field(norm, "recycle_bin_path")?;
    if let Some(dd) = data_dir
        && overlaps_data_dir(norm, dd)
    {
        return Err(CoreError::validation(
            format!(
                "recycle_bin_path '{}' cannot equal, be inside, or be an ancestor of Marquee's data directory",
                raw_display.display()
            ),
            Some("recycle_bin_path"),
        ));
    }
    match std::fs::symlink_metadata(norm) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(CoreError::validation(
                    "recycle_bin_path must not be a symlink",
                    Some("recycle_bin_path"),
                ));
            }
            if !meta.file_type().is_dir() {
                return Err(CoreError::validation(
                    "recycle_bin_path must point to a directory",
                    Some("recycle_bin_path"),
                ));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(CoreError::validation(
                format!(
                    "recycle_bin_path '{}' cannot be inspected as a directory: {e}",
                    raw_display.display()
                ),
                Some("recycle_bin_path"),
            ));
        }
    }
    Ok(())
}

/// Ensures `bin_path` is neither equal to nor an ancestor of `root_path` (sync version).
pub fn ensure_recycle_bin_disjoint_from_root(
    bin_path: &Path,
    root_path: &Path,
    field: &str,
) -> Result<(), CoreError> {
    let bin_norm = lexical_normalize_abs(bin_path);
    let root_norm = lexical_normalize_abs(root_path);
    if super::disjoint::is_same_or_ancestor_path(&bin_norm, &root_norm) {
        return Err(CoreError::validation(
            format!(
                "recycle_bin_path '{}' cannot equal or be an ancestor of library root folder '{}'",
                bin_norm.display(),
                root_norm.display()
            ),
            Some(field),
        ));
    }
    Ok(())
}

/// Ensures `bin_path` is neither equal to nor an ancestor of `root_path` (async version).
pub async fn ensure_recycle_bin_disjoint_from_root_async(
    bin_path: &Path,
    root_path: &Path,
    field: &str,
) -> Result<(), CoreError> {
    let bin_owned = bin_path.to_path_buf();
    let root_owned = root_path.to_path_buf();
    let field_owned = field.to_string();
    tokio::task::spawn_blocking(move || {
        ensure_recycle_bin_disjoint_from_root(&bin_owned, &root_owned, &field_owned)
    })
    .await
    .map_err(|e| CoreError::Internal(anyhow::anyhow!("recycle_bin disjoint check panicked: {e}")))?
}

pub fn validate_recycle_bin_path(bin_path: &Path) -> Result<(), CoreError> {
    validate_recycle_bin_path_with_data_dir(bin_path, None)
}

pub fn validate_recycle_bin_path_with_data_dir(
    bin_path: &Path,
    data_dir: Option<&Path>,
) -> Result<(), CoreError> {
    let norm = validate_recycle_bin_path_lexical(bin_path)?;
    validate_recycle_bin_path_blocking(&norm, bin_path, data_dir)
}

pub async fn validate_recycle_bin_path_async(bin_path: &Path) -> Result<(), CoreError> {
    validate_recycle_bin_path_async_with_data_dir(bin_path, None).await
}

pub async fn validate_recycle_bin_path_async_with_data_dir(
    bin_path: &Path,
    data_dir: Option<&Path>,
) -> Result<(), CoreError> {
    let norm = validate_recycle_bin_path_lexical(bin_path)?;
    let raw_display = bin_path.to_path_buf();
    let data_dir_owned = data_dir.map(Path::to_path_buf);
    tokio::task::spawn_blocking(move || {
        validate_recycle_bin_path_blocking(&norm, &raw_display, data_dir_owned.as_deref())
    })
    .await
    .map_err(|e| CoreError::Internal(anyhow::anyhow!("recycle_bin check panicked: {e}")))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recycle_bin_rejects_system_dirs_and_root_ancestors() {
        for forbidden in [
            "/media", "/tmp", "/home", "/etc", "/var", "/mnt", "/share", "/volumes", "/Volumes",
            "/",
        ] {
            assert!(
                validate_recycle_bin_path(Path::new(forbidden)).is_err(),
                "expected system dir '{forbidden}' to be rejected"
            );
        }
        assert!(validate_recycle_bin_path(Path::new("/share/media/.recycle")).is_ok());
        assert!(validate_recycle_bin_path(Path::new("/volumes/media/.recycle")).is_ok());

        let tmp = tempfile::tempdir().unwrap();
        let media = tmp.path().join("media");
        let movies = media.join("movies");
        let bin_sibling = media.join(".recycle");
        std::fs::create_dir_all(&movies).unwrap();
        std::fs::create_dir_all(&bin_sibling).unwrap();

        assert!(ensure_recycle_bin_disjoint_from_root(&movies, &movies, "recycle_bin_path").is_err());
        assert!(ensure_recycle_bin_disjoint_from_root(&media, &movies, "recycle_bin_path").is_err());
        assert!(ensure_recycle_bin_disjoint_from_root(&bin_sibling, &movies, "recycle_bin_path").is_ok());

        #[cfg(unix)]
        {
            let link_parent = tmp.path().join("alias_media");
            std::os::unix::fs::symlink(&media, &link_parent).unwrap();
            let non_existent_bin = link_parent.join("missing_bin");
            let non_existent_root = media.join("missing_bin/movies");
            assert!(
                ensure_recycle_bin_disjoint_from_root(
                    &non_existent_bin,
                    &non_existent_root,
                    "recycle_bin_path"
                )
                .is_err()
            );
        }
    }

    #[test]
    fn validate_non_root_non_system_path_enforces_boundaries_and_data_dir() {
        let tmp_data = tempfile::tempdir().unwrap();
        let data_dir = tmp_data.path().join("data");
        std::fs::create_dir_all(data_dir.join("backups")).unwrap();

        let tmp_media = tempfile::tempdir().unwrap();
        let movies_dir = tmp_media.path().join("movies");
        std::fs::create_dir_all(&movies_dir).unwrap();

        assert!(
            validate_non_root_non_system_path(
                movies_dir.to_str().unwrap(),
                Some(&data_dir),
                "path"
            )
            .is_ok()
        );
        assert!(validate_non_root_non_system_path("/media/movies", Some(&data_dir), "path").is_ok());
        assert!(
            validate_non_root_non_system_path(
                movies_dir.to_str().unwrap(),
                Some(Path::new("./data")),
                "path"
            )
            .is_ok()
        );
        assert!(validate_non_root_non_system_path(r"C:\media\movies", Some(&data_dir), "path").is_ok());
        assert!(validate_non_root_non_system_path(r"\\?\C:\media\movies", Some(&data_dir), "path").is_ok());

        for bad in [
            "",
            "relative/movies",
            "/media/../etc",
            "/media/mov\nies",
            "/",
            "///",
            r"C:\",
            "C:/",
            r"\\?\C:\",
            r"\\?\UNC\server",
            "/etc",
            "/etc/shadow",
            "/proc",
            "/proc/self/environ",
            "/sys",
            "/sys/kernel",
            "/dev",
            "/dev/null",
            "/bin",
            "/sbin",
            "/usr",
            "/boot",
            "/root",
        ] {
            assert!(
                validate_non_root_non_system_path(bad, Some(&data_dir), "path").is_err(),
                "expected '{bad}' to be rejected"
            );
        }

        assert!(
            validate_non_root_non_system_path(data_dir.to_str().unwrap(), Some(&data_dir), "path")
                .is_err()
        );
        assert!(
            validate_non_root_non_system_path(
                data_dir.join("backups").to_str().unwrap(),
                Some(&data_dir),
                "path"
            )
            .is_err()
        );
        assert!(
            validate_non_root_non_system_path(
                tmp_data.path().to_str().unwrap(),
                Some(&data_dir),
                "path"
            )
            .is_err()
        );

        #[cfg(unix)]
        {
            let link_dir = tmp_media.path().join("link_to_movies");
            std::os::unix::fs::symlink(&movies_dir, &link_dir).unwrap();
            assert!(reject_ancestor_symlinks(&link_dir).is_err());
            assert!(reject_ancestor_symlinks(&link_dir.join("nested/sub")).is_err());
            assert!(
                validate_non_root_non_system_path(
                    link_dir.to_str().unwrap(),
                    Some(&data_dir),
                    "path"
                )
                .is_err()
            );

            // Dangling symlink with trailing slash must NOT pop past the symlink.
            let dangling = tmp_media.path().join("dangling_bin");
            let missing_target = tmp_media.path().join("real_missing_dir");
            std::os::unix::fs::symlink(&missing_target, &dangling).unwrap();
            let dangling_slash = PathBuf::from(format!("{}/", dangling.display()));
            assert_eq!(
                super::super::canonicalize_best_effort(&dangling_slash),
                Some(std::fs::canonicalize(tmp_media.path()).unwrap().join("real_missing_dir"))
            );

            // `..` after a symlink must expand symlink target first.
            let real_sub = tmp_media.path().join("target_parent/sub");
            std::fs::create_dir_all(&real_sub).unwrap();
            let link_sub = tmp_media.path().join("link_to_sub");
            std::os::unix::fs::symlink(&real_sub, &link_sub).unwrap();
            assert_eq!(
                super::super::canonicalize_best_effort(&link_sub.join("../missing_leaf")),
                Some(
                    std::fs::canonicalize(tmp_media.path().join("target_parent"))
                        .unwrap()
                        .join("missing_leaf")
                )
            );

            // Regular file with trailing slash must be rejected as recycle_bin_path.
            let regular = movies_dir.join("Movie.mkv");
            std::fs::write(&regular, b"x").unwrap();
            let regular_slash = PathBuf::from(format!("{}/", regular.display()));
            assert!(validate_recycle_bin_path(&regular_slash).is_err());
        }
    }
}
