use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use crate::error::CoreError;

fn lexical_normalize_abs(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn is_forbidden_system_recycle_root(norm: &Path) -> bool {
    let s = norm.to_string_lossy();
    let trimmed = s.trim_end_matches('/');
    matches!(
        trimmed,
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
            | "/srv"
            | "/sys"
            | "/tmp"
            | "/usr"
            | "/var"
    )
}

fn validate_recycle_bin_path_syntax(bin_path: &Path) -> Result<(), CoreError> {
    let raw = bin_path.to_string_lossy();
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
    if is_forbidden_system_recycle_root(&norm) {
        return Err(CoreError::validation(
            format!(
                "recycle_bin_path '{}' cannot be a top-level system or mount directory; use a dedicated subdirectory",
                bin_path.display()
            ),
            Some("recycle_bin_path"),
        ));
    }
    Ok(())
}

fn check_recycle_bin_disjoint_pair(
    bin_norm: &Path,
    root_norm: &Path,
    bin_canon: Option<&Path>,
    root_canon: Option<&Path>,
    field: &str,
) -> Result<(), CoreError> {
    let lexical_conflict = bin_norm == root_norm || root_norm.starts_with(bin_norm);
    let canon_conflict = matches!(
        (bin_canon, root_canon),
        (Some(bc), Some(rc)) if bc == rc || rc.starts_with(bc)
    );
    if lexical_conflict || canon_conflict {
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

/// Ensures `bin_path` is neither equal to nor an ancestor of `root_path` (sync version).
pub fn ensure_recycle_bin_disjoint_from_root(
    bin_path: &Path,
    root_path: &Path,
    field: &str,
) -> Result<(), CoreError> {
    let bin_norm = lexical_normalize_abs(bin_path);
    let root_norm = lexical_normalize_abs(root_path);
    let bin_canon = std::fs::canonicalize(bin_path).ok();
    let root_canon = std::fs::canonicalize(root_path).ok();
    check_recycle_bin_disjoint_pair(
        &bin_norm,
        &root_norm,
        bin_canon.as_deref(),
        root_canon.as_deref(),
        field,
    )
}

/// Ensures `bin_path` is neither equal to nor an ancestor of `root_path` (async version).
pub async fn ensure_recycle_bin_disjoint_from_root_async(
    bin_path: &Path,
    root_path: &Path,
    field: &str,
) -> Result<(), CoreError> {
    let bin_norm = lexical_normalize_abs(bin_path);
    let root_norm = lexical_normalize_abs(root_path);
    let bin_canon = tokio::fs::canonicalize(bin_path).await.ok();
    let root_canon = tokio::fs::canonicalize(root_path).await.ok();
    check_recycle_bin_disjoint_pair(
        &bin_norm,
        &root_norm,
        bin_canon.as_deref(),
        root_canon.as_deref(),
        field,
    )
}

pub(super) fn validate_recycle_bin_path(bin_path: &Path) -> Result<(), CoreError> {
    validate_recycle_bin_path_syntax(bin_path)?;
    if let Ok(meta) = std::fs::symlink_metadata(bin_path) {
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
    Ok(())
}

pub(super) async fn validate_recycle_bin_path_async(bin_path: &Path) -> Result<(), CoreError> {
    validate_recycle_bin_path_syntax(bin_path)?;
    if let Ok(meta) = tokio::fs::symlink_metadata(bin_path).await {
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
    Ok(())
}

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

fn probe_available_disk_bytes(path: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        let mut cur = path.to_path_buf();
        while !cur.exists() {
            if !cur.pop() {
                return None;
            }
        }
        let output = std::process::Command::new("df")
            .arg("-Pk")
            .arg("--")
            .arg(&cur)
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let data_line = stdout.lines().nth(1)?;
        let cols: Vec<&str> = data_line.split_whitespace().collect();
        let cap_idx = cols
            .iter()
            .position(|c| c.ends_with('%') && c[..c.len() - 1].parse::<u64>().is_ok())?;
        if cap_idx < 3 {
            return None;
        }
        let avail_kb = cols[cap_idx - 1].parse::<u64>().ok()?;
        Some(avail_kb.saturating_mul(1024))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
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

pub fn is_ignored_dir_name(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.starts_with('.') {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "@eadir"
            | "#recycle"
            | "$recycle.bin"
            | "system volume information"
            | "bdmv"
            | "certificate"
            | "video_ts"
            | "audio_ts"
            | "extras"
            | "featurettes"
            | "behind the scenes"
            | "deleted scenes"
            | "interviews"
            | "scenes"
            | "shorts"
            | "trailers"
            | "sample"
            | "samples"
    )
}

fn canonicalize_best_effort(path: &Path) -> Option<PathBuf> {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return Some(canon);
    }
    let mut existing = path.to_path_buf();
    let mut tail = Vec::new();
    while !existing.exists() {
        let name = existing.file_name()?.to_os_string();
        tail.push(name);
        if !existing.pop() {
            return None;
        }
    }
    let mut resolved = std::fs::canonicalize(&existing).ok()?;
    for part in tail.into_iter().rev() {
        resolved.push(part);
    }
    Some(resolved)
}

pub fn is_within_recycle_bin(candidate: &Path, recycle_bin: Option<&Path>) -> bool {
    let Some(bin) = recycle_bin else {
        return false;
    };
    if candidate == bin {
        return true;
    }
    if let (Some(c_canon), Some(b_canon)) = (
        canonicalize_best_effort(candidate),
        canonicalize_best_effort(bin),
    ) {
        return c_canon.starts_with(&b_canon);
    }
    candidate.starts_with(bin)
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
    fn recycle_bin_rejects_system_dirs_and_root_ancestors() {
        for forbidden in ["/media", "/tmp", "/home", "/etc", "/var", "/mnt", "/"] {
            assert!(
                validate_recycle_bin_path(Path::new(forbidden)).is_err(),
                "expected system dir '{forbidden}' to be rejected"
            );
        }

        let tmp = tempfile::tempdir().unwrap();
        let media = tmp.path().join("media");
        let movies = media.join("movies");
        let bin_sibling = media.join(".recycle");
        std::fs::create_dir_all(&movies).unwrap();
        std::fs::create_dir_all(&bin_sibling).unwrap();

        // Equal to or ancestor of root folder must be rejected.
        assert!(ensure_recycle_bin_disjoint_from_root(&movies, &movies, "recycle_bin_path").is_err());
        assert!(ensure_recycle_bin_disjoint_from_root(&media, &movies, "recycle_bin_path").is_err());
        // Sibling dedicated subdirectory is allowed.
        assert!(ensure_recycle_bin_disjoint_from_root(&bin_sibling, &movies, "recycle_bin_path").is_ok());
    }
}
