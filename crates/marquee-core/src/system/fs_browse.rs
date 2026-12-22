//! Host filesystem browsing and `cap-std` capability-confined file helpers for `SystemService`.
//!
//! Owns `FsEntryView`, `FsBrowseResult`, `SystemService::browse_fs`, filename validation, and
//! `cap_std::fs::Dir` confined regular-file open/read/remove primitives shared by `system::backups`
//! and `system::logs`. Does *not* own media library path rules (`media_fs::paths`).
//! Invariants: rejects control chars/`..`/symlinks, hides internal DB/secret files in `data_dir`.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::SystemService;
use crate::error::CoreError;

const MAX_FS_BROWSE_ENTRIES: usize = 2_000;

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
                    if trimmed.split(['/', '\\']).any(|seg| seg == "..") {
                        return Err(CoreError::validation(
                            "Path must not contain '..' segments",
                            Some("path"),
                        ));
                    }
                    let pb = PathBuf::from(trimmed);
                    if pb
                        .components()
                        .any(|c| matches!(c, std::path::Component::ParentDir))
                    {
                        return Err(CoreError::validation(
                            "Path must not contain '..' segments",
                            Some("path"),
                        ));
                    }
                    pb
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
            for item in rd.flatten() {
                let p = item.path();
                let Ok(meta) = std::fs::symlink_metadata(&p) else {
                    continue;
                };
                if meta.file_type().is_symlink() {
                    continue;
                }
                let is_dir = meta.is_dir();
                if !is_dir && !include_files {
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
        || trimmed.contains("..")
        || trimmed.starts_with('.')
    {
        return Err(CoreError::validation(
            "Invalid filename",
            Some("filename"),
        ));
    }
    Ok(trimmed.to_string())
}

/// Opens a capability-confined directory handle (`cap-std::fs::Dir`), refusing symlinked roots.
///
/// Operations through the returned [`cap_std::fs::Dir`] use Linux `openat2(RESOLVE_BENEATH)` or
/// component-wise `openat(..., O_NOFOLLOW)`, eliminating multi-component symlink/traversal races.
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
/// handle so neither the leaf nor any intermediate directory component can escape `dir`.
pub(super) fn open_confined_regular_file(
    dir: &Path,
    safe_filename: &str,
    label: &str,
) -> Result<std::fs::File, CoreError> {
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
    let cap_file = cap_dir.open(safe_filename).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            CoreError::NotFound(format!("{label} '{safe_filename}' not found"))
        } else {
            CoreError::validation(
                format!("{label} '{safe_filename}' cannot be opened safely: {e}"),
                Some("filename"),
            )
        }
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
