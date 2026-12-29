//! Local filesystem and remote-path safety validators for download clients and path mappings.
//!
//! Owns `validate_client_url{,_async}`, `validate_seed_relocate_path{,_async}`,
//! `validate_required_remote_path`, `validate_required_local_path{,_async}`, and system-dir/symlink
//! guards. Does *not* own HTTP URL checks (`validation::urls`) or DTO mapping (`validation::views`).
//! Invariants: blocks roots, symlinks, `data_dir` overlap, and protected system dirs including
//! `/lib`, `/lib64`, `/run`, and `/var/run`.

use std::path::{Component, Path, PathBuf};

use marquee_domain::DownloadClientType;
use marquee_integrations::downloads::client_capabilities;

use crate::error::CoreError;

use super::urls::validate_http_url_no_creds;

pub(crate) fn has_traversal_or_control(raw: &str) -> bool {
    raw.chars().any(char::is_control) || raw.split(['/', '\\']).any(|seg| seg == "..")
}

pub(crate) fn is_cross_platform_abs(raw: &str) -> bool {
    raw.starts_with('/')
        || raw.starts_with("\\\\")
        || (raw.len() >= 3
            && raw.as_bytes()[0].is_ascii_alphabetic()
            && raw.as_bytes()[1] == b':'
            && matches!(raw.as_bytes()[2], b'/' | b'\\'))
}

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

fn canonicalize_or_nearest_ancestor(path: &Path) -> Option<PathBuf> {
    if let Ok(c) = std::fs::canonicalize(path) {
        return Some(c);
    }
    let mut tail = Vec::new();
    let mut cur = path;
    loop {
        let name = cur.file_name()?;
        tail.push(name.to_os_string());
        cur = cur.parent()?;
        if let Ok(mut base) = std::fs::canonicalize(cur) {
            for seg in tail.into_iter().rev() {
                base.push(seg);
            }
            return Some(base);
        }
    }
}

fn is_windows_drive_root_str(raw: &str) -> bool {
    let b = raw.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        let rest = &raw[2..];
        return rest.bytes().all(|c| c == b'/' || c == b'\\');
    }
    false
}

fn is_forbidden_system_dir(norm: &Path) -> bool {
    const FORBIDDEN_SYSTEM_DIRS: &[&str] = &[
        "/etc", "/proc", "/sys", "/dev", "/bin", "/sbin", "/usr", "/boot", "/root", "/lib",
        "/lib64", "/run", "/var/run",
    ];
    FORBIDDEN_SYSTEM_DIRS
        .iter()
        .any(|prefix| norm == Path::new(prefix) || norm.starts_with(Path::new(prefix)))
}

fn has_symlink_in_path_or_ancestors(path: &Path) -> bool {
    if let Ok(meta) = std::fs::symlink_metadata(path)
        && meta.file_type().is_symlink()
    {
        return true;
    }
    for anc in path.ancestors().skip(1) {
        if anc.parent().is_none() {
            break;
        }
        if let Ok(meta) = std::fs::symlink_metadata(anc)
            && meta.file_type().is_symlink()
        {
            return true;
        }
    }
    false
}

fn validate_safe_local_dir(
    raw: &str,
    field: &str,
    data_dir: Option<&Path>,
) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > 512
        || has_traversal_or_control(trimmed)
        || is_windows_drive_root_str(trimmed)
        || !Path::new(trimmed).is_absolute()
    {
        return Err(CoreError::validation(
            format!(
                "{field} must be a valid absolute non-root local path up to 512 characters without '..'"
            ),
            Some(field),
        ));
    }

    let path = Path::new(trimmed);
    let norm = lexical_normalize_abs(path);
    if norm.parent().is_none() {
        return Err(CoreError::validation(
            format!("{field} cannot be a filesystem root"),
            Some(field),
        ));
    }
    if is_forbidden_system_dir(&norm) {
        return Err(CoreError::validation(
            format!("{field} cannot target a protected system directory"),
            Some(field),
        ));
    }
    if has_symlink_in_path_or_ancestors(path) {
        return Err(CoreError::validation(
            format!("{field} must not be or traverse a symbolic link"),
            Some(field),
        ));
    }

    let resolved = canonicalize_or_nearest_ancestor(path);
    if let Some(ref canon) = resolved {
        if canon.parent().is_none() {
            return Err(CoreError::validation(
                format!("{field} cannot resolve to a filesystem root"),
                Some(field),
            ));
        }
        if is_forbidden_system_dir(canon) {
            return Err(CoreError::validation(
                format!("{field} cannot resolve into a protected system directory"),
                Some(field),
            ));
        }
    }

    if let Some(dd) = data_dir {
        let dd_norm = lexical_normalize_abs(dd);
        let lexical_overlap =
            norm == dd_norm || norm.starts_with(&dd_norm) || dd_norm.starts_with(&norm);
        let dd_canon = canonicalize_or_nearest_ancestor(dd);
        let canon_overlap = matches!(
            (resolved.as_deref(), dd_canon.as_deref()),
            (Some(p), Some(d)) if p == d || p.starts_with(d) || d.starts_with(p)
        );
        if lexical_overlap || canon_overlap {
            return Err(CoreError::validation(
                format!(
                    "{field} cannot equal, be inside, or be an ancestor of Marquee's data directory"
                ),
                Some(field),
            ));
        }
    }

    Ok(trimmed.to_string())
}

#[cfg(test)]
pub(crate) fn validate_client_url(
    client_type: DownloadClientType,
    raw: &str,
    data_dir: Option<&Path>,
) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    if client_capabilities(client_type).uses_local_filesystem {
        return validate_safe_local_dir(trimmed, "base_url", data_dir);
    }
    validate_http_url_no_creds(trimmed, "base_url")
}

pub(crate) async fn validate_client_url_async(
    client_type: DownloadClientType,
    raw: &str,
    data_dir: Option<&Path>,
) -> Result<String, CoreError> {
    if client_capabilities(client_type).uses_local_filesystem {
        let raw_owned = raw.trim().to_string();
        let data_dir_owned = data_dir.map(Path::to_path_buf);
        return tokio::task::spawn_blocking(move || {
            validate_safe_local_dir(&raw_owned, "base_url", data_dir_owned.as_deref())
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("path validation task failed: {e}")))?;
    }
    validate_http_url_no_creds(raw.trim(), "base_url")
}

fn validate_remote_relocate_path(
    raw: &str,
    field: &str,
    data_dir: Option<&Path>,
) -> Result<String, CoreError> {
    let trimmed = validate_required_remote_path(raw, field)?;
    if is_windows_drive_root_str(&trimmed) {
        return Err(CoreError::validation(
            format!("{field} cannot be a filesystem root"),
            Some(field),
        ));
    }
    if trimmed.starts_with('/') {
        let norm = lexical_normalize_abs(Path::new(&trimmed));
        if norm.parent().is_none() {
            return Err(CoreError::validation(
                format!("{field} cannot be a filesystem root"),
                Some(field),
            ));
        }
        if is_forbidden_system_dir(&norm) {
            return Err(CoreError::validation(
                format!("{field} cannot target a protected system directory"),
                Some(field),
            ));
        }
        if let Some(dd) = data_dir {
            let dd_norm = lexical_normalize_abs(dd);
            if norm == dd_norm || norm.starts_with(&dd_norm) || dd_norm.starts_with(&norm) {
                return Err(CoreError::validation(
                    format!(
                        "{field} cannot equal, be inside, or be an ancestor of Marquee's data directory"
                    ),
                    Some(field),
                ));
            }
        }
    }
    Ok(trimmed)
}

pub(crate) fn validate_seed_relocate_path(
    client_type: DownloadClientType,
    raw: Option<&str>,
    data_dir: Option<&Path>,
) -> Result<Option<String>, CoreError> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let caps = client_capabilities(client_type);
    if caps.uses_local_filesystem {
        return validate_safe_local_dir(s, "seed_relocate_path", data_dir).map(Some);
    }
    if !caps.supports_relocate {
        let detail = match client_type {
            DownloadClientType::Rtorrent => {
                "seed_relocate_path is not supported for rTorrent clients (XML-RPC relocation is unavailable); configure your client's completed downloads folder instead"
            }
            DownloadClientType::Sabnzbd | DownloadClientType::Nzbget => {
                "seed_relocate_path is not supported for Usenet clients; configure your client's native Temporary and Completed Download Folders instead"
            }
            _ => "seed_relocate_path is not supported for this download client type",
        };
        return Err(CoreError::validation(detail, Some("seed_relocate_path")));
    }
    validate_remote_relocate_path(s, "seed_relocate_path", data_dir).map(Some)
}

pub(crate) async fn validate_seed_relocate_path_async(
    client_type: DownloadClientType,
    raw: Option<&str>,
    data_dir: Option<&Path>,
) -> Result<Option<String>, CoreError> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if client_capabilities(client_type).uses_local_filesystem {
        let s_owned = s.to_string();
        let data_dir_owned = data_dir.map(Path::to_path_buf);
        return tokio::task::spawn_blocking(move || {
            validate_safe_local_dir(
                &s_owned,
                "seed_relocate_path",
                data_dir_owned.as_deref(),
            )
            .map(Some)
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("path validation task failed: {e}")))?;
    }
    validate_seed_relocate_path(client_type, Some(s), data_dir)
}

pub(crate) fn validate_required_remote_path(raw: &str, field: &str) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > 512
        || has_traversal_or_control(trimmed)
        || !is_cross_platform_abs(trimmed)
    {
        return Err(CoreError::validation(
            format!("{field} must be a valid absolute path up to 512 characters without '..'"),
            Some(field),
        ));
    }
    Ok(trimmed.to_string())
}

#[cfg(test)]
pub(crate) fn validate_required_local_path(
    raw: &str,
    field: &str,
    data_dir: Option<&Path>,
) -> Result<String, CoreError> {
    validate_safe_local_dir(raw, field, data_dir)
}

pub(crate) async fn validate_required_local_path_async(
    raw: &str,
    field: &'static str,
    data_dir: Option<&Path>,
) -> Result<String, CoreError> {
    let raw_owned = raw.to_string();
    let data_dir_owned = data_dir.map(Path::to_path_buf);
    tokio::task::spawn_blocking(move || {
        validate_safe_local_dir(&raw_owned, field, data_dir_owned.as_deref())
    })
    .await
    .map_err(|e| CoreError::Internal(anyhow::anyhow!("path validation task failed: {e}")))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_path_validation_blocks_roots_system_dirs_symlinks_and_data_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let valid_dir = tmp.path().join("downloads");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&valid_dir).unwrap();

        assert!(
            validate_client_url(
                DownloadClientType::TorrentBlackhole,
                valid_dir.to_str().unwrap(),
                Some(&data_dir),
            )
            .is_ok()
        );
        assert!(
            validate_seed_relocate_path(
                DownloadClientType::TorrentBlackhole,
                Some(valid_dir.to_str().unwrap()),
                Some(&data_dir),
            )
            .is_ok()
        );
        assert!(
            validate_seed_relocate_path(
                DownloadClientType::Qbittorrent,
                Some(valid_dir.to_str().unwrap()),
                Some(&data_dir),
            )
            .is_ok()
        );
        assert!(
            validate_required_local_path(
                valid_dir.to_str().unwrap(),
                "local_path",
                Some(&data_dir),
            )
            .is_ok()
        );

        for bad in [
            "/",
            "C:\\",
            "C:/",
            "/etc",
            "/etc/cron.d",
            "/proc",
            "/proc/self",
            "/sys",
            "/dev",
            "/bin",
            "/sbin",
            "/usr",
            "/usr/local",
            "/boot",
            "/root",
            "/root/.ssh",
            "/lib",
            "/lib64",
            "/run",
            "/var/run",
        ] {
            assert!(
                validate_client_url(DownloadClientType::TorrentBlackhole, bad, Some(&data_dir))
                    .is_err(),
                "blackhole must reject {bad}"
            );
            assert!(
                validate_seed_relocate_path(
                    DownloadClientType::TorrentBlackhole,
                    Some(bad),
                    Some(&data_dir),
                )
                .is_err(),
                "blackhole seed_relocate_path must reject {bad}"
            );
            assert!(
                validate_seed_relocate_path(
                    DownloadClientType::Qbittorrent,
                    Some(bad),
                    Some(&data_dir),
                )
                .is_err(),
                "remote seed_relocate_path must reject {bad}"
            );
            assert!(
                validate_required_local_path(bad, "local_path", Some(&data_dir)).is_err(),
                "RPM local_path must reject {bad}"
            );
        }

        let inside_data = data_dir.join("backups");
        assert!(
            validate_client_url(
                DownloadClientType::TorrentBlackhole,
                data_dir.to_str().unwrap(),
                Some(&data_dir),
            )
            .is_err()
        );
        assert!(
            validate_seed_relocate_path(
                DownloadClientType::TorrentBlackhole,
                Some(inside_data.to_str().unwrap()),
                Some(&data_dir),
            )
            .is_err()
        );
        assert!(
            validate_seed_relocate_path(
                DownloadClientType::Qbittorrent,
                Some(inside_data.to_str().unwrap()),
                Some(&data_dir),
            )
            .is_err()
        );
        assert!(
            validate_required_local_path(
                tmp.path().to_str().unwrap(),
                "local_path",
                Some(&data_dir),
            )
            .is_err()
        );

        for unsupported in [
            DownloadClientType::Rtorrent,
            DownloadClientType::Sabnzbd,
            DownloadClientType::Nzbget,
        ] {
            assert!(
                validate_seed_relocate_path(unsupported, Some("/data/seeding"), Some(&data_dir))
                    .is_err()
            );
            assert!(validate_seed_relocate_path(unsupported, None, Some(&data_dir)).is_ok());
        }

        for supported in [
            DownloadClientType::Qbittorrent,
            DownloadClientType::Transmission,
            DownloadClientType::Deluge,
        ] {
            assert_eq!(
                validate_seed_relocate_path(
                    supported,
                    Some("/data/torrents/seeding/{category}"),
                    Some(&data_dir),
                )
                .unwrap(),
                Some("/data/torrents/seeding/{category}".to_string())
            );
            assert_eq!(
                validate_seed_relocate_path(
                    supported,
                    Some(r"D:\Seeding\{category}"),
                    Some(&data_dir),
                )
                .unwrap(),
                Some(r"D:\Seeding\{category}".to_string())
            );
        }

        #[cfg(unix)]
        {
            let link_path = tmp.path().join("link_to_downloads");
            std::os::unix::fs::symlink(&valid_dir, &link_path).unwrap();
            assert!(
                validate_client_url(
                    DownloadClientType::TorrentBlackhole,
                    link_path.to_str().unwrap(),
                    Some(&data_dir),
                )
                .is_err()
            );
            assert!(
                validate_seed_relocate_path(
                    DownloadClientType::TorrentBlackhole,
                    Some(link_path.to_str().unwrap()),
                    Some(&data_dir),
                )
                .is_err()
            );
            assert!(
                validate_seed_relocate_path(
                    DownloadClientType::Qbittorrent,
                    Some(link_path.to_str().unwrap()),
                    Some(&data_dir),
                )
                .is_ok()
            );
            let child_under_link = link_path.join("subdir");
            assert!(
                validate_required_local_path(
                    child_under_link.to_str().unwrap(),
                    "local_path",
                    Some(&data_dir),
                )
                .is_err()
            );
        }
    }
}
