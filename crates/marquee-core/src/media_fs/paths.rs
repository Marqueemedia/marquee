//! Filesystem path confinement, symlink rejection, system-path guards, and disk-space probes.
//!
//! Owns root/recycle-bin/data-dir boundary checks, `ensure_within_root`, `reject_ancestor_symlinks`,
//! target directory resolution, and `probe_disk_usage`. Does *not* transfer files (`media_fs::transfer`).
//! Invariants: rejects `..` traversal, symlinks, protected system prefixes, and `data_dir` overlap.

use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use crate::error::CoreError;

const FORBIDDEN_SYSTEM_PREFIXES: &[&str] = &[
    "/etc", "/proc", "/sys", "/dev", "/bin", "/sbin", "/usr", "/boot", "/root",
];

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
                    Err(e) if e.kind() == ErrorKind::NotFound => {
                        // Remaining deeper components do not exist on disk yet.
                        break;
                    }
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

/// Returns `true` if `candidate` equals or lies inside `data_dir`.
pub fn is_within_data_dir(candidate: &Path, data_dir: &Path) -> bool {
    if !candidate.is_absolute() {
        return false;
    }
    let Some(dd_norm) = normalize_absolute_or_cwd(data_dir) else {
        return false;
    };
    let c_norm = lexical_normalize_abs(candidate);
    if c_norm == dd_norm || c_norm.starts_with(&dd_norm) {
        return true;
    }
    if let (Some(c_canon), Some(dd_canon)) = (
        canonicalize_best_effort(&c_norm),
        canonicalize_best_effort(&dd_norm),
    ) && (c_canon == dd_canon || c_canon.starts_with(&dd_canon))
    {
        return true;
    }
    false
}

/// Returns `true` if `candidate` equals, lies inside, or is an ancestor of `data_dir`.
pub fn overlaps_data_dir(candidate: &Path, data_dir: &Path) -> bool {
    if !candidate.is_absolute() {
        return false;
    }
    let Some(dd_norm) = normalize_absolute_or_cwd(data_dir) else {
        return false;
    };
    let c_norm = lexical_normalize_abs(candidate);
    if c_norm == dd_norm || c_norm.starts_with(&dd_norm) || dd_norm.starts_with(&c_norm) {
        return true;
    }
    if let (Some(c_canon), Some(dd_canon)) = (
        canonicalize_best_effort(&c_norm),
        canonicalize_best_effort(&dd_norm),
    ) && (c_canon == dd_canon || c_canon.starts_with(&dd_canon) || dd_canon.starts_with(&c_canon))
    {
        return true;
    }
    false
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

    let bytes = clean.as_bytes();
    let is_windows_abs = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\');
    let is_unc = clean.starts_with("\\\\");
    let is_unix_abs = clean.starts_with('/')
        || Path::new(clean).components().next() == Some(Component::RootDir);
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
        let rest = &clean[3..];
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
        let seg_count = clean[2..]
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
    if is_forbidden_system_recycle_root(&norm) || is_forbidden_system_path(&norm) {
        return Err(CoreError::validation(
            format!(
                "recycle_bin_path '{}' cannot be a top-level system, protected, or mount directory; use a dedicated subdirectory",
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

pub fn validate_recycle_bin_path(bin_path: &Path) -> Result<(), CoreError> {
    validate_recycle_bin_path_with_data_dir(bin_path, None)
}

pub fn validate_recycle_bin_path_with_data_dir(
    bin_path: &Path,
    data_dir: Option<&Path>,
) -> Result<(), CoreError> {
    validate_recycle_bin_path_syntax(bin_path)?;
    reject_ancestor_symlinks_for_field(bin_path, "recycle_bin_path")?;
    if let Some(dd) = data_dir
        && overlaps_data_dir(bin_path, dd)
    {
        return Err(CoreError::validation(
            format!(
                "recycle_bin_path '{}' cannot equal, be inside, or be an ancestor of Marquee's data directory",
                bin_path.display()
            ),
            Some("recycle_bin_path"),
        ));
    }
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

pub async fn validate_recycle_bin_path_async(bin_path: &Path) -> Result<(), CoreError> {
    validate_recycle_bin_path_async_with_data_dir(bin_path, None).await
}

pub async fn validate_recycle_bin_path_async_with_data_dir(
    bin_path: &Path,
    data_dir: Option<&Path>,
) -> Result<(), CoreError> {
    validate_recycle_bin_path_syntax(bin_path)?;
    let check_path = bin_path.to_path_buf();
    let data_dir_owned = data_dir.map(Path::to_path_buf);
    tokio::task::spawn_blocking(move || {
        reject_ancestor_symlinks_for_field(&check_path, "recycle_bin_path")?;
        if let Some(ref dd) = data_dir_owned
            && overlaps_data_dir(&check_path, dd)
        {
            return Err(CoreError::validation(
                format!(
                    "recycle_bin_path '{}' cannot equal, be inside, or be an ancestor of Marquee's data directory",
                    check_path.display()
                ),
                Some("recycle_bin_path"),
            ));
        }
        Ok(())
    })
    .await
    .map_err(|e| CoreError::Internal(anyhow::anyhow!("recycle_bin symlink check panicked: {e}")))??;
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

pub fn is_ignored_dir_name(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.starts_with('.') {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "@eadir"
            | "@recycle"
            | "@recently-snapshot"
            | "@transcode"
            | "@__thumb"
            | "@tmp"
            | "@sharesnap"
            | "~snapshot"
            | "#recycle"
            | "$recycle.bin"
            | "lost+found"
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

pub fn is_probable_sample_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let stem = lower
        .rsplit_once('.')
        .map(|(s, _)| s)
        .unwrap_or(&lower);
    stem == "sample"
        || stem.ends_with(".sample")
        || stem.ends_with("-sample")
        || stem.ends_with("_sample")
        || stem.ends_with(" sample")
        || stem.starts_with("sample.")
        || stem.starts_with("sample-")
        || stem.starts_with("sample_")
}

/// Returns `true` for scene sample videos and Plex/Jellyfin inline extra files
/// (e.g. `Movie (2024)-trailer.mkv`, `Movie (2024) - featurette.mkv`, `trailer.mkv`).
pub fn is_ignored_video_extra_filename(name: &str) -> bool {
    if is_probable_sample_filename(name) {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    let stem = lower
        .rsplit_once('.')
        .map(|(s, _)| s)
        .unwrap_or(&lower)
        .trim();
    if stem == "trailer" {
        return true;
    }
    const EXTRA_SUFFIXES: &[&str] = &[
        "-behindthescenes",
        "-deleted",
        "-featurette",
        "-interview",
        "-scene",
        "-short",
        "-trailer",
        "-other",
        " - behindthescenes",
        " - deleted",
        " - featurette",
        " - interview",
        " - scene",
        " - short",
        " - trailer",
        " - other",
    ];
    EXTRA_SUFFIXES.iter().any(|suffix| stem.ends_with(suffix))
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
        for forbidden in [
            "/media", "/tmp", "/home", "/etc", "/var", "/mnt", "/share", "/volumes", "/Volumes",
            "/",
        ] {
            assert!(
                validate_recycle_bin_path(Path::new(forbidden)).is_err(),
                "expected system dir '{forbidden}' to be rejected"
            );
        }
        // Dedicated subdirectories under NAS mount roots are allowed.
        assert!(validate_recycle_bin_path(Path::new("/share/media/.recycle")).is_ok());
        assert!(validate_recycle_bin_path(Path::new("/volumes/media/.recycle")).is_ok());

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

    #[test]
    fn validate_non_root_non_system_path_enforces_boundaries_and_data_dir() {
        let tmp_data = tempfile::tempdir().unwrap();
        let data_dir = tmp_data.path().join("data");
        std::fs::create_dir_all(data_dir.join("backups")).unwrap();

        let tmp_media = tempfile::tempdir().unwrap();
        let movies_dir = tmp_media.path().join("movies");
        std::fs::create_dir_all(&movies_dir).unwrap();

        // Allowed valid paths
        assert!(
            validate_non_root_non_system_path(
                movies_dir.to_str().unwrap(),
                Some(&data_dir),
                "path"
            )
            .is_ok()
        );
        assert!(
            validate_non_root_non_system_path("/media/movies", Some(&data_dir), "path").is_ok()
        );
        assert!(
            validate_non_root_non_system_path(
                movies_dir.to_str().unwrap(),
                Some(Path::new("./data")),
                "path"
            )
            .is_ok()
        );
        assert!(
            validate_non_root_non_system_path(r"C:\media\movies", Some(&data_dir), "path").is_ok()
        );

        // Rejected roots, relative, traversal, control chars, system dirs
        for bad in [
            "",
            "relative/movies",
            "/media/../etc",
            "/media/mov\nies",
            "/",
            "///",
            r"C:\",
            "C:/",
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

        // Rejected data_dir itself, inside data_dir, and ancestor of data_dir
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

        // Symlinked leaf and ancestor rejection (Unix)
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
            assert!(
                validate_non_root_non_system_path(
                    link_dir.join("nested").to_str().unwrap(),
                    Some(&data_dir),
                    "path"
                )
                .is_err()
            );
        }
    }

    #[test]
    fn is_ignored_dir_name_skips_nas_and_linux_system_directories() {
        for ignored in [
            "@eaDir",
            "@Recycle",
            "@recycle",
            "@Recently-Snapshot",
            "@transcode",
            "@__thumb",
            "@TMP",
            "@sharesnap",
            "~snapshot",
            "~SNAPSHOT",
            "#recycle",
            "$RECYCLE.BIN",
            "lost+found",
            "LOST+FOUND",
            ".Trash-1000",
        ] {
            assert!(
                is_ignored_dir_name(ignored),
                "expected '{ignored}' to be ignored"
            );
        }

        for keep in ["Season 01", "Movies", "Anime", "Lost (2004)"] {
            assert!(
                !is_ignored_dir_name(keep),
                "expected media dir '{keep}' not to be ignored"
            );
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

    #[test]
    fn ignored_video_extra_filename_matches_samples_and_inline_extras_only() {
        for ignored in [
            "Movie (2024)-trailer.mkv",
            "Movie (2024) - featurette.mkv",
            "Movie (2024)-behindthescenes.mp4",
            "Movie (2024)-deleted.mkv",
            "Movie (2024)-interview.mkv",
            "Movie (2024)-scene.mkv",
            "Movie (2024)-short.mkv",
            "Movie (2024)-other.mkv",
            "trailer.mkv",
            "movie-sample.mkv",
            "sample.mkv",
            "Movie.2024.1080p.SAMPLE.mkv",
        ] {
            assert!(
                is_ignored_video_extra_filename(ignored),
                "expected '{ignored}' to be ignored as sample/extra"
            );
        }

        for keep in [
            "The Interview (2014).mkv",
            "Short Term 12 (2013).mkv",
            "Trailer Park Boys S01E01.mkv",
            "The.Sample.Movie.2025.mkv",
            "Dune (2021) - 1080p.mkv",
        ] {
            assert!(
                !is_ignored_video_extra_filename(keep),
                "expected '{keep}' not to be ignored as sample/extra"
            );
        }
    }
}
