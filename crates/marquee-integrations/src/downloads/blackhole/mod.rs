//! Filesystem-backed Torrent and Usenet Blackhole download client adapter.
//!
//! Owns watch-folder writes (`.torrent`, `.magnet`, `.nzb`), completed-folder queue scanning,
//! write/read health checks, and `cap_std`-confined deletion with stem matching. Reuses
//! `downloads::payload` for SSRF-hardened prefetching and never writes HTML/non-payload bytes.
//! Does *not* own Read-Only Safe Mode enforcement (`marquee-core`).
//! Quirks: rejects symlink roots/entries, caps files at 16 MiB and queue scans at 5,000 entries.

use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use uuid::Uuid;

use marquee_domain::DownloadClientType;

use crate::downloads::{
    AddDownloadRequest, ClientConnection, ClientTestResult, QueueItem, ResolvedNzbPayload,
    ResolvedTorrentPayload, client_protocol, extract_torrent_infohash, looks_like_nzb_xml,
    resolve_nzb_payload_with_proxy, resolve_torrent_payload_with_proxy, starts_with_ascii_ci,
    validate_download_url,
};
use crate::http::HttpClientFactory;

const MAX_BLACKHOLE_FILE_BYTES: usize = 16 * 1024 * 1024;
const MAX_QUEUE_ENTRIES: usize = 5_000;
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

async fn inspect_dir(path: &str, probe_write: bool) -> DirHealth {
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
    let writable = if probe_write {
        let probe = dir.join(format!(".marquee_probe_{}", Uuid::new_v4()));
        match tokio::fs::OpenOptions::new()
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
        }
    } else {
        false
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
        format!(
            "{label} does not exist or cannot be inspected: {}",
            path.display()
        )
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
    let trimmed = out.trim_matches(|c: char| c == '.' || c.is_whitespace());
    let mut end_byte = 0usize;
    for (idx, ch) in trimmed.char_indices() {
        let next_end = idx + ch.len_utf8();
        if next_end > 180 {
            break;
        }
        end_byte = next_end;
    }
    let truncated = &trimmed[..end_byte];
    let final_stem = truncated.trim_matches(|c: char| c == '.' || c.is_whitespace());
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
    let watch_health = inspect_dir(watch_raw, true).await;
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
        let comp_health = inspect_dir(completed_raw, false).await;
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

async fn resolve_blackhole_payload(
    http_factory: &HttpClientFactory,
    conn: &ClientConnection,
    add: &AddDownloadRequest,
) -> Result<(&'static str, Vec<u8>)> {
    let url = add.download_url.trim();
    match conn.client_type {
        DownloadClientType::TorrentBlackhole => {
            if let Some(prefetched) = &add.torrent_bytes {
                if prefetched.len() > MAX_BLACKHOLE_FILE_BYTES {
                    bail!("Torrent payload exceeds 16 MB Blackhole limit");
                }
                if extract_torrent_infohash(prefetched).is_none() {
                    bail!("Refusing to write invalid torrent bytes to Blackhole watch folder");
                }
                return Ok(("torrent", prefetched.clone()));
            }
            if starts_with_ascii_ci(url, b"magnet:") {
                let valid = validate_download_url(url, true)?;
                return Ok(("magnet", valid.as_bytes().to_vec()));
            }
            match resolve_torrent_payload_with_proxy(
                http_factory,
                url,
                conn.ignore_tls_errors,
                None,
            )
            .await?
            {
                ResolvedTorrentPayload::TorrentBytes(buf) => {
                    if buf.len() > MAX_BLACKHOLE_FILE_BYTES {
                        bail!("Torrent payload exceeds 16 MB Blackhole limit");
                    }
                    if extract_torrent_infohash(&buf).is_none() {
                        bail!("Refusing to write invalid torrent bytes to Blackhole watch folder");
                    }
                    Ok(("torrent", buf))
                }
                ResolvedTorrentPayload::Url(resolved_url) => {
                    if starts_with_ascii_ci(&resolved_url, b"magnet:") {
                        let valid = validate_download_url(&resolved_url, true)?;
                        Ok(("magnet", valid.as_bytes().to_vec()))
                    } else {
                        bail!("Release URL did not yield a valid .torrent file or magnet link")
                    }
                }
            }
        }
        DownloadClientType::UsenetBlackhole => {
            if let Some(prefetched) = &add.nzb_bytes {
                if prefetched.len() > MAX_BLACKHOLE_FILE_BYTES {
                    bail!("NZB payload exceeds 16 MB Blackhole limit");
                }
                if !looks_like_nzb_xml(prefetched) {
                    bail!("Refusing to write invalid NZB bytes to Blackhole watch folder");
                }
                return Ok(("nzb", prefetched.clone()));
            }
            match resolve_nzb_payload_with_proxy(http_factory, url, conn.ignore_tls_errors, None)
                .await?
            {
                ResolvedNzbPayload::NzbBytes(buf) => {
                    if buf.len() > MAX_BLACKHOLE_FILE_BYTES {
                        bail!("NZB payload exceeds 16 MB Blackhole limit");
                    }
                    if !looks_like_nzb_xml(&buf) {
                        bail!("Refusing to write invalid NZB bytes to Blackhole watch folder");
                    }
                    Ok(("nzb", buf))
                }
                ResolvedNzbPayload::Url(_) => {
                    bail!("Release URL did not yield a valid NZB XML file")
                }
            }
        }
        _ => bail!("Unsupported Blackhole client type"),
    }
}

pub async fn add_download(
    http_factory: &HttpClientFactory,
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
    let (ext, bytes) = resolve_blackhole_payload(http_factory, conn, add).await?;

    let target_dir_owned = target_dir.clone();
    let stem_owned = stem.clone();
    let ext_owned = ext.to_string();
    let persisted_stem = tokio::task::spawn_blocking(move || -> Result<String> {
        use std::io::Write;

        let cap_dir =
            cap_std::fs::Dir::open_ambient_dir(&target_dir_owned, cap_std::ambient_authority())
                .with_context(|| {
                    format!(
                        "Failed to open confined Blackhole directory {}",
                        target_dir_owned.display()
                    )
                })?;

        let primary_name = format!("{stem_owned}.{ext_owned}");
        if let Ok(dest_meta) = cap_dir.symlink_metadata(&primary_name)
            && (dest_meta.file_type().is_symlink() || dest_meta.file_type().is_dir())
        {
            bail!(
                "Refusing to overwrite symlink or directory at Blackhole destination {}",
                target_dir_owned.join(&primary_name).display()
            );
        }

        let stem_prefix = format!(".{stem_owned}.");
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
        tmp.as_file_mut().write_all(&bytes).with_context(|| {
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
        tmp.as_file_mut().sync_all().with_context(|| {
            format!(
                "Failed to sync Blackhole temp file {}",
                tmp.path().display()
            )
        })?;

        let mut current_tmp = Some(tmp);
        let mut chosen_stem = None;
        for attempt in 0..=99_u32 {
            let candidate_stem = if attempt == 0 {
                stem_owned.clone()
            } else {
                format!("{stem_owned} ({attempt})")
            };
            let candidate_name = format!("{candidate_stem}.{ext_owned}");
            let dest_path = target_dir_owned.join(&candidate_name);
            if dest_path.parent() != Some(target_dir_owned.as_path()) {
                bail!(
                    "Blackhole destination escapes target folder: {}",
                    dest_path.display()
                );
            }
            if let Ok(meta) = cap_dir.symlink_metadata(&candidate_name)
                && (meta.file_type().is_symlink() || meta.file_type().is_dir())
            {
                continue;
            }
            let tmp_file = current_tmp.take().expect("tmp file present");
            match tmp_file.persist_noclobber(&dest_path) {
                Ok(_) => {
                    chosen_stem = Some(candidate_stem);
                    break;
                }
                Err(err) if err.error.kind() == std::io::ErrorKind::AlreadyExists => {
                    current_tmp = Some(err.file);
                }
                Err(err) => {
                    return Err(anyhow::Error::new(err.error).context(format!(
                        "Failed to finalize Blackhole file {}",
                        dest_path.display()
                    )));
                }
            }
        }
        let Some(final_stem) = chosen_stem else {
            bail!("Too many colliding Blackhole files for stem '{stem_owned}'");
        };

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
        Ok(final_stem)
    })
    .await
    .context("Blackhole write task panicked")??;

    Ok(Some(persisted_stem))
}

fn should_skip_queue_entry(name: &str) -> bool {
    if name.starts_with('.') || name.starts_with("_UNPACK_") {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".part")
        || lower.ends_with(".tmp")
        || lower.ends_with(".!qb")
        || lower.ends_with(".crdownload")
        || lower.ends_with(".aria2")
        || lower.ends_with(".filepart")
        || lower.ends_with(".torrent")
        || lower.ends_with(".nzb")
        || lower.ends_with(".magnet")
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
    let client_id_owned = client_id.to_string();
    let client_name_owned = client_name.to_string();
    let client_type = conn.client_type;
    let protocol = client_protocol(client_type);

    tokio::task::spawn_blocking(move || -> Result<Vec<QueueItem>> {
        let mut items = Vec::new();
        let read_dir = std::fs::read_dir(&completed_canonical).with_context(|| {
            format!(
                "Failed to read completed folder {}",
                completed_canonical.display()
            )
        })?;
        for entry_res in read_dir.take(MAX_QUEUE_ENTRIES) {
            let Ok(entry) = entry_res else {
                continue;
            };
            let name = entry.file_name().to_string_lossy().to_string();
            if should_skip_queue_entry(&name) {
                continue;
            }
            let path = entry.path();
            let Ok(sym_meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if sym_meta.file_type().is_symlink() {
                tracing::warn!(
                    path = %path.display(),
                    "ignoring symlink inside Blackhole completed folder"
                );
                continue;
            }
            let Ok(resolved) = std::fs::canonicalize(&path) else {
                continue;
            };
            if !resolved.starts_with(&completed_canonical) || resolved == completed_canonical {
                tracing::warn!(
                    path = %path.display(),
                    "ignoring entry resolving outside Blackhole completed folder"
                );
                continue;
            }
            let size_bytes = if sym_meta.is_file() {
                sym_meta.len()
            } else {
                0
            };

            items.push(QueueItem {
                client_id: client_id_owned.clone(),
                client_name: client_name_owned.clone(),
                client_type,
                protocol,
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
    })
    .await
    .context("Blackhole queue scan task panicked")?
}

fn cleanup_unconsumed_watch_files(watch_dir: &Path, stem: &str) {
    if stem == "marquee-download" {
        return;
    }
    let Ok(cap_dir) = cap_std::fs::Dir::open_ambient_dir(watch_dir, cap_std::ambient_authority())
    else {
        return;
    };
    for ext in ["torrent", "magnet", "nzb"] {
        let name = format!("{stem}.{ext}");
        if let Ok(meta) = cap_dir.symlink_metadata(&name)
            && meta.file_type().is_file()
            && !meta.file_type().is_symlink()
        {
            let _ = cap_dir.remove_file(&name);
        }
    }
}

pub async fn remove_download(
    conn: &ClientConnection,
    external_id: &str,
    delete_files: bool,
) -> Result<()> {
    if !delete_files {
        return Ok(());
    }
    let ext_id = external_id.trim();
    if ext_id.is_empty() || ext_id.chars().any(char::is_control) {
        bail!("Invalid Blackhole external_id");
    }
    let mut comps = Path::new(ext_id).components();
    let is_single_normal = matches!(
        (comps.next(), comps.next()),
        (Some(Component::Normal(_)), None)
    );
    if !is_single_normal || ext_id.contains('/') || ext_id.contains('\\') {
        bail!("Refusing to delete path outside Blackhole completed folder");
    }

    let watch_base = validate_and_resolve_dir(&conn.base_url, "Blackhole watch folder")
        .await
        .ok();
    let completed_base = match conn
        .completed_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => Some(validate_and_resolve_dir(raw, "Blackhole completed folder").await?),
        None => None,
    };

    let ext_id_owned = ext_id.to_string();
    let ext_stem = sanitize_filename_stem(strip_known_video_extension(ext_id));

    tokio::task::spawn_blocking(move || -> Result<()> {
        if let Some(ref watch) = watch_base {
            cleanup_unconsumed_watch_files(watch, &ext_stem);
        }
        let Some(base) = completed_base else {
            return Ok(());
        };
        let cap_dir =
            cap_std::fs::Dir::open_ambient_dir(&base, cap_std::ambient_authority()).with_context(
                || {
                    format!(
                        "Failed to open confined Blackhole completed directory {}",
                        base.display()
                    )
                },
            )?;

        let (target_name, meta) = match cap_dir.symlink_metadata(&ext_id_owned) {
            Ok(m) => (ext_id_owned.clone(), m),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if ext_stem == "marquee-download" {
                    return Ok(());
                }
                let mut matches = Vec::new();
                for entry_res in cap_dir.entries()? {
                    let Ok(entry) = entry_res else {
                        continue;
                    };
                    let entry_name = entry.file_name().to_string_lossy().to_string();
                    if entry_name.starts_with('.') {
                        continue;
                    }
                    if !matches_external_id(&entry_name, &ext_id_owned) {
                        continue;
                    }
                    if let Ok(m) = cap_dir.symlink_metadata(&entry_name) {
                        matches.push((entry_name, m));
                    }
                }
                if matches.len() > 1 {
                    bail!(
                        "Ambiguous Blackhole stem '{ext_id_owned}' matched {} entries; refusing to delete",
                        matches.len()
                    );
                }
                match matches.into_iter().next() {
                    Some(pair) => pair,
                    None => return Ok(()),
                }
            }
            Err(e) => return Err(e.into()),
        };

        if meta.file_type().is_symlink() {
            bail!("Refusing to delete symlink inside Blackhole completed folder");
        }
        if meta.is_dir() {
            cap_dir.remove_dir_all(&target_name)?;
        } else {
            cap_dir.remove_file(&target_name)?;
        }
        Ok(())
    })
    .await
    .context("Blackhole remove task panicked")?
}

#[cfg(test)]
mod tests;
