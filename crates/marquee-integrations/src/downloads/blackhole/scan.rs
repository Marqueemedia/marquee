//! Completed-folder queue scanning and write-stability checks for Blackhole clients.
//!
//! Owns `fetch_queue`, `fetch_queue_with_categories`, bounded subtree inspection (size, partial
//! markers, latest mtime), and configured category subdirectory scanning. Does *not* own watch
//! folder writes or deletion (`blackhole::mod`).
//! Invariants: rejects symlink entries/roots, skips in-progress markers, and marks entries
//! modified within the last 30 seconds (or containing nested partial markers) as `"downloading"`.

use std::path::Path;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};

use crate::downloads::{ClientConnection, QueueItem, client_protocol};

use super::validate_and_resolve_dir;

const MAX_QUEUE_ENTRIES: usize = 5_000;
const MAX_SUBTREE_DEPTH: usize = 4;
const MAX_SUBTREE_ENTRIES: usize = 500;
const WRITE_STABILITY_QUIET_PERIOD: Duration = Duration::from_secs(30);

/// Returns `true` for active unpack/download partial markers that must block completion.
pub(super) fn is_partial_marker(name: &str) -> bool {
    if name.starts_with("_UNPACK_") {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".part")
        || lower.ends_with(".tmp")
        || lower.ends_with(".!qb")
        || lower.ends_with(".crdownload")
        || lower.ends_with(".aria2")
        || lower.ends_with(".filepart")
        || lower.ends_with(".!ut")
}

pub(super) fn should_skip_queue_entry(name: &str) -> bool {
    if name.starts_with('.') || is_partial_marker(name) {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".torrent") || lower.ends_with(".nzb") || lower.ends_with(".magnet")
}

struct EntryStats {
    size_bytes: u64,
    latest_mtime: Option<SystemTime>,
    has_partial_marker: bool,
}

fn inspect_entry_subtree(path: &Path, is_file: bool, meta_len: u64, meta_mtime: Option<SystemTime>) -> EntryStats {
    if is_file {
        return EntryStats {
            size_bytes: meta_len,
            latest_mtime: meta_mtime,
            has_partial_marker: false,
        };
    }
    let mut size_bytes = 0u64;
    let mut latest_file_mtime: Option<SystemTime> = None;
    let mut has_partial_marker = false;
    let mut visited = 0usize;
    let mut stack = vec![(path.to_path_buf(), 0usize)];

    while let Some((dir, depth)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for child_res in rd {
            if visited >= MAX_SUBTREE_ENTRIES {
                break;
            }
            let Ok(child) = child_res else {
                continue;
            };
            visited += 1;
            let name = child.file_name().to_string_lossy().to_string();
            if is_partial_marker(&name) {
                has_partial_marker = true;
                continue;
            }
            if should_skip_queue_entry(&name) {
                continue;
            }
            let child_path = child.path();
            let Ok(cmeta) = std::fs::symlink_metadata(&child_path) else {
                continue;
            };
            if cmeta.file_type().is_symlink() {
                continue;
            }
            if cmeta.is_file() {
                if let Ok(mt) = cmeta.modified() {
                    latest_file_mtime = Some(match latest_file_mtime {
                        Some(prev) => prev.max(mt),
                        None => mt,
                    });
                }
                size_bytes = size_bytes.saturating_add(cmeta.len());
            } else if cmeta.is_dir() && depth < MAX_SUBTREE_DEPTH {
                stack.push((child_path, depth + 1));
            }
        }
        if visited >= MAX_SUBTREE_ENTRIES {
            break;
        }
    }

    EntryStats {
        size_bytes,
        latest_mtime: latest_file_mtime.or(meta_mtime),
        has_partial_marker,
    }
}

struct ScanContext<'a> {
    completed_canonical: &'a Path,
    client_id: &'a str,
    client_name: &'a str,
    client_type: marquee_domain::DownloadClientType,
    protocol: marquee_domain::DownloadProtocol,
    now: SystemTime,
}

fn scan_dir_entry(
    ctx: &ScanContext<'_>,
    entry_path: &Path,
    name: String,
    category: Option<String>,
) -> Option<QueueItem> {
    if should_skip_queue_entry(&name) {
        return None;
    }
    let sym_meta = std::fs::symlink_metadata(entry_path).ok()?;
    if sym_meta.file_type().is_symlink() {
        tracing::warn!(
            path = %entry_path.display(),
            "ignoring symlink inside Blackhole completed folder"
        );
        return None;
    }
    let resolved = std::fs::canonicalize(entry_path).ok()?;
    if !resolved.starts_with(ctx.completed_canonical) || resolved == ctx.completed_canonical {
        tracing::warn!(
            path = %entry_path.display(),
            "ignoring entry resolving outside Blackhole completed folder"
        );
        return None;
    }
    let stats = inspect_entry_subtree(
        &resolved,
        sym_meta.is_file(),
        sym_meta.len(),
        sym_meta.modified().ok(),
    );
    let recently_modified = stats
        .latest_mtime
        .and_then(|mt| ctx.now.duration_since(mt).ok())
        .is_some_and(|age| age < WRITE_STABILITY_QUIET_PERIOD);
    let is_settling = stats.has_partial_marker || recently_modified;
    let (status, progress_pct, remaining_bytes) = if is_settling {
        ("downloading".to_string(), 99.0, 0)
    } else {
        ("completed".to_string(), 100.0, 0)
    };

    Some(QueueItem {
        client_id: ctx.client_id.to_string(),
        client_name: ctx.client_name.to_string(),
        client_type: ctx.client_type,
        protocol: ctx.protocol,
        external_id: name.clone(),
        title: name,
        category,
        labels: Vec::new(),
        status,
        status_detail: is_settling.then(|| {
            if stats.has_partial_marker {
                "Waiting for unpack/partial markers to clear".to_string()
            } else {
                "Waiting for file writes to settle".to_string()
            }
        }),
        size_bytes: stats.size_bytes,
        remaining_bytes,
        progress_pct,
        download_speed_bps: 0,
        eta_seconds: None,
        seed_ratio: None,
        seed_time_secs: None,
        is_metadata_stalled: false,
        is_stalled: false,
        seeder_count: None,
        remote_output_path: Some(resolved.to_string_lossy().to_string()),
        mapped_output_path: None,
        output_path_is_shared_root: false,
        fatal_tracker_error: None,
        is_actively_uploading: false,
        error_message: None,
    })
}

pub async fn fetch_queue(
    conn: &ClientConnection,
    client_id: &str,
    client_name: &str,
) -> Result<Vec<QueueItem>> {
    fetch_queue_with_categories(conn, client_id, client_name, &[]).await
}

pub async fn fetch_queue_with_categories(
    conn: &ClientConnection,
    client_id: &str,
    client_name: &str,
    categories: &[String],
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
    let clean_cats: Vec<String> = categories
        .iter()
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty())
        .collect();

    tokio::task::spawn_blocking(move || -> Result<Vec<QueueItem>> {
        let ctx = ScanContext {
            completed_canonical: &completed_canonical,
            client_id: &client_id_owned,
            client_name: &client_name_owned,
            client_type,
            protocol,
            now: SystemTime::now(),
        };
        let mut items = Vec::new();
        let read_dir = std::fs::read_dir(&completed_canonical).with_context(|| {
            format!(
                "Failed to read completed folder {}",
                completed_canonical.display()
            )
        })?;
        for entry_res in read_dir.take(MAX_QUEUE_ENTRIES) {
            if items.len() >= MAX_QUEUE_ENTRIES {
                break;
            }
            let Ok(entry) = entry_res else {
                continue;
            };
            let name = entry.file_name().to_string_lossy().to_string();
            let path = entry.path();
            if let Some(matched_cat) = clean_cats
                .iter()
                .find(|cat| cat.eq_ignore_ascii_case(&name))
                && let Ok(sym_meta) = std::fs::symlink_metadata(&path)
                && !sym_meta.file_type().is_symlink()
                && sym_meta.is_dir()
                && let Ok(sub_rd) = std::fs::read_dir(&path)
            {
                for child_res in sub_rd.take(MAX_QUEUE_ENTRIES - items.len()) {
                    let Ok(child) = child_res else {
                        continue;
                    };
                    let child_name = child.file_name().to_string_lossy().to_string();
                    if let Some(item) = scan_dir_entry(
                        &ctx,
                        &child.path(),
                        child_name,
                        Some(matched_cat.clone()),
                    ) {
                        items.push(item);
                    }
                }
                continue;
            }

            if let Some(item) = scan_dir_entry(&ctx, &path, name, None) {
                items.push(item);
            }
        }
        Ok(items)
    })
    .await
    .context("Blackhole queue scan task panicked")?
}
