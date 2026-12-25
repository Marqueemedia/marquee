//! Filesystem-backed Torrent and Usenet Blackhole download client adapter.
//!
//! Owns watch-folder writes (`.torrent`, `.magnet`, `.nzb`), completed-folder queue scanning,
//! write-probe health checks, and stem/video-extension external-ID matching (`matches_external_id`).
//! Does *not* own HTTP payload prefetch (`downloads::payload`) or Read-Only Safe Mode policy
//! enforcement (`marquee-core`).
//! Quirks: rejects symlink watch/completed roots, enforces a 16 MiB file cap, and uses fuzzy
//! stem matching across watch and completed directories.

use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use uuid::Uuid;

use marquee_domain::DownloadClientType;

use crate::downloads::{
    AddDownloadRequest, ClientConnection, ClientTestResult, QueueItem, client_protocol,
    starts_with_ascii_ci,
};
use crate::http::{read_limited_bytes, reject_cloud_metadata_url};

const MAX_BLACKHOLE_FILE_BYTES: usize = 16 * 1024 * 1024;
const KNOWN_VIDEO_EXTENSIONS: &[&str] = &[
    "mkv", "mp4", "m4v", "avi", "mov", "wmv", "ts", "m2ts", "webm", "flv", "mpg", "mpeg",
];

/// Strips a trailing known video extension (case-insensitive) when a non-empty stem precedes it.
pub fn strip_known_video_extension(name: &str) -> &str {
    let trimmed = name.trim();
    if let Some((stem, ext)) = trimmed.rsplit_once('.')
        && !stem.is_empty()
        && KNOWN_VIDEO_EXTENSIONS
            .iter()
            .any(|v| v.eq_ignore_ascii_case(ext))
    {
        return stem;
    }
    trimmed
}

/// Returns `true` when a Blackhole completed-folder entry name matches a tracked download's
/// `external_id` either by exact filename (case-insensitive) or by normalized stem (stripping a
/// trailing known video extension and applying filename stem sanitization).
pub fn matches_external_id(entry_name: &str, external_id: &str) -> bool {
    let entry_trimmed = entry_name.trim();
    let ext_trimmed = external_id.trim();
    if entry_trimmed.is_empty() || ext_trimmed.is_empty() {
        return false;
    }
    if entry_trimmed.eq_ignore_ascii_case(ext_trimmed) {
        return true;
    }
    let entry_stem = sanitize_filename_stem(strip_known_video_extension(entry_trimmed));
    let ext_stem = sanitize_filename_stem(strip_known_video_extension(ext_trimmed));
    entry_stem.eq_ignore_ascii_case(&ext_stem)
}

struct DirHealth {
    exists: bool,
    is_symlink: bool,
    is_dir: bool,
    readable: bool,
    writable: bool,
}

async fn inspect_dir(path: &str) -> DirHealth {
    let dir = Path::new(path);
    let Ok(meta) = tokio::fs::symlink_metadata(dir).await else {
        return DirHealth {
            exists: false,
            is_symlink: false,
            is_dir: false,
            readable: false,
            writable: false,
        };
    };
    if meta.file_type().is_symlink() {
        return DirHealth {
            exists: true,
            is_symlink: true,
            is_dir: false,
            readable: false,
            writable: false,
        };
    }
    if !meta.is_dir() {
        return DirHealth {
            exists: true,
            is_symlink: false,
            is_dir: false,
            readable: false,
            writable: false,
        };
    }
    let readable = tokio::fs::read_dir(dir).await.is_ok();
    let probe = dir.join(format!(".marquee_probe_{}", Uuid::new_v4()));
    let writable = match tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .await
    {
        Ok(_) => {
            let _ = tokio::fs::remove_file(&probe).await;
            true
        }
        Err(_) => false,
    };

    DirHealth {
        exists: true,
        is_symlink: false,
        is_dir: true,
        readable,
        writable,
    }
}

async fn ensure_non_symlink_dir(path: &Path, label: &str) -> Result<()> {
    let meta = tokio::fs::symlink_metadata(path).await.with_context(|| {
        format!("{label} does not exist or cannot be inspected: {}", path.display())
    })?;
    if meta.file_type().is_symlink() {
        bail!("{label} must not be a symlink: {}", path.display());
    }
    if !meta.file_type().is_dir() {
        bail!("{label} is not a directory: {}", path.display());
    }
    Ok(())
}

async fn validate_and_resolve_dir(raw: &str, label: &str) -> Result<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        bail!("{label} must be a non-empty path without control characters");
    }
    let dir = Path::new(trimmed);
    if !dir.is_absolute() {
        bail!("{label} must be an absolute path: {trimmed}");
    }
    if dir
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        bail!("{label} must not contain parent-directory ('..') components: {trimmed}");
    }
    ensure_non_symlink_dir(dir, label).await?;
    let canonical = tokio::fs::canonicalize(dir)
        .await
        .with_context(|| format!("Failed to canonicalize {label} {}", dir.display()))?;
    Ok(canonical)
}

fn is_windows_reserved_stem(stem: &str) -> bool {
    let base = stem.split('.').next().unwrap_or(stem);
    matches!(
        base.to_ascii_uppercase().as_str(),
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

fn sanitize_filename_stem(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_control() || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
            out.push('_');
        } else {
            out.push(ch);
        }
    }
    let trimmed = out.trim().trim_matches('.');
    let mut end_byte = 0usize;
    for (idx, ch) in trimmed.char_indices() {
        let next_end = idx + ch.len_utf8();
        if next_end > 180 {
            break;
        }
        end_byte = next_end;
    }
    let truncated = &trimmed[..end_byte];
    let final_stem = truncated.trim_end_matches(['.', ' ', '\t']);
    if final_stem.is_empty() {
        "marquee-download".to_string()
    } else if is_windows_reserved_stem(final_stem) {
        format!("_{final_stem}")
    } else {
        final_stem.to_string()
    }
}

pub async fn test(conn: &ClientConnection) -> Result<ClientTestResult> {
    let watch_raw = conn.base_url.trim();
    if watch_raw.is_empty() {
        bail!("Watch folder path is required");
    }
    if watch_raw.chars().any(char::is_control)
        || !Path::new(watch_raw).is_absolute()
        || Path::new(watch_raw)
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        bail!("Watch folder must be an absolute path without '..' or control characters");
    }
    let watch_health = inspect_dir(watch_raw).await;
    if watch_health.is_symlink {
        bail!("Watch folder must not be a symlink: {watch_raw}");
    }
    if !watch_health.exists || !watch_health.is_dir {
        bail!("Watch folder does not exist or is not a directory: {watch_raw}");
    }
    if !watch_health.writable {
        bail!("Watch folder is not writable: {watch_raw}");
    }

    if let Some(completed_raw) = conn
        .completed_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if completed_raw.chars().any(char::is_control)
            || !Path::new(completed_raw).is_absolute()
            || Path::new(completed_raw)
                .components()
                .any(|c| matches!(c, Component::ParentDir))
        {
            bail!("Completed folder must be an absolute path without '..' or control characters");
        }
        let comp_health = inspect_dir(completed_raw).await;
        if comp_health.is_symlink {
            bail!("Completed folder must not be a symlink: {completed_raw}");
        }
        if !comp_health.exists || !comp_health.is_dir {
            bail!("Completed folder does not exist or is not a directory: {completed_raw}");
        }
        if !comp_health.readable {
            bail!("Completed folder is not readable: {completed_raw}");
        }
    }

    let label = match conn.client_type {
        DownloadClientType::TorrentBlackhole => "Torrent Blackhole",
        DownloadClientType::UsenetBlackhole => "Usenet Blackhole",
        _ => "Blackhole",
    };

    Ok(ClientTestResult {
        ok: true,
        client_type: conn.client_type,
        version: None,
        message: format!("{label} watch folder ready: {watch_raw}"),
    })
}

pub async fn add_download(
    http: &reqwest::Client,
    conn: &ClientConnection,
    add: &AddDownloadRequest,
) -> Result<Option<String>> {
    let watch_canonical =
        validate_and_resolve_dir(&conn.base_url, "Blackhole watch folder").await?;

    let target_dir: PathBuf = if !add.category.trim().is_empty() {
        let cat_dir = watch_canonical.join(sanitize_filename_stem(add.category.trim()));
        match tokio::fs::symlink_metadata(&cat_dir).await {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    bail!(
                        "Blackhole category folder must not be a symlink: {}",
                        cat_dir.display()
                    );
                }
                if meta.file_type().is_dir() {
                    let cat_canon = tokio::fs::canonicalize(&cat_dir).await?;
                    if cat_canon.starts_with(&watch_canonical) {
                        cat_canon
                    } else {
                        bail!(
                            "Blackhole category folder escapes watch folder: {}",
                            cat_dir.display()
                        );
                    }
                } else {
                    watch_canonical.clone()
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => watch_canonical.clone(),
            Err(e) => {
                return Err(e).with_context(|| {
                    format!(
                        "Failed inspecting Blackhole category folder {}",
                        cat_dir.display()
                    )
                });
            }
        }
    } else {
        watch_canonical.clone()
    };

    let stem = sanitize_filename_stem(&add.title);
    let url = add.download_url.trim();

    let is_magnet = |u: &str| starts_with_ascii_ci(u, b"magnet:");

    let (ext, bytes): (&str, Vec<u8>) = if conn.client_type == DownloadClientType::TorrentBlackhole
        && let Some(prefetched) = &add.torrent_bytes
    {
        ("torrent", prefetched.clone())
    } else if conn.client_type == DownloadClientType::UsenetBlackhole
        && let Some(prefetched) = &add.nzb_bytes
    {
        ("nzb", prefetched.clone())
    } else if conn.client_type == DownloadClientType::TorrentBlackhole && is_magnet(url) {
        ("magnet", url.as_bytes().to_vec())
    } else {
        // Manually follow up to 10 redirects so we can enforce SSRF checks on every HTTP(S) hop
        // AND gracefully capture HTTP -> magnet: redirects for TorrentBlackhole.
        let mut current_url = url.to_string();
        let mut resolved_magnet: Option<String> = None;
        let mut final_res: Option<reqwest::Response> = None;

        for _ in 0..=10 {
            reject_cloud_metadata_url(&current_url)?;
            let res = http
                .get(&current_url)
                .send()
                .await
                .map_err(|e| e.without_url())
                .context("Failed to fetch release file for Blackhole")?;

            if res.status().is_redirection() {
                let Some(loc) = res
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    bail!("Release download redirect missing Location header");
                };
                if conn.client_type == DownloadClientType::TorrentBlackhole && is_magnet(loc) {
                    crate::downloads::validate_download_url(loc, true)?;
                    resolved_magnet = Some(loc.to_string());
                    break;
                }
                let next_url = url::Url::parse(&current_url)
                    .and_then(|base| base.join(loc))
                    .context("Invalid redirect URL during Blackhole fetch")?;
                let next_url_str = next_url.to_string();
                crate::downloads::validate_download_url(&next_url_str, false)?;
                current_url = next_url_str;
                continue;
            }

            if !res.status().is_success() {
                bail!("Release download returned HTTP {}", res.status());
            }
            final_res = Some(res);
            break;
        }

        if let Some(magnet) = resolved_magnet {
            ("magnet", magnet.into_bytes())
        } else {
            let res =
                final_res.context("Too many redirects while fetching release file for Blackhole")?;
            let buf = read_limited_bytes(res, MAX_BLACKHOLE_FILE_BYTES)
                .await
                .context("Release file exceeds 16 MB Blackhole limit or failed reading")?;
            let ext = match conn.client_type {
                DownloadClientType::UsenetBlackhole => "nzb",
                _ => "torrent",
            };
            (ext, buf)
        }
    };

    let dest_path = target_dir.join(format!("{stem}.{ext}"));
    if dest_path.parent() != Some(target_dir.as_path()) {
        bail!(
            "Blackhole destination escapes target folder: {}",
            dest_path.display()
        );
    }
    if let Ok(dest_meta) = tokio::fs::symlink_metadata(&dest_path).await {
        if dest_meta.file_type().is_symlink() {
            bail!(
                "Refusing to overwrite symlink at Blackhole destination {}",
                dest_path.display()
            );
        }
        if dest_meta.file_type().is_dir() {
            bail!(
                "Refusing to overwrite directory at Blackhole destination {}",
                dest_path.display()
            );
        }
    }
    let target_dir_owned = target_dir.clone();
    let dest_path_owned = dest_path.clone();
    let stem_prefix = format!(".{stem}.");
    tokio::task::spawn_blocking(move || -> Result<()> {
        use std::io::Write;

        let mut tmp = tempfile::Builder::new()
            .prefix(&stem_prefix)
            .suffix(".tmp")
            .tempfile_in(&target_dir_owned)
            .with_context(|| {
                format!(
                    "Failed to create Blackhole temp file in {}",
                    target_dir_owned.display()
                )
            })?;
        tmp.as_file_mut()
            .write_all(&bytes)
            .with_context(|| {
                format!(
                    "Failed to write Blackhole temp file {}",
                    tmp.path().display()
                )
            })?;
        // External torrent/usenet watch daemons may run under a different UID/GID than Marquee;
        // set 0644 on the open FD before rename so watch folders remain readable by the client.
        #[cfg(unix)]
        {
            let _ = rustix::fs::fchmod(
                tmp.as_file(),
                rustix::fs::Mode::from_bits_truncate(0o644),
            );
        }
        tmp.as_file_mut()
            .sync_all()
            .with_context(|| {
                format!(
                    "Failed to sync Blackhole temp file {}",
                    tmp.path().display()
                )
            })?;

        let dest_name = dest_path_owned
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| anyhow::anyhow!("Invalid Blackhole destination filename"))?;
        let cap_dir =
            cap_std::fs::Dir::open_ambient_dir(&target_dir_owned, cap_std::ambient_authority())
                .with_context(|| {
                    format!(
                        "Failed to open confined Blackhole directory {}",
                        target_dir_owned.display()
                    )
                })?;
        if let Ok(dest_meta) = cap_dir.symlink_metadata(dest_name)
            && (dest_meta.file_type().is_symlink() || dest_meta.file_type().is_dir())
        {
            bail!(
                "Refusing to overwrite symlink or directory at Blackhole destination {}",
                dest_path_owned.display()
            );
        }

        tmp.persist(&dest_path_owned).map_err(|err| {
            anyhow::Error::new(err.error).context(format!(
                "Failed to finalize Blackhole file {}",
                dest_path_owned.display()
            ))
        })?;

        #[cfg(unix)]
        {
            use rustix::fs::{Mode, OFlags, fsync, open};
            if let Ok(dir_fd) = open(
                &target_dir_owned,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
                Mode::empty(),
            ) {
                let _ = fsync(&dir_fd);
            }
        }
        Ok(())
    })
    .await
    .context("Blackhole write task panicked")??;

    Ok(Some(stem))
}

pub async fn fetch_queue(
    conn: &ClientConnection,
    client_id: &str,
    client_name: &str,
) -> Result<Vec<QueueItem>> {
    let Some(completed_raw) = conn
        .completed_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(Vec::new());
    };

    let completed_canonical =
        validate_and_resolve_dir(completed_raw, "Blackhole completed folder").await?;

    let mut entries = tokio::fs::read_dir(&completed_canonical)
        .await
        .with_context(|| format!("Failed to read completed folder {completed_raw}"))?;
    let mut items = Vec::new();

    while let Some(entry) = entries.next_entry().await? {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(".part")
            || lower.ends_with(".tmp")
            || lower.ends_with(".!qb")
            || lower.ends_with(".torrent")
            || lower.ends_with(".nzb")
            || lower.ends_with(".magnet")
        {
            continue;
        }

        let path = entry.path();
        let Ok(sym_meta) = tokio::fs::symlink_metadata(&path).await else {
            continue;
        };
        if sym_meta.file_type().is_symlink() {
            tracing::warn!(
                path = %path.display(),
                "ignoring symlink inside Blackhole completed folder"
            );
            continue;
        }
        let Ok(resolved) = tokio::fs::canonicalize(&path).await else {
            continue;
        };
        if !resolved.starts_with(&completed_canonical) || resolved == completed_canonical {
            tracing::warn!(
                path = %path.display(),
                "ignoring entry resolving outside Blackhole completed folder"
            );
            continue;
        }
        let size_bytes = if sym_meta.is_file() { sym_meta.len() } else { 0 };

        items.push(QueueItem {
            client_id: client_id.to_string(),
            client_name: client_name.to_string(),
            client_type: conn.client_type,
            protocol: client_protocol(conn.client_type),
            external_id: name.clone(),
            title: name,
            category: None,
            labels: Vec::new(),
            status: "completed".to_string(),
            status_detail: None,
            size_bytes,
            remaining_bytes: 0,
            progress_pct: 100.0,
            download_speed_bps: 0,
            eta_seconds: None,
            seed_ratio: None,
            seed_time_secs: None,
            is_metadata_stalled: false,
            is_stalled: false,
            seeder_count: None,
            remote_output_path: Some(resolved.to_string_lossy().to_string()),
            mapped_output_path: None,
            error_message: None,
        });
    }

    Ok(items)
}

pub async fn remove_download(
    conn: &ClientConnection,
    external_id: &str,
    delete_files: bool,
) -> Result<()> {
    if !delete_files {
        return Ok(());
    }
    let Some(completed_raw) = conn
        .completed_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(());
    };

    let base = validate_and_resolve_dir(completed_raw, "Blackhole completed folder").await?;
    // Reject path traversal components or non-filename inputs before touching the filesystem.
    let mut comps = Path::new(external_id).components();
    let is_single_normal = matches!(
        (comps.next(), comps.next()),
        (Some(Component::Normal(_)), None)
    );
    if !is_single_normal || external_id.contains('/') || external_id.contains('\\') {
        bail!("Refusing to delete path outside Blackhole completed folder");
    }
    let candidate = base.join(external_id);
    let (target_path, meta) = match tokio::fs::symlink_metadata(&candidate).await {
        Ok(m) => (candidate, m),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // Single-file Blackhole outputs (e.g. `Movie.2025.mkv`) may be tracked by stem
            // (`Movie.2025`); fall back to matching a single-level non-symlink entry by stem.
            let mut entries = tokio::fs::read_dir(&base).await?;
            let mut found = None;
            while let Some(entry) = entries.next_entry().await? {
                let entry_name = entry.file_name().to_string_lossy().to_string();
                if entry_name.starts_with('.') {
                    continue;
                }
                if !matches_external_id(&entry_name, external_id) {
                    continue;
                }
                let p = entry.path();
                if let Ok(m) = tokio::fs::symlink_metadata(&p).await
                    && !m.file_type().is_symlink()
                {
                    found = Some((p, m));
                    break;
                }
            }
            match found {
                Some(pair) => pair,
                None => return Ok(()),
            }
        }
        Err(e) => return Err(e.into()),
    };
    if meta.file_type().is_symlink() {
        // Remove the symlink itself rather than following it to a target outside completed_path.
        tokio::fs::remove_file(&target_path).await?;
        return Ok(());
    }
    let resolved = tokio::fs::canonicalize(&target_path).await?;
    if !resolved.starts_with(&base) || resolved == base {
        bail!("Refusing to delete path outside Blackhole completed folder");
    }

    if meta.is_dir() {
        tokio::fs::remove_dir_all(&resolved).await?;
    } else {
        tokio::fs::remove_file(&resolved).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_filename_stem_caps_utf8_bytes_not_chars() {
        let stem = sanitize_filename_stem(&"あ".repeat(100));
        assert!(stem.len() <= 180);
        assert!(!stem.is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fetch_queue_skips_symlinks_inside_completed_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let watch = tmp.path().join("watch");
        let completed = tmp.path().join("completed");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&watch).unwrap();
        std::fs::create_dir_all(&completed).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let real_file = completed.join("Real.Movie.2026.mkv");
        std::fs::write(&real_file, b"video").unwrap();
        std::os::unix::fs::symlink(&outside, completed.join("Evil.Symlink")).unwrap();

        let conn = ClientConnection {
            client_type: DownloadClientType::TorrentBlackhole,
            base_url: watch.to_string_lossy().to_string(),
            username: None,
            secret: None,
            ignore_tls_errors: false,
            completed_path: Some(completed.to_string_lossy().to_string()),
        };

        let items = fetch_queue(&conn, "1", "bh").await.unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "Real.Movie.2026.mkv");
    }

    #[test]
    fn matches_external_id_handles_exact_filename_and_single_file_video_stem() {
        assert!(matches_external_id("Movie.2025.mkv", "Movie.2025"));
        assert!(matches_external_id("Movie.2025.MKV", "movie.2025"));
        assert!(matches_external_id("Movie.2025.mp4", "Movie.2025"));
        assert!(matches_external_id("Movie.2025.mkv", "Movie.2025.mkv"));
        assert!(matches_external_id("Movie.2025", "Movie.2025"));
        // Non-video sidecars must not collide with the tracked release stem.
        assert!(!matches_external_id("Movie.2025.nfo", "Movie.2025"));
        assert!(!matches_external_id("Other.2025.mkv", "Movie.2025"));
    }

    #[tokio::test]
    async fn remove_download_removes_single_file_when_tracked_by_stem() {
        let tmp = tempfile::tempdir().unwrap();
        let watch = tmp.path().join("watch");
        let completed = tmp.path().join("completed");
        std::fs::create_dir_all(&watch).unwrap();
        std::fs::create_dir_all(&completed).unwrap();

        let video_file = completed.join("Movie.2025.mkv");
        std::fs::write(&video_file, b"video").unwrap();

        let conn = ClientConnection {
            client_type: DownloadClientType::TorrentBlackhole,
            base_url: watch.to_string_lossy().to_string(),
            username: None,
            secret: None,
            ignore_tls_errors: false,
            completed_path: Some(completed.to_string_lossy().to_string()),
        };

        remove_download(&conn, "Movie.2025", true).await.unwrap();
        assert!(!video_file.exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rejects_symlinks_on_watch_category_completed_and_destination_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let real_watch = tmp.path().join("real_watch");
        let real_comp = tmp.path().join("real_comp");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&real_watch).unwrap();
        std::fs::create_dir_all(&real_comp).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let watch_link = tmp.path().join("watch_link");
        let comp_link = tmp.path().join("comp_link");
        std::os::unix::fs::symlink(&real_watch, &watch_link).unwrap();
        std::os::unix::fs::symlink(&real_comp, &comp_link).unwrap();

        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let req = AddDownloadRequest {
            download_url: "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567".to_string(),
            torrent_bytes: None,
            nzb_bytes: None,
            title: "SafeMovie".to_string(),
            category: String::new(),
            tags: Vec::new(),
            paused: false,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            ..Default::default()
        };

        // Symlinked watch_dir rejected by test & add_download
        let conn_watch_link = ClientConnection {
            client_type: DownloadClientType::TorrentBlackhole,
            base_url: watch_link.to_string_lossy().to_string(),
            username: None,
            secret: None,
            ignore_tls_errors: false,
            completed_path: None,
        };
        assert!(test(&conn_watch_link).await.is_err());
        assert!(add_download(&http, &conn_watch_link, &req).await.is_err());

        // Symlinked completed_dir rejected by test, fetch_queue & remove_download
        let conn_comp_link = ClientConnection {
            client_type: DownloadClientType::TorrentBlackhole,
            base_url: real_watch.to_string_lossy().to_string(),
            username: None,
            secret: None,
            ignore_tls_errors: false,
            completed_path: Some(comp_link.to_string_lossy().to_string()),
        };
        assert!(test(&conn_comp_link).await.is_err());
        assert!(fetch_queue(&conn_comp_link, "1", "bh").await.is_err());
        assert!(remove_download(&conn_comp_link, "Movie", true).await.is_err());

        // Symlinked category subdir rejected by add_download
        std::os::unix::fs::symlink(&outside, real_watch.join("movies")).unwrap();
        let conn_real = ClientConnection {
            client_type: DownloadClientType::TorrentBlackhole,
            base_url: real_watch.to_string_lossy().to_string(),
            username: None,
            secret: None,
            ignore_tls_errors: false,
            completed_path: Some(real_comp.to_string_lossy().to_string()),
        };
        let req_cat = AddDownloadRequest {
            category: "movies".to_string(),
            ..req.clone()
        };
        assert!(add_download(&http, &conn_real, &req_cat).await.is_err());

        // Symlinked dest_path rejected by add_download
        let victim = outside.join("victim.txt");
        std::fs::write(&victim, b"preserve").unwrap();
        std::os::unix::fs::symlink(&victim, real_watch.join("SafeMovie.magnet")).unwrap();
        assert!(add_download(&http, &conn_real, &req).await.is_err());
        assert_eq!(std::fs::read(&victim).unwrap(), b"preserve");
    }

    #[tokio::test]
    async fn add_download_validates_magnet_redirect_location() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let tmp = tempfile::tempdir().unwrap();
        let srv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/bad-magnet"))
            .respond_with(
                ResponseTemplate::new(302).insert_header("Location", "magnet:?dn=NoInfohash"),
            )
            .mount(&srv)
            .await;

        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let conn = ClientConnection {
            client_type: DownloadClientType::TorrentBlackhole,
            base_url: tmp.path().to_string_lossy().to_string(),
            username: None,
            secret: None,
            ignore_tls_errors: false,
            completed_path: None,
        };
        let req = AddDownloadRequest {
            download_url: format!("{}/bad-magnet", srv.uri()),
            torrent_bytes: None,
            nzb_bytes: None,
            title: "BadMagnet".to_string(),
            category: String::new(),
            tags: Vec::new(),
            paused: false,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            ..Default::default()
        };

        let err = add_download(&http, &conn, &req).await.unwrap_err();
        assert!(
            err.to_string().contains("infohash"),
            "expected invalid magnet infohash error, got: {err}"
        );
    }

    #[tokio::test]
    async fn rejects_traversal_and_relative_paths_in_blackhole_dirs() {
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let req = AddDownloadRequest {
            download_url: "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567".to_string(),
            torrent_bytes: None,
            nzb_bytes: None,
            title: "SafeMovie".to_string(),
            category: String::new(),
            tags: Vec::new(),
            paused: false,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            ..Default::default()
        };
        for bad in ["relative/watch", "/tmp/../etc", "/tmp/watch\0bad"] {
            let conn = ClientConnection {
                client_type: DownloadClientType::TorrentBlackhole,
                base_url: bad.to_string(),
                username: None,
                secret: None,
                ignore_tls_errors: false,
                completed_path: Some(bad.to_string()),
            };
            assert!(test(&conn).await.is_err(), "test must reject {bad}");
            assert!(
                add_download(&http, &conn, &req).await.is_err(),
                "add_download must reject {bad}"
            );
            assert!(
                fetch_queue(&conn, "1", "bh").await.is_err(),
                "fetch_queue must reject {bad}"
            );
            assert!(
                remove_download(&conn, "SafeMovie", true).await.is_err(),
                "remove_download must reject {bad}"
            );
        }
    }
}
