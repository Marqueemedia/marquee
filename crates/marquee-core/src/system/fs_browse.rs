//! Host filesystem browsing and `cap-std` capability-confined file helpers for `SystemService`.
//!
//! Owns `FsEntryView`, `FsBrowseResult`, `SystemService::browse_fs`, filename validation, and
//! `cap_std::fs::Dir` confined regular-file open/read/remove primitives shared by `system::backups`
//! and `system::logs`. Does *not* own media library path rules (`media_fs::paths`).
//! Invariants: requires absolute non-UNC paths, caps directory scan volume, opens regular files
//! with `O_NOFOLLOW | O_NONBLOCK` + post-open `fstat`, and hides internal DB/secret files.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::SystemService;
use crate::error::CoreError;

const MAX_FS_BROWSE_ENTRIES: usize = 2_000;
const MAX_FS_SCAN_ENTRIES: usize = 10_000;
const MAX_FS_PATH_LEN: usize = 4_096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsEntryKind {
    Folder,
    File,
}

fn validate_fs_browse_path(raw: &str, max_len: usize) -> Result<PathBuf, CoreError> {
    if raw.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "Path must not contain control characters",
            Some("path"),
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CoreError::validation(
            "Path must not be empty",
            Some("path"),
        ));
    }
    if trimmed.chars().count() > max_len {
        return Err(CoreError::validation(
            format!("Path must not exceed {max_len} characters"),
            Some("path"),
        ));
    }
    if trimmed.starts_with("\\\\") || trimmed.starts_with("//") {
        return Err(CoreError::validation(
            "UNC and device-namespace paths are not permitted",
            Some("path"),
        ));
    }
    if trimmed.split(['/', '\\']).any(|seg| seg == "..") {
        return Err(CoreError::validation(
            "Path must not contain '..' segments",
            Some("path"),
        ));
    }
    let pb = PathBuf::from(trimmed);
    if !pb.is_absolute()
        || pb
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(CoreError::validation(
            "Path must be absolute without '..' segments",
            Some("path"),
        ));
    }
    Ok(pb)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FsEntryView {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size_bytes: Option<u64>,
    pub modified_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FsBrowseResult {
    pub path: String,
    pub parent: Option<String>,
    pub entries: Vec<FsEntryView>,
}

impl SystemService {
    /// Inspects whether `raw_path` refers to a regular file or directory without following
    /// symlinks, hiding internal `data_dir` files and sanitizing OS errors.
    pub async fn inspect_fs_type(&self, raw_path: &str) -> Result<FsEntryKind, CoreError> {
        let parsed = validate_fs_browse_path(raw_path, MAX_FS_PATH_LEN)?;
        // Trim trailing non-root separators so POSIX `symlink_metadata` does not follow a
        // trailing symlink (e.g., `/dir/link_to_dir/`).
        let target = {
            let s = parsed.to_string_lossy();
            let trimmed = s.trim_end_matches(['/', '\\']);
            if trimmed.is_empty() {
                parsed
            } else {
                PathBuf::from(trimmed)
            }
        };
        let data_dir = self.data_dir.clone();
        tokio::task::spawn_blocking(move || {
            let meta = match std::fs::symlink_metadata(&target) {
                Ok(m) => m,
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                    ) =>
                {
                    return Err(CoreError::NotFound("Path not found".to_string()));
                }
                Err(_) => {
                    return Err(CoreError::validation(
                        "Cannot access requested path",
                        Some("path"),
                    ));
                }
            };
            let ft = meta.file_type();
            if ft.is_symlink() || (!ft.is_dir() && !ft.is_file()) {
                return Err(CoreError::NotFound("Path not found".to_string()));
            }
            if !ft.is_dir() {
                let canonical_data_dir = std::fs::canonicalize(&data_dir).ok();
                let canonical_parent = target.parent().and_then(|p| std::fs::canonicalize(p).ok());
                let in_data_dir = target.starts_with(&data_dir)
                    || canonical_data_dir.as_deref().is_some_and(|dd| {
                        canonical_parent
                            .as_deref()
                            .is_some_and(|cp| cp.starts_with(dd))
                    });
                if in_data_dir
                    && target
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(is_hidden_data_dir_file)
                {
                    return Err(CoreError::NotFound("Path not found".to_string()));
                }
            }
            Ok(if ft.is_dir() {
                FsEntryKind::Folder
            } else {
                FsEntryKind::File
            })
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("inspect_fs_type task join failed: {e}")))?
    }

    pub async fn browse_fs(
        &self,
        path: Option<&str>,
        include_files: bool,
    ) -> Result<FsBrowseResult, CoreError> {
        let target = match path {
            Some(raw) => {
                if raw.chars().any(char::is_control) {
                    return Err(CoreError::validation(
                        "Path must not contain control characters",
                        Some("path"),
                    ));
                }
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    if cfg!(windows) {
                        PathBuf::from("C:\\")
                    } else {
                        PathBuf::from("/")
                    }
                } else {
                    validate_fs_browse_path(trimmed, MAX_FS_PATH_LEN)?
                }
            }
            None => {
                if cfg!(windows) {
                    PathBuf::from("C:\\")
                } else {
                    PathBuf::from("/")
                }
            }
        };

        let data_dir = self.data_dir.clone();
        tokio::task::spawn_blocking(move || {
            let canonical = std::fs::canonicalize(&target).map_err(|e| {
                CoreError::validation(
                    format!("Cannot access path '{}': {e}", target.display()),
                    Some("path"),
                )
            })?;
            if !canonical.is_dir() {
                return Err(CoreError::validation(
                    format!("Path '{}' is not a directory", canonical.display()),
                    Some("path"),
                ));
            }
            let canonical_data_dir = std::fs::canonicalize(&data_dir).ok();
            let in_data_dir = canonical_data_dir
                .as_deref()
                .is_some_and(|dd| canonical.starts_with(dd))
                || canonical.starts_with(&data_dir);

            let parent = canonical
                .parent()
                .map(|p| p.to_string_lossy().to_string());
            let mut entries = Vec::new();
            let rd = std::fs::read_dir(&canonical).map_err(|e| {
                CoreError::validation(
                    format!("Cannot read directory '{}': {e}", canonical.display()),
                    Some("path"),
                )
            })?;
            for (scanned, item) in rd.flatten().enumerate() {
                if scanned >= MAX_FS_SCAN_ENTRIES {
                    break;
                }
                let p = item.path();
                let Ok(meta) = std::fs::symlink_metadata(&p) else {
                    continue;
                };
                let ft = meta.file_type();
                if ft.is_symlink() {
                    continue;
                }
                let is_dir = ft.is_dir();
                if !is_dir && (!include_files || !ft.is_file()) {
                    continue;
                }
                let name = item.file_name().to_string_lossy().to_string();
                if !is_dir && in_data_dir && is_hidden_data_dir_file(&name) {
                    continue;
                }
                let modified_at = meta.modified().ok().map(DateTime::<Utc>::from);
                entries.push(FsEntryView {
                    name,
                    path: p.to_string_lossy().to_string(),
                    is_dir,
                    size_bytes: (!is_dir).then_some(meta.len()),
                    modified_at,
                });
            }
            entries.sort_by(|a, b| {
                b.is_dir
                    .cmp(&a.is_dir)
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            });
            entries.truncate(MAX_FS_BROWSE_ENTRIES);
            Ok(FsBrowseResult {
                path: canonical.to_string_lossy().to_string(),
                parent,
                entries,
            })
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("browse_fs task join failed: {e}")))?
    }
}

fn is_hidden_data_dir_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with(".secret.key")
        || lower.starts_with(".marquee-db-restore.")
        || lower.starts_with(".marquee-db-restore-meta.")
        || matches!(
            lower.as_str(),
            "secret.key"
                | "marquee.sqlite"
                | "marquee.sqlite-wal"
                | "marquee.sqlite-shm"
                | "marquee.sqlite-journal"
                | "marquee.db"
                | "marquee.db-wal"
                | "marquee.db-shm"
                | "marquee.db-journal"
        )
}

fn is_windows_reserved_stem(filename: &str) -> bool {
    let stem = filename
        .split('.')
        .next()
        .unwrap_or("")
        .to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

pub(super) fn validate_safe_filename(filename: &str) -> Result<String, CoreError> {
    if filename.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "Invalid filename",
            Some("filename"),
        ));
    }
    let trimmed = filename.trim();
    if trimmed.is_empty()
        || trimmed != filename
        || trimmed.len() > 200
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains(':')
        || trimmed.contains("..")
        || trimmed.starts_with('.')
        || is_windows_reserved_stem(trimmed)
    {
        return Err(CoreError::validation(
            "Invalid filename",
            Some("filename"),
        ));
    }
    Ok(trimmed.to_string())
}

/// Opens a capability-confined directory handle (`cap-std::fs::Dir`), refusing symlinked roots.
pub(super) fn open_confined_dir(
    dir: &Path,
    label: &str,
) -> Result<cap_std::fs::Dir, CoreError> {
    if let Ok(meta) = std::fs::symlink_metadata(dir)
        && meta.file_type().is_symlink()
    {
        return Err(CoreError::validation(
            format!("{label} directory must not be a symbolic link"),
            Some("path"),
        ));
    }
    cap_std::fs::Dir::open_ambient_dir(dir, cap_std::ambient_authority()).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            CoreError::NotFound(format!("{label} directory not found"))
        } else {
            CoreError::Internal(anyhow::anyhow!(
                "Failed opening {label} directory '{}': {e}",
                dir.display()
            ))
        }
    })
}

/// Opens a regular non-symlink file inside `dir` using a capability-confined [`cap_std::fs::Dir`]
/// handle with `O_NOFOLLOW | O_NONBLOCK` on Unix so intra-directory symlink swaps cannot be
/// followed and FIFO swaps cannot block a worker thread.
pub(super) fn open_confined_regular_file(
    dir: &Path,
    safe_filename: &str,
    label: &str,
) -> Result<std::fs::File, CoreError> {
    let cap_dir = open_confined_dir(dir, label)?;
    let mut opts = cap_std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt as _;
        let flags = rustix::fs::OFlags::NOFOLLOW.bits() | rustix::fs::OFlags::NONBLOCK.bits();
        opts.custom_flags(flags as i32);
    }
    let cap_file = cap_dir.open_with(safe_filename, &opts).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            return CoreError::NotFound(format!("{label} '{safe_filename}' not found"));
        }
        #[cfg(unix)]
        if e.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) {
            return CoreError::validation(
                format!("{label} '{safe_filename}' must be a regular non-symlink file"),
                Some("filename"),
            );
        }
        CoreError::validation(
            format!("{label} '{safe_filename}' cannot be opened safely: {e}"),
            Some("filename"),
        )
    })?;
    let std_file = cap_file.into_std();
    let fd_meta = std_file.metadata().map_err(|e| {
        CoreError::Internal(anyhow::anyhow!(
            "Failed stating {label} '{safe_filename}': {e}"
        ))
    })?;
    if !fd_meta.file_type().is_file() {
        return Err(CoreError::validation(
            format!("{label} '{safe_filename}' must be a regular non-symlink file"),
            Some("filename"),
        ));
    }
    Ok(std_file)
}

/// Removes a regular non-symlink file inside `dir` via a capability-confined [`cap_std::fs::Dir`]
/// handle (`unlinkat` relative to the open directory FD).
pub(super) fn remove_confined_regular_file(
    dir: &Path,
    safe_filename: &str,
    label: &str,
) -> Result<(), CoreError> {
    let cap_dir = open_confined_dir(dir, label)?;
    let sym_meta = match cap_dir.symlink_metadata(safe_filename) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(CoreError::NotFound(format!(
                "{label} '{safe_filename}' not found"
            )));
        }
        Err(e) => {
            return Err(CoreError::Internal(anyhow::anyhow!(
                "Failed inspecting {label} '{safe_filename}': {e}"
            )));
        }
    };
    if sym_meta.file_type().is_symlink() || !sym_meta.file_type().is_file() {
        return Err(CoreError::validation(
            format!("{label} '{safe_filename}' must be a regular non-symlink file"),
            Some("filename"),
        ));
    }
    cap_dir.remove_file(safe_filename).map_err(|e| {
        CoreError::Internal(anyhow::anyhow!(
            "Failed deleting {label} '{safe_filename}': {e}"
        ))
    })
}

/// Strictly bounded regular-file read from a capability-confined directory that avoids TOCTOU
/// path-escape races and memory exhaustion if a file grows after stat.
pub(super) fn read_confined_file_bounded(
    dir: &Path,
    safe_filename: &str,
    max_bytes: u64,
    label: &str,
) -> Result<Vec<u8>, CoreError> {
    use std::io::Read;

    let file = open_confined_regular_file(dir, safe_filename, label)?;
    let meta = file.metadata().map_err(|e| {
        CoreError::Internal(anyhow::anyhow!(
            "Failed stating {label} '{safe_filename}': {e}"
        ))
    })?;
    if meta.len() > max_bytes {
        return Err(CoreError::validation(
            format!("{label} exceeds maximum allowed size ({max_bytes} bytes)"),
            Some("filename"),
        ));
    }
    let mut buf = Vec::with_capacity(meta.len().min(max_bytes) as usize);
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "Failed reading {label} '{safe_filename}': {e}"
            ))
        })?;
    if buf.len() as u64 > max_bytes {
        return Err(CoreError::validation(
            format!("{label} exceeds maximum allowed size ({max_bytes} bytes)"),
            Some("filename"),
        ));
    }
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::Utc;
    use marquee_integrations::http::HttpClientFactory;
    use tempfile::TempDir;

    use super::*;
    use crate::config_store::ConfigStore;
    use crate::crypto::SecretKeySource;
    use crate::settings::SettingsService;

    #[test]
    fn validate_safe_filename_blocks_colon_and_reserved_names() {
        assert_eq!(validate_safe_filename("marquee.log").unwrap(), "marquee.log");
        assert!(validate_safe_filename("foo:bar.log").is_err());
        assert!(validate_safe_filename("CON.log").is_err());
        assert!(validate_safe_filename("nul").is_err());
        assert!(validate_safe_filename("LPT1.txt").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn open_confined_regular_file_rejects_symlink_via_nofollow() {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("target.log");
        std::fs::write(&target, b"hello").unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join("link.log")).unwrap();
        let err = open_confined_regular_file(dir.path(), "link.log", "Log file").unwrap_err();
        assert!(matches!(err, CoreError::Validation { .. }));
    }

    #[tokio::test]
    async fn browse_fs_rejects_traversal_relative_unc_and_hides_internal_files() {
        let dir = TempDir::new().unwrap();
        let data_dir = dir.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let outside_dir = dir.path().join("outside");
        std::fs::create_dir_all(&outside_dir).unwrap();

        for name in [
            "secret.key",
            "marquee.db",
            "marquee.db-wal",
            "marquee.db-shm",
            "visible.txt",
        ] {
            std::fs::write(data_dir.join(name), b"test").unwrap();
        }
        std::fs::create_dir_all(data_dir.join("media")).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside_dir, data_dir.join("escape_link")).unwrap();
            std::os::unix::fs::symlink(data_dir.join("visible.txt"), data_dir.join("file_link"))
                .unwrap();
        }

        let db_path = dir.path().join("browse_fs.sqlite");
        let url = format!("sqlite://{}?mode=rwc", db_path.display());
        let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
        let key = Arc::new(crate::crypto::SecretKey::ephemeral_for_tests());
        let cfg = ConfigStore::new(pools.clone(), key);
        let settings = SettingsService::new(cfg.clone(), HttpClientFactory::new_default());
        let sys = SystemService::new(
            pools,
            cfg,
            settings,
            Utc::now(),
            SecretKeySource::Ephemeral,
            data_dir.clone(),
        );

        assert!(sys.browse_fs(Some("/tmp\0bad"), false).await.is_err());
        assert!(sys.browse_fs(Some("/tmp\nbad"), false).await.is_err());
        assert!(sys.browse_fs(Some("relative/path"), false).await.is_err());
        assert!(sys.browse_fs(Some("//server/share"), false).await.is_err());
        assert!(sys.browse_fs(Some("\\\\server\\share"), false).await.is_err());
        let traversal = format!("{}/../outside", data_dir.display());
        assert!(sys.browse_fs(Some(&traversal), false).await.is_err());
        assert!(sys.browse_fs(Some("..\\outside"), false).await.is_err());

        let res = sys
            .browse_fs(Some(&data_dir.to_string_lossy()), true)
            .await
            .unwrap();
        let names: Vec<&str> = res.entries.iter().map(|e| e.name.as_str()).collect();
        assert!(names.contains(&"media"));
        assert!(names.contains(&"visible.txt"));
        for hidden in ["secret.key", "marquee.db", "marquee.db-wal", "marquee.db-shm"] {
            assert!(!names.contains(&hidden));
        }
        #[cfg(unix)]
        {
            assert!(!names.contains(&"escape_link"));
            assert!(!names.contains(&"file_link"));
        }
    }
}
