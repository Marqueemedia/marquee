//! qBittorrent queue polling, torrent file listing, and tracker error inspection.
//!
//! Owns paginated `/api/v2/torrents/info`, `/api/v2/torrents/files`, `/api/v2/torrents/trackers`,
//! qBittorrent state mapping, and safe output path resolution. Does *not* own authentication
//! (`qbittorrent::auth`) or mutating torrent actions (`qbittorrent::mod`).
//! Invariants: guards `progress`/`ratio` with `is_finite()`, checks circuit breakers on read-only
//! calls, and ignores tracker errors while any real tracker is still active/updating.

use std::collections::HashSet;

use anyhow::{Context, Result, bail};
use reqwest::StatusCode;
use serde::Deserialize;

use marquee_domain::{DownloadClientType, DownloadProtocol};

use super::auth::{apply_auth, clean_base, send_authed_read, validate_qbit_hash};
use super::truncate_redacted;
use crate::downloads::{
    ClientConnection, QueueItem, TorrentFileEntry, is_fatal_tracker_error, join_safe_output_path,
};
use crate::http::{DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, read_limited_json};
use crate::resilience::HttpResilience;

#[derive(Deserialize)]
struct QbitTorrentFile {
    name: String,
    #[serde(default)]
    size: u64,
}

#[derive(Deserialize)]
struct QbitTracker {
    #[serde(default)]
    url: String,
    #[serde(default)]
    status: i32,
    #[serde(default)]
    msg: String,
}

#[derive(Deserialize)]
struct QbitTorrentInfo {
    hash: String,
    #[serde(default)]
    infohash_v1: String,
    #[serde(default)]
    infohash_v2: String,
    name: String,
    #[serde(default)]
    category: String,
    #[serde(default)]
    tags: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    size: i64,
    #[serde(default)]
    amount_left: i64,
    #[serde(default)]
    progress: f64,
    #[serde(default)]
    dlspeed: i64,
    #[serde(default)]
    upspeed: i64,
    #[serde(default)]
    eta: i64,
    #[serde(default)]
    ratio: Option<f64>,
    #[serde(default)]
    seeding_time: Option<i64>,
    #[serde(default)]
    num_seeds: Option<i32>,
    #[serde(default)]
    num_complete: Option<i32>,
    #[serde(default)]
    content_path: String,
    #[serde(default)]
    save_path: String,
}

const QBIT_QUEUE_PAGE_SIZE: usize = 500;
const QBIT_QUEUE_MAX_PAGES: usize = 200;

fn resolve_qbit_external_id(hash: &str, infohash_v1: &str, infohash_v2: &str) -> String {
    let v1 = infohash_v1.trim();
    let v2 = infohash_v2.trim();
    if v1.is_empty() && v2.len() == 64 && v2.bytes().all(|b| b.is_ascii_hexdigit()) {
        v2.to_ascii_lowercase()
    } else {
        hash.trim().to_string()
    }
}

pub async fn fetch_queue(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    resilience: &HttpResilience,
    client_id: &str,
    client_name: &str,
) -> Result<Vec<QueueItem>> {
    fetch_queue_paginated(
        http,
        factory,
        conn,
        resilience,
        client_id,
        client_name,
        QBIT_QUEUE_PAGE_SIZE,
    )
    .await
}

pub(super) async fn fetch_queue_paginated(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    resilience: &HttpResilience,
    client_id: &str,
    client_name: &str,
    page_size: usize,
) -> Result<Vec<QueueItem>> {
    let page_size = page_size.max(1);
    let url = format!("{}/api/v2/torrents/info", clean_base(conn));
    let mut items = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let cb_key = format!("qbittorrent:{}", clean_base(conn));
    resilience.check_circuit(&cb_key).await?;

    for page in 0..QBIT_QUEUE_MAX_PAGES {
        let offset = page * page_size;
        let limit_str = page_size.to_string();
        let offset_str = offset.to_string();
        let (res, _) = match send_authed_read(http, factory, conn, |a| {
            apply_auth(
                http.get(&url).query(&[
                    ("sort", "added_on"),
                    ("limit", limit_str.as_str()),
                    ("offset", offset_str.as_str()),
                ]),
                a,
            )
        })
        .await
        {
            Ok(ok) => ok,
            Err(err) => {
                resilience.record_circuit_failure(&cb_key).await;
                return Err(err).context("qBittorrent queue fetch failed");
            }
        };
        if !res.status().is_success() {
            if res.status().is_server_error() || res.status() == StatusCode::TOO_MANY_REQUESTS {
                resilience.record_circuit_failure(&cb_key).await;
            }
            bail!("qBittorrent torrents/info returned HTTP {}", res.status());
        }
        resilience.record_circuit_success(&cb_key).await;
        let rows: Vec<QbitTorrentInfo> = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .context("Invalid qBittorrent JSON")?;
        let fetched_len = rows.len();
        let mut added_on_page = 0usize;

        for t in rows {
            let external_id = resolve_qbit_external_id(&t.hash, &t.infohash_v1, &t.infohash_v2);
            let dedup_key = external_id.to_ascii_lowercase();
            if !seen_ids.insert(dedup_key) {
                continue;
            }
            added_on_page += 1;

            let is_metadata_stalled = matches!(t.state.as_str(), "metaDL" | "forcedMetaDL");
            let safe_progress = if t.progress.is_finite() {
                t.progress
            } else {
                0.0
            };
            let is_stalled = t.state == "stalledDL"
                || (t.state == "forcedDL"
                    && safe_progress < 1.0
                    && t.dlspeed <= 0
                    && t.num_seeds.unwrap_or(0) <= 0);
            let status = map_state(&t.state, safe_progress);
            let output_path = resolve_output_path(&t.content_path, &t.save_path, &t.name);
            let output_path_is_shared_root = is_shared_root_path(&t.content_path, &t.save_path);
            let error_message = if status == "failed" {
                Some(format!("qBittorrent state: {}", t.state))
            } else {
                None
            };
            let labels: Vec<String> = t
                .tags
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            let connected_seeds = t.num_seeds.filter(|s| *s >= 0);
            let swarm_seeds = t.num_complete.filter(|s| *s >= 0);
            let seeder_count = match (connected_seeds, swarm_seeds) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            };
            items.push(QueueItem {
                client_id: client_id.to_string(),
                client_name: client_name.to_string(),
                client_type: DownloadClientType::Qbittorrent,
                protocol: DownloadProtocol::Torrent,
                external_id,
                title: t.name,
                category: if t.category.is_empty() {
                    None
                } else {
                    Some(t.category)
                },
                labels,
                status: status.to_string(),
                status_detail: None,
                size_bytes: t.size.max(0) as u64,
                remaining_bytes: t.amount_left.max(0) as u64,
                progress_pct: (safe_progress * 100.0).clamp(0.0, 100.0),
                download_speed_bps: t.dlspeed.max(0) as u64,
                eta_seconds: if t.eta > 0 && t.eta < 8_640_000 {
                    Some(t.eta)
                } else {
                    None
                },
                seed_ratio: t.ratio.filter(|r| r.is_finite() && *r >= 0.0),
                seed_time_secs: t.seeding_time.filter(|s| *s >= 0),
                is_metadata_stalled,
                is_stalled,
                seeder_count,
                remote_output_path: output_path,
                mapped_output_path: None,
                output_path_is_shared_root,
                fatal_tracker_error: None,
                is_actively_uploading: t.upspeed > 0,
                error_message,
            });
        }

        if fetched_len < page_size || added_on_page == 0 {
            break;
        }
    }

    Ok(items)
}

pub async fn fetch_torrent_files(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    resilience: &HttpResilience,
    external_id: &str,
) -> Result<Vec<TorrentFileEntry>> {
    let hash = validate_qbit_hash(external_id)?;
    let url = format!("{}/api/v2/torrents/files", clean_base(conn));
    let cb_key = format!("qbittorrent:{}", clean_base(conn));
    resilience.check_circuit(&cb_key).await?;
    let (res, _) = send_authed_read(http, factory, conn, |a| {
        apply_auth(http.get(&url).query(&[("hash", hash.as_str())]), a)
    })
    .await
    .context("qBittorrent torrents/files request failed")?;
    if !res.status().is_success() {
        if res.status().is_server_error() || res.status() == StatusCode::TOO_MANY_REQUESTS {
            resilience.record_circuit_failure(&cb_key).await;
        }
        bail!("qBittorrent torrents/files returned HTTP {}", res.status());
    }
    resilience.record_circuit_success(&cb_key).await;
    let rows: Vec<QbitTorrentFile> = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
        .await
        .context("Invalid qBittorrent files JSON")?;
    Ok(rows
        .into_iter()
        .map(|f| TorrentFileEntry {
            path: f.name,
            size_bytes: f.size,
        })
        .collect())
}

pub async fn fetch_fatal_tracker_error(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    resilience: &HttpResilience,
    external_id: &str,
) -> Result<Option<String>> {
    let hash = validate_qbit_hash(external_id)?;
    let url = format!("{}/api/v2/torrents/trackers", clean_base(conn));
    let cb_key = format!("qbittorrent:{}", clean_base(conn));
    resilience.check_circuit(&cb_key).await?;
    let (res, _) = send_authed_read(http, factory, conn, |a| {
        apply_auth(http.get(&url).query(&[("hash", hash.as_str())]), a)
    })
    .await
    .context("qBittorrent torrents/trackers request failed")?;
    if !res.status().is_success() {
        if res.status().is_server_error() || res.status() == StatusCode::TOO_MANY_REQUESTS {
            resilience.record_circuit_failure(&cb_key).await;
        }
        bail!(
            "qBittorrent torrents/trackers returned HTTP {}",
            res.status()
        );
    }
    resilience.record_circuit_success(&cb_key).await;
    let trackers: Vec<QbitTracker> = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
        .await
        .context("Invalid qBittorrent trackers JSON")?;
    let active_trackers: Vec<&QbitTracker> = trackers
        .iter()
        .filter(|t| {
            let u = t.url.trim();
            !u.is_empty() && !u.starts_with("**") && t.status != 0
        })
        .collect();
    // Do not fail while any active tracker is not yet contacted (1), working (2), or updating (3),
    // or if any active tracker is failing only transiently (require ALL active trackers to report
    // a permanent fatal rejection).
    if active_trackers.is_empty()
        || active_trackers
            .iter()
            .any(|t| matches!(t.status, 1..=3))
    {
        return Ok(None);
    }
    if active_trackers
        .iter()
        .all(|t| t.status == 4 && is_fatal_tracker_error(&t.msg))
    {
        return Ok(Some(truncate_redacted(&active_trackers[0].msg, 256)));
    }
    Ok(None)
}

fn norm_compare_path(raw: &str) -> String {
    let replaced = raw.trim().replace('\\', "/");
    if replaced.is_empty() {
        return String::new();
    }
    let trimmed = replaced.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_string()
    } else {
        trimmed.to_string()
    }
}

fn is_windows_like_path(p: &str) -> bool {
    let b = p.as_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
        || (p.starts_with("//") && p.len() > 2 && !p.starts_with("///"))
}

pub(super) fn is_shared_root_path(content_path: &str, save_path: &str) -> bool {
    let cp = norm_compare_path(content_path);
    let sp = norm_compare_path(save_path);
    if cp.is_empty() || sp.is_empty() {
        return false;
    }
    if is_windows_like_path(&cp) || is_windows_like_path(&sp) {
        cp.eq_ignore_ascii_case(&sp)
    } else {
        cp == sp
    }
}

pub(super) fn resolve_output_path(content_path: &str, save_path: &str, name: &str) -> Option<String> {
    let primary = content_path.trim();
    if !primary.is_empty() {
        return Some(primary.to_string());
    }
    join_safe_output_path(save_path, name)
}

pub(super) fn map_state(state: &str, progress: f64) -> &'static str {
    match state {
        "error" | "missingFiles" => "failed",
        "moving" => "moving",
        "checkingDL" | "checkingUP" | "checkingResumeData" => "verifying",
        "pausedDL" | "stoppedDL" => "paused",
        "pausedUP" | "stoppedUP" => "completed",
        "uploading" | "stalledUP" | "forcedUP" | "queuedUP" => "seeding",
        "queuedDL" | "metaDL" | "forcedMetaDL" | "allocating" => "queued",
        "downloading" | "forcedDL" | "stalledDL" => "downloading",
        _ if progress >= 1.0 => "completed",
        _ => "downloading",
    }
}
