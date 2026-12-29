//! rTorrent XML-RPC download client adapter.
//!
//! Owns `system.client_version`, `load.raw_start`/`load.start`, `d.multicall2` queue polling,
//! file listing, and `d.erase`. Does *not* own XML-RPC encoding/parsing (`rtorrent::xmlrpc`),
//! payload prefetch (`downloads::payload`), or CDH orchestration (`marquee-core`).
//! Invariants: fetches `d.is_multi_file=` so stopped multi-file torrents (`d.base_path == ""`) do
//! not double-nest directories; normalizes hashes to 40-char uppercase hex; validates inline
//! `d.custom1.set=...` categories against command injection.

mod xmlrpc;

#[cfg(test)]
mod tests;

use anyhow::{Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};

use marquee_domain::{DownloadClientType, DownloadProtocol};

use self::xmlrpc::{XmlParam, XmlVal, xmlrpc_call, xmlrpc_call_read, xmlrpc_call_typed};
use crate::downloads::{
    AddDownloadRequest, ClientConnection, ClientTestResult, QueueItem, TorrentFileEntry,
    extract_magnet_infohash, extract_torrent_infohash, join_safe_output_path,
    validate_torrent_hash,
};
use crate::http::redact_secrets_in_text;
use crate::resilience::HttpResilience;

pub async fn test(
    http: &reqwest::Client,
    conn: &ClientConnection,
    resilience: &HttpResilience,
) -> Result<ClientTestResult> {
    let version = xmlrpc_call_read(http, conn, resilience, "system.client_version", &[])
        .await?
        .as_str()
        .trim()
        .to_string();
    let version_opt = (!version.is_empty()).then_some(version.clone());
    Ok(ClientTestResult {
        ok: true,
        client_type: DownloadClientType::Rtorrent,
        version: version_opt,
        message: if version.is_empty() {
            "Connected to rTorrent XML-RPC".to_string()
        } else {
            format!("Connected to rTorrent {version}")
        },
    })
}

/// Strictly validate an inline category token passed to `d.custom1.set=...` to prevent
/// rTorrent command substitution (`$execute2=...`, `,`, `{`, `}`, whitespace, etc.).
fn validate_inline_category(raw: &str) -> Result<Option<String>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > 64
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        bail!(
            "Invalid rTorrent category '{trimmed}': only ASCII letters, digits, '-', '_', and '.' are allowed"
        );
    }
    Ok(Some(trimmed.to_string()))
}

fn validate_rtorrent_hash(external_id: &str) -> Result<String> {
    validate_torrent_hash(external_id, true, true)
        .map_err(|_| anyhow::anyhow!("Invalid rTorrent infohash '{external_id}'"))
}

pub async fn add_download(
    http: &reqwest::Client,
    conn: &ClientConnection,
    add: &AddDownloadRequest,
) -> Result<Option<String>> {
    let safe_cat = validate_inline_category(&add.category)?;
    let cat_cmd = safe_cat.map(|c| format!("d.custom1.set={c}"));

    if let Some(bytes) = &add.torrent_bytes {
        let method = if add.paused {
            "load.raw"
        } else {
            "load.raw_start"
        };
        let mut params: Vec<XmlParam<'_>> = vec![
            XmlParam::Str(""),
            XmlParam::Base64(BASE64_STANDARD.encode(bytes)),
        ];
        if let Some(ref cmd) = cat_cmd {
            params.push(XmlParam::Str(cmd.as_str()));
        }
        xmlrpc_call_typed(http, conn, method, &params).await?;
    } else {
        let valid_url = crate::downloads::validate_download_url(&add.download_url, true)?;
        let method = if add.paused {
            "load.normal"
        } else {
            "load.start"
        };
        let mut params: Vec<&str> = vec!["", valid_url];
        if let Some(ref cmd) = cat_cmd {
            params.push(cmd.as_str());
        }
        xmlrpc_call(http, conn, method, &params).await?;
    }

    let external_id = add
        .torrent_bytes
        .as_deref()
        .and_then(extract_torrent_infohash)
        .or_else(|| extract_magnet_infohash(&add.download_url));
    Ok(external_id)
}

fn truncate_redacted(raw: &str, max_chars: usize) -> String {
    let redacted = redact_secrets_in_text(raw.trim());
    redacted.chars().take(max_chars).collect()
}

fn extract_rtorrent_fatal_tracker_error(message: &str) -> Option<String> {
    let trimmed = message.trim();
    if trimmed.to_ascii_lowercase().starts_with("tracker:")
        && crate::downloads::is_fatal_tracker_error(trimmed)
    {
        Some(truncate_redacted(trimmed, 256))
    } else {
        None
    }
}

pub async fn fetch_fatal_tracker_error(
    http: &reqwest::Client,
    conn: &ClientConnection,
    resilience: &HttpResilience,
    external_id: &str,
) -> Result<Option<String>> {
    let hash = validate_rtorrent_hash(external_id)?;
    let val = xmlrpc_call_read(http, conn, resilience, "d.message", &[hash.as_str()]).await?;
    let Some(msg) = extract_rtorrent_fatal_tracker_error(&val.as_str()) else {
        return Ok(None);
    };
    // Verify every enabled tracker is failing via `t.multicall` so multi-tracker seeds stay alive.
    let trackers = xmlrpc_call_read(
        http,
        conn,
        resilience,
        "t.multicall",
        &[
            hash.as_str(),
            "",
            "t.is_enabled=",
            "t.failed_counter=",
            "t.success_counter=",
        ],
    )
    .await?;
    let XmlVal::Array(rows) = trackers else {
        return Ok(None);
    };
    let mut enabled_count = 0usize;
    for row in rows {
        let XmlVal::Array(cols) = row else {
            continue;
        };
        if cols.len() < 3 {
            continue;
        }
        let is_enabled = cols[0].as_i64() != 0;
        if !is_enabled {
            continue;
        }
        enabled_count += 1;
        let failed_counter = cols[1].as_i64();
        let success_counter = cols[2].as_i64();
        if failed_counter <= 0 || (success_counter > 0 && failed_counter == 0) {
            return Ok(None);
        }
    }
    if enabled_count == 0 {
        return Ok(None);
    }
    Ok(Some(msg))
}

pub async fn fetch_queue(
    http: &reqwest::Client,
    conn: &ClientConnection,
    resilience: &HttpResilience,
    client_id: &str,
    client_name: &str,
) -> Result<Vec<QueueItem>> {
    let val = xmlrpc_call_read(
        http,
        conn,
        resilience,
        "d.multicall2",
        &[
            "",
            "main",
            "d.hash=",
            "d.name=",
            "d.custom1=",
            "d.size_bytes=",
            "d.left_bytes=",
            "d.down.rate=",
            "d.ratio=",
            "d.complete=",
            "d.is_active=",
            "d.directory=",
            "d.base_path=",
            "d.message=",
            "d.hashing=",
            "d.is_meta=",
            "d.peers_complete=",
            "d.timestamp.finished=",
            "d.is_multi_file=",
        ],
    )
    .await?;

    let XmlVal::Array(rows) = val else {
        return Ok(Vec::new());
    };

    let now_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let XmlVal::Array(cols) = row else {
            continue;
        };
        if cols.len() < 12 {
            continue;
        }
        let hash = cols[0].as_str();
        let name = cols[1].as_str();
        let category = cols[2].as_str().trim().to_string();
        let size_bytes = cols[3].as_i64().max(0) as u64;
        let left_bytes = cols[4].as_i64().max(0) as u64;
        let down_rate = cols[5].as_i64().max(0) as u64;
        let ratio_permille = cols[6].as_i64();
        let complete = cols[7].as_i64() == 1;
        let is_active = cols[8].as_i64() == 1;
        let directory = cols[9].as_str();
        let base_path = cols[10].as_str();
        let message = cols[11].as_str().trim().to_string();
        let hashing = cols.get(12).is_some_and(|v| v.as_i64() > 0);
        let is_meta = cols.get(13).is_some_and(|v| v.as_i64() == 1);
        let seeder_count = cols
            .get(14)
            .map(|v| v.as_i64())
            .filter(|&n| n >= 0)
            .map(|n| n as i32);
        let finished_ts = cols.get(15).map(XmlVal::as_i64).unwrap_or(0);
        let is_multi_file = cols.get(16).is_some_and(|v| v.as_i64() == 1);
        let seed_time_secs = if complete && finished_ts > 0 && now_unix >= finished_ts {
            Some(now_unix - finished_ts)
        } else {
            None
        };

        let progress_pct = if size_bytes > 0 {
            (((size_bytes.saturating_sub(left_bytes)) as f64 / size_bytes as f64) * 100.0)
                .clamp(0.0, 100.0)
        } else if complete {
            100.0
        } else {
            0.0
        };

        let status = if is_fatal_rtorrent_message(&message, complete, is_active) {
            "failed"
        } else if hashing {
            "verifying"
        } else if complete && is_active {
            "seeding"
        } else if complete {
            "completed"
        } else if !is_active {
            "paused"
        } else {
            "downloading"
        };

        let output_path = resolve_output_path(&base_path, &directory, &name, is_multi_file);

        let eta_seconds = if down_rate > 0 && left_bytes > 0 {
            Some((left_bytes / down_rate) as i64)
        } else {
            None
        };

        out.push(QueueItem {
            client_id: client_id.to_string(),
            client_name: client_name.to_string(),
            client_type: DownloadClientType::Rtorrent,
            protocol: DownloadProtocol::Torrent,
            external_id: hash,
            title: name,
            category: (!category.is_empty()).then_some(category),
            labels: Vec::new(),
            status: status.to_string(),
            status_detail: None,
            size_bytes,
            remaining_bytes: left_bytes,
            progress_pct,
            download_speed_bps: down_rate,
            eta_seconds,
            seed_ratio: (ratio_permille >= 0).then_some(ratio_permille as f64 / 1000.0),
            seed_time_secs,
            is_metadata_stalled: is_meta && is_active,
            is_stalled: !complete && !hashing && !is_meta && is_active && down_rate == 0,
            seeder_count,
            remote_output_path: output_path,
            mapped_output_path: None,
            output_path_is_shared_root: false,
            fatal_tracker_error: None,
            is_actively_uploading: false,
            error_message: (status == "failed").then(|| redact_secrets_in_text(&message)),
        });
    }

    Ok(out)
}

pub async fn remove_download(
    http: &reqwest::Client,
    conn: &ClientConnection,
    external_id: &str,
    delete_files: bool,
) -> Result<()> {
    let hash = validate_rtorrent_hash(external_id)?;
    if delete_files {
        // Best-effort stop before erase so open file handles release prior to local cleanup.
        let _ = xmlrpc_call(http, conn, "d.stop", &[hash.as_str()]).await;
        tracing::warn!(
            hash,
            "rTorrent XML-RPC d.erase removes the torrent from the client without deleting local files on disk"
        );
    }
    xmlrpc_call(http, conn, "d.erase", &[hash.as_str()]).await?;
    Ok(())
}

pub async fn fetch_torrent_files(
    http: &reqwest::Client,
    conn: &ClientConnection,
    resilience: &HttpResilience,
    external_id: &str,
) -> Result<Vec<TorrentFileEntry>> {
    let hash = validate_rtorrent_hash(external_id)?;
    let val = xmlrpc_call_read(
        http,
        conn,
        resilience,
        "f.multicall",
        &[hash.as_str(), "", "f.path=", "f.size_bytes="],
    )
    .await?;

    let XmlVal::Array(rows) = val else {
        return Ok(Vec::new());
    };

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let XmlVal::Array(cols) = row else {
            continue;
        };
        if cols.len() >= 2 {
            out.push(TorrentFileEntry {
                path: cols[0].as_str(),
                size_bytes: cols[1].as_i64().max(0) as u64,
            });
        }
    }
    Ok(out)
}

pub async fn relocate_download(
    _http: &reqwest::Client,
    _conn: &ClientConnection,
    _external_id: &str,
    _destination_path: &str,
) -> Result<()> {
    bail!(
        "rTorrent XML-RPC relocate is unsupported (d.directory.set updates metadata without moving existing files)"
    )
}

fn resolve_output_path(
    base_path: &str,
    directory: &str,
    name: &str,
    is_multi_file: bool,
) -> Option<String> {
    let primary = base_path.trim();
    if !primary.is_empty() {
        return Some(primary.to_string());
    }
    let dir = directory.trim();
    if dir.is_empty() {
        return None;
    }
    // For stopped multi-file torrents, rTorrent's `d.directory` already includes the torrent folder.
    if is_multi_file {
        return Some(dir.to_string());
    }
    join_safe_output_path(dir, name)
}

/// Returns true for fatal local rTorrent errors (e.g. disk full / storage / hash errors)
/// or permanent release-specific tracker rejections while incomplete. Skips `Tracker:` warnings
/// once `complete == true`, while still flagging local storage/hash failures when stopped.
fn is_fatal_rtorrent_message(message: &str, complete: bool, is_active: bool) -> bool {
    let trimmed = message.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("tracker:") {
        if complete {
            return false;
        }
        return crate::downloads::is_fatal_tracker_error(trimmed);
    }
    !is_active
        && (lower.contains("storage error")
            || lower.contains("no space")
            || lower.contains("disk full")
            || lower.contains("permission denied")
            || lower.contains("hash check")
            || lower.contains("error"))
}
