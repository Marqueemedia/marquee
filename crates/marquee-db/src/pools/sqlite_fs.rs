//! SQLite filesystem path/URL parsing, `0600` permission hardening, and network-FS detection.
//!
//! Owns `sqlite_url_for_path`, `sqlite_path_from_url`, `ensure_sqlite_parent_dir`,
//! `precreate_sqlite_file_0600`, `tighten_sqlite_sidecar_files_0600`, and Linux
//! `/proc/self/mountinfo` + `statfs(2)` network-FS detection for SQLite WAL safety warnings.
//! Does *not* own connection pools or transactions (`pools/mod.rs`).

use std::path::Path;

use anyhow::{Context, Result, bail};

pub(super) fn strip_ascii_prefix<'a>(input: &'a str, prefix: &str) -> Option<&'a str> {
    if input
        .as_bytes()
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
    {
        Some(&input[prefix.len()..])
    } else {
        None
    }
}

pub(super) fn unescape_mountinfo_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && bytes[i + 1].is_ascii_digit()
            && bytes[i + 2].is_ascii_digit()
            && bytes[i + 3].is_ascii_digit()
            && let (Some(d1), Some(d2), Some(d3)) = (
                (bytes[i + 1] as char).to_digit(8),
                (bytes[i + 2] as char).to_digit(8),
                (bytes[i + 3] as char).to_digit(8),
            )
        {
            let val = (d1 << 6) | (d2 << 3) | d3;
            if val <= 0xff {
                out.push(val as u8);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| raw.to_string())
}

pub(super) fn is_network_or_remote_fs_type(fs_type: &str) -> bool {
    let lower = fs_type.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "nfs"
            | "nfs4"
            | "cifs"
            | "smb"
            | "smb3"
            | "smbfs"
            | "fuse.sshfs"
            | "fuse.rclone"
            | "fuse.s3fs"
            | "fuse.gcsfuse"
            | "fuse.glusterfs"
            | "fuse.ceph"
            | "ceph"
            | "glusterfs"
            | "davfs"
            | "fuse.davfs"
            | "9p"
    )
}

pub(super) fn detect_network_fs_from_mountinfo(mountinfo: &str, target: &Path) -> Option<String> {
    let mut best_len: usize = 0;
    let mut best_fs: Option<String> = None;

    for line in mountinfo.lines() {
        let Some((left, right)) = line.split_once(" - ") else {
            continue;
        };
        let mut left_fields = left.split(' ');
        // mountinfo fields: 0:mount_id 1:parent_id 2:major:minor 3:root 4:mount_point
        let Some(raw_mount_point) = left_fields.nth(4) else {
            continue;
        };
        let Some(fs_type) = right.split(' ').next() else {
            continue;
        };
        let mount_point = unescape_mountinfo_path(raw_mount_point);
        let mount_path = Path::new(&mount_point);
        if target.starts_with(mount_path) {
            let mp_len = mount_point.len();
            if mp_len >= best_len {
                best_len = mp_len;
                best_fs = Some(fs_type.to_string());
            }
        }
    }

    best_fs.filter(|fs| is_network_or_remote_fs_type(fs))
}

#[cfg(target_os = "linux")]
pub(super) fn network_fs_label_from_statfs_magic(fs_magic: u64) -> Option<&'static str> {
    // Kernel superblock magic constants from `linux/magic.h`.
    const NFS_SUPER_MAGIC: u64 = 0x6969;
    const CIFS_SUPER_MAGIC: u64 = 0xFF53_4D42;
    const SMB2_SUPER_MAGIC: u64 = 0xFE53_4D42;
    const SMB_SUPER_MAGIC: u64 = 0x517B;
    const CEPH_SUPER_MAGIC: u64 = 0x00C3_6400;
    const V9FS_MAGIC: u64 = 0x0102_1997;

    match fs_magic {
        NFS_SUPER_MAGIC => Some("nfs"),
        CIFS_SUPER_MAGIC => Some("cifs"),
        SMB2_SUPER_MAGIC => Some("smb2"),
        SMB_SUPER_MAGIC => Some("smbfs"),
        CEPH_SUPER_MAGIC => Some("ceph"),
        V9FS_MAGIC => Some("9p"),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
pub(super) fn detect_sqlite_network_fs(db_path: &Path) -> Option<String> {
    let probe_dir = db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let resolved = std::fs::canonicalize(db_path)
        .or_else(|_| std::fs::canonicalize(probe_dir))
        .unwrap_or_else(|_| {
            if probe_dir.is_absolute() {
                probe_dir.to_path_buf()
            } else {
                std::env::current_dir()
                    .map(|cwd| cwd.join(probe_dir))
                    .unwrap_or_else(|_| probe_dir.to_path_buf())
            }
        });
    if let Ok(mountinfo) = std::fs::read_to_string("/proc/self/mountinfo")
        && let Some(fs_type) = detect_network_fs_from_mountinfo(&mountinfo, &resolved)
    {
        return Some(fs_type);
    }
    // Direct kernel `statfs(2)` fallback via `rustix`: catches NFS/CIFS/SMB2/Ceph/9p mounts
    // even in hardened containers where `/proc/self/mountinfo` is masked or remapped.
    rustix::fs::statfs(&resolved)
        .ok()
        .and_then(|st| network_fs_label_from_statfs_magic(st.f_type as u64))
        .map(str::to_string)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn detect_sqlite_network_fs(_db_path: &Path) -> Option<String> {
    None
}

/// Build a `sqlite://...?mode=rwc` URL from a filesystem path, percent-encoding characters
/// (`%`, `?`, `#`, spaces, and control/non-ASCII bytes) so bare-metal paths containing
/// `#`, `?`, or literal `%XX` never get mangled by URI parsing.
pub fn sqlite_url_for_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let mut encoded = String::with_capacity(raw.len() + 24);
    encoded.push_str("sqlite://");
    for &b in raw.as_bytes() {
        let safe = b.is_ascii_alphanumeric()
            || matches!(b, b'/' | b'\\' | b'-' | b'_' | b'.' | b'~' | b':');
        if safe {
            encoded.push(b as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(encoded, "%{b:02X}");
        }
    }
    encoded.push_str("?mode=rwc");
    encoded
}

fn percent_decode_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push(((hi << 4) | lo) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| raw.to_string())
}

/// Extracts the filesystem path from a file-backed `sqlite:` / `sqlite://` URL,
/// returning `None` for non-SQLite URLs or in-memory SQLite databases (`:memory:` / `mode=memory`).
pub fn sqlite_path_from_url(url: &str) -> Option<String> {
    let trimmed = url.trim();
    let without_scheme = strip_ascii_prefix(trimmed, "sqlite://")
        .or_else(|| strip_ascii_prefix(trimmed, "sqlite:"))?;
    let without_file = strip_ascii_prefix(without_scheme, "file:").unwrap_or(without_scheme);
    let (before_query, query_part) = match without_file.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (without_file, None),
    };
    if query_part.is_some_and(|q| {
        q.split('&')
            .any(|pair| pair.eq_ignore_ascii_case("mode=memory"))
    }) {
        return None;
    }
    let path_only = before_query.split('#').next().unwrap_or(before_query);
    if path_only.is_empty() || path_only.eq_ignore_ascii_case(":memory:") {
        return None;
    }
    Some(percent_decode_path(path_only))
}

pub(super) async fn ensure_sqlite_parent_dir(url: &str) -> Result<()> {
    let Some(path_only) = sqlite_path_from_url(url) else {
        return Ok(());
    };
    if path_only.contains('\0') {
        bail!("SQLite database path must not contain NUL bytes");
    }
    let db_path = Path::new(&path_only);
    if db_path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        bail!("SQLite database path must not contain parent-directory ('..') components");
    }
    if let Some(parent) = db_path.parent()
        && !parent.as_os_str().is_empty()
    {
        tokio::fs::create_dir_all(parent).await.with_context(|| {
            format!(
                "Failed to create SQLite parent directory at {}",
                parent.display()
            )
        })?;
    }
    Ok(())
}

/// Pre-creates a brand-new SQLite database file with `0600` permissions on Unix so sensitive
/// auth hashes, session digests, and encrypted secrets are never created world-readable under
/// a permissive default umask. Existing files are left untouched.
pub(super) async fn precreate_sqlite_file_0600(db_path: &Path) {
    #[cfg(unix)]
    {
        let mut opts = tokio::fs::OpenOptions::new();
        opts.create_new(true).write(true).mode(0o600);
        if let Err(err) = opts.open(db_path).await
            && err.kind() != std::io::ErrorKind::AlreadyExists
        {
            tracing::debug!(
                path = %db_path.display(),
                error = %err,
                "unable to pre-create SQLite database file with 0600 permissions"
            );
        }
    }
    #[cfg(not(unix))]
    {
        let _ = db_path;
    }
}

/// Best-effort tightens a single SQLite file (e.g. a `VACUUM INTO` snapshot) to `0600` on Unix
/// (ignoring symlinks and filesystems that disallow chmod such as SMB/FAT).
pub(super) async fn tighten_sqlite_file_0600(db_path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        if let Ok(meta) = tokio::fs::symlink_metadata(db_path).await
            && !meta.file_type().is_symlink()
            && meta.file_type().is_file()
        {
            let _ = tokio::fs::set_permissions(db_path, std::fs::Permissions::from_mode(0o600)).await;
        }
    }
    #[cfg(not(unix))]
    {
        let _ = db_path;
    }
}

/// Best-effort tightens SQLite WAL/SHM sidecar files to `0600` on Unix (ignoring symlinks and
/// filesystems that disallow chmod such as SMB/FAT).
pub(super) async fn tighten_sqlite_sidecar_files_0600(db_path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mut base = db_path.as_os_str().to_os_string();
        for suffix in ["-wal", "-shm"] {
            let mut sidecar = base.clone();
            sidecar.push(suffix);
            let sidecar_path = std::path::PathBuf::from(sidecar);
            if let Ok(meta) = tokio::fs::symlink_metadata(&sidecar_path).await
                && !meta.file_type().is_symlink()
                && meta.file_type().is_file()
            {
                let _ = tokio::fs::set_permissions(
                    &sidecar_path,
                    std::fs::Permissions::from_mode(0o600),
                )
                .await;
            }
        }
        base.clear();
    }
    #[cfg(not(unix))]
    {
        let _ = db_path;
    }
}
