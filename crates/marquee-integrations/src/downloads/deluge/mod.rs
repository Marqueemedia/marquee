//! Deluge Web JSON-RPC (`/json`) download client adapter.
//!
//! Owns torrent submission, Label-plugin category assignment, queue/file queries, removal,
//! seed-ratio updates, and `core.move_storage` relocation. Does *not* own cookie auth, reconnect,
//! or RPC transport (`deluge::rpc`), payload prefetch (`downloads::payload`), or CDH orchestration.
//! Invariants: passes `stop_at_ratio`/`stop_ratio` inline on add; validates 40/64-char hex hashes;
//! treats `core.add_torrent_url` returning `null` as an error while falling back to infohash on
//! `file`/`magnet` duplicates.

mod rpc;

#[cfg(test)]
mod tests;

use anyhow::{Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use serde_json::{Value, json};

use marquee_domain::{DownloadClientType, DownloadProtocol};

use self::rpc::{DelugeRpcError, rpc_call, rpc_call_read, rpc_call_typed};
use crate::downloads::{
    AddDownloadRequest, ClientConnection, ClientTestResult, QueueItem, TorrentFileEntry,
    extract_magnet_infohash, extract_torrent_infohash, join_safe_output_path,
    sanitize_torrent_filename, starts_with_ascii_ci, validate_torrent_hash,
};
use crate::http::{HttpClientFactory, redact_secrets_in_text};
use crate::resilience::HttpResilience;

pub async fn test(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    resilience: &HttpResilience,
) -> Result<ClientTestResult> {
    let version_val = match rpc_call_read(
        http,
        factory,
        conn,
        resilience,
        "daemon.get_version",
        &json!([]),
    )
    .await
    {
        Ok(v) => v,
        Err(v2_err) => rpc_call_read(http, factory, conn, resilience, "daemon.info", &json!([]))
            .await
            .map_err(|v1_err| {
                anyhow::anyhow!(
                    "Deluge Web UI authenticated, but daemon version check failed (is deluged connected?): {v2_err}; fallback daemon.info: {v1_err}"
                )
            })?,
    };
    let version = version_val
        .as_str()
        .map(str::to_string)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "connected".to_string());

    Ok(ClientTestResult {
        ok: true,
        client_type: DownloadClientType::Deluge,
        version: Some(version.clone()),
        message: format!("Connected to Deluge ({version})"),
    })
}

pub fn sanitize_deluge_label(raw: &str) -> Option<String> {
    let out: String = raw
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-'))
        .collect();
    (!out.is_empty()).then_some(out)
}

pub async fn add_download(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    add: &AddDownloadRequest,
) -> Result<Option<String>> {
    let valid_url = if add.torrent_bytes.is_none() {
        Some(crate::downloads::validate_download_url(&add.download_url, true)?)
    } else {
        None
    };
    let ratio_opt = add.seed_ratio_limit.filter(|r| r.is_finite() && *r >= 0.0);
    let mut options = json!({ "add_paused": add.paused });
    if let Some(ratio) = ratio_opt {
        options["stop_at_ratio"] = json!(true);
        options["stop_ratio"] = json!(ratio);
    }

    let (method, params, is_url_add) = if let Some(bytes) = &add.torrent_bytes {
        let filename = sanitize_torrent_filename(&add.title);
        (
            "core.add_torrent_file",
            json!([filename, BASE64_STANDARD.encode(bytes), options]),
            false,
        )
    } else {
        let trimmed_url = valid_url.unwrap_or(add.download_url.trim());
        if starts_with_ascii_ci(trimmed_url, b"magnet:") {
            (
                "core.add_torrent_magnet",
                json!([trimmed_url, options]),
                false,
            )
        } else {
            ("core.add_torrent_url", json!([trimmed_url, options]), true)
        }
    };

    let hash_val = rpc_call(http, factory, conn, method, &params).await?;

    let hash = match hash_val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
        Some(h) => Some(h.to_string()),
        None => {
            if is_url_add {
                bail!("Deluge core.add_torrent_url returned null (failed to fetch or add torrent)");
            }
            // `file`/`magnet` returns null on duplicate adds; recover local infohash if present.
            let candidate = add
                .torrent_bytes
                .as_deref()
                .and_then(extract_torrent_infohash)
                .or_else(|| extract_magnet_infohash(&add.download_url));
            if let Some(ref h) = candidate {
                let exists = rpc_call(
                    http,
                    factory,
                    conn,
                    "core.get_torrent_status",
                    &json!([h, ["name"]]),
                )
                .await
                .is_ok_and(|v| v.as_object().is_some_and(|o| !o.is_empty()));
                if exists { Some(h.clone()) } else { None }
            } else {
                None
            }
        }
    };

    if let Some(ref h) = hash
        && let Some(cat_label) = sanitize_deluge_label(&add.category)
    {
        let label_plugin_missing =
            match rpc_call_typed(http, factory, conn, None, "label.add", &json!([cat_label])).await
            {
                Ok(_) => false,
                Err(DelugeRpcError::UnknownMethod(_)) => true,
                Err(err) => {
                    tracing::debug!(
                        label = %cat_label,
                        error = %redact_secrets_in_text(&err.into_anyhow().to_string()),
                        "Deluge label.add skipped"
                    );
                    false
                }
            };
        if !label_plugin_missing
            && let Err(err) = rpc_call(
                http,
                factory,
                conn,
                "label.set_torrent",
                &json!([h, cat_label]),
            )
            .await
        {
            tracing::warn!(
                hash = %h,
                label = %cat_label,
                error = %redact_secrets_in_text(&err.to_string()),
                "Deluge label.set_torrent failed"
            );
        }
    }

    Ok(hash)
}

fn truncate_redacted(raw: &str, max_chars: usize) -> String {
    let redacted = redact_secrets_in_text(raw.trim());
    redacted.chars().take(max_chars).collect()
}

fn extract_deluge_fatal_tracker_error(t: &Value) -> Option<String> {
    // Deluge's summary `tracker_status` reflects only a single tracker; fail safe on
    // multi-tracker torrents so a healthy secondary tracker never gets reaped.
    if t.get("trackers")
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.len() > 1)
    {
        return None;
    }
    let tracker_status = t
        .get("tracker_status")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let msg = t
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    tracker_status
        .filter(|m| crate::downloads::is_fatal_tracker_error(m))
        .or_else(|| msg.filter(|m| crate::downloads::is_fatal_tracker_error(m)))
        .map(|m| truncate_redacted(m, 256))
}

pub async fn fetch_fatal_tracker_error(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    resilience: &HttpResilience,
    external_id: &str,
) -> Result<Option<String>> {
    let hash = validate_torrent_hash(external_id, true, false)?;
    let val = rpc_call_read(
        http,
        factory,
        conn,
        resilience,
        "core.get_torrent_status",
        &json!([hash, ["tracker_status", "message", "trackers"]]),
    )
    .await?;
    Ok(extract_deluge_fatal_tracker_error(&val))
}

pub async fn fetch_queue(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    resilience: &HttpResilience,
    client_id: &str,
    client_name: &str,
) -> Result<Vec<QueueItem>> {
    let result = rpc_call_read(
        http,
        factory,
        conn,
        resilience,
        "core.get_torrents_status",
        &json!([
            {},
            [
                "name",
                "state",
                "total_size",
                "total_remaining",
                "progress",
                "download_payload_rate",
                "eta",
                "ratio",
                "seeding_time",
                "num_seeds",
                "total_seeds",
                "save_path",
                "label",
                "message",
                "tracker_status",
                "trackers"
            ]
        ]),
    )
    .await?;

    let Some(map) = result.as_object() else {
        return Ok(Vec::new());
    };

    Ok(map
        .iter()
        .map(|(hash, t)| {
            let raw_name = t.get("name").and_then(Value::as_str).unwrap_or("");
            let name = if raw_name.trim().is_empty() {
                "Unknown".to_string()
            } else {
                raw_name.to_string()
            };
            let state = t.get("state").and_then(Value::as_str).unwrap_or("");
            let raw_progress = t.get("progress").and_then(Value::as_f64).unwrap_or(0.0);
            let progress = if raw_progress.is_finite() {
                raw_progress
            } else {
                0.0
            };
            let total_size = t.get("total_size").and_then(Value::as_u64).unwrap_or(0);
            let remaining = t
                .get("total_remaining")
                .and_then(Value::as_u64)
                .unwrap_or_else(|| {
                    ((total_size as f64) * (1.0 - (progress / 100.0).clamp(0.0, 1.0))) as u64
                });
            let raw_msg = t
                .get("message")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let fatal_tracker = extract_deluge_fatal_tracker_error(t);
            let fatal_tracker_msg = if progress < 100.0 {
                fatal_tracker.as_deref()
            } else {
                None
            };
            let status = if state == "Error" || fatal_tracker_msg.is_some() {
                "failed"
            } else {
                match state {
                    "Moving" => "moving",
                    "Checking" => "verifying",
                    "Paused" if progress >= 100.0 => "completed",
                    "Paused" => "paused",
                    "Seeding" => "seeding",
                    "Allocating" => "queued",
                    "Queued" if progress >= 100.0 => "seeding",
                    "Queued" => "queued",
                    _ => "downloading",
                }
            };
            let save_path = t
                .get("save_path")
                .and_then(Value::as_str)
                .and_then(|dir| join_safe_output_path(dir, raw_name));
            let error_message = if status == "failed" {
                if let Some(tmsg) = fatal_tracker_msg {
                    Some(format!("Tracker error: {}", redact_secrets_in_text(tmsg)))
                } else {
                    raw_msg.map(redact_secrets_in_text)
                }
            } else {
                None
            };

            let dl_rate = t
                .get("download_payload_rate")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let is_metadata_stalled = state == "Downloading" && total_size == 0;
            let is_stalled =
                state == "Downloading" && dl_rate == 0 && progress < 100.0 && !is_metadata_stalled;
            let connected_seeds = t
                .get("num_seeds")
                .and_then(Value::as_i64)
                .filter(|&n| n >= 0)
                .map(|n| n as i32);
            let swarm_seeds = t
                .get("total_seeds")
                .and_then(Value::as_i64)
                .filter(|&n| n >= 0)
                .map(|n| n as i32);
            let seeder_count = match (connected_seeds, swarm_seeds) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            };

            QueueItem {
                client_id: client_id.to_string(),
                client_name: client_name.to_string(),
                client_type: DownloadClientType::Deluge,
                protocol: DownloadProtocol::Torrent,
                external_id: hash.clone(),
                title: name,
                category: t
                    .get("label")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                labels: Vec::new(),
                status: status.to_string(),
                status_detail: None,
                size_bytes: total_size,
                remaining_bytes: remaining,
                progress_pct: progress.clamp(0.0, 100.0),
                download_speed_bps: dl_rate,
                eta_seconds: t.get("eta").and_then(Value::as_i64).filter(|&e| e > 0),
                seed_ratio: t
                    .get("ratio")
                    .and_then(Value::as_f64)
                    .filter(|r| r.is_finite() && *r >= 0.0),
                seed_time_secs: t
                    .get("seeding_time")
                    .and_then(Value::as_i64)
                    .filter(|s| *s >= 0),
                is_metadata_stalled,
                is_stalled,
                seeder_count,
                remote_output_path: save_path,
                mapped_output_path: None,
                output_path_is_shared_root: false,
                fatal_tracker_error: fatal_tracker,
                is_actively_uploading: false,
                error_message,
            }
        })
        .collect())
}

pub async fn remove_download(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    external_id: &str,
    delete_files: bool,
) -> Result<()> {
    let hash = validate_torrent_hash(external_id, true, false)?;
    let val = rpc_call(
        http,
        factory,
        conn,
        "core.remove_torrent",
        &json!([hash, delete_files]),
    )
    .await?;
    if val.as_bool() == Some(false) {
        bail!("Deluge failed to remove torrent '{hash}'");
    }
    Ok(())
}

pub async fn fetch_torrent_files(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    resilience: &HttpResilience,
    external_id: &str,
) -> Result<Vec<TorrentFileEntry>> {
    let hash = validate_torrent_hash(external_id, true, false)?;
    let val = rpc_call_read(
        http,
        factory,
        conn,
        resilience,
        "core.get_torrent_status",
        &json!([hash, ["files"]]),
    )
    .await?;

    let mut out = Vec::new();
    if let Some(files) = val.get("files").and_then(Value::as_array) {
        for f in files {
            if let Some(p) = f.get("path").and_then(Value::as_str) {
                out.push(TorrentFileEntry {
                    path: p.to_string(),
                    size_bytes: f.get("size").and_then(Value::as_u64).unwrap_or(0),
                });
            }
        }
    }
    Ok(out)
}

pub async fn relocate_download(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    external_id: &str,
    destination_path: &str,
) -> Result<()> {
    let hash = validate_torrent_hash(external_id, true, false)?;
    let clean_dest = destination_path.trim();
    if clean_dest.is_empty() || clean_dest.chars().any(char::is_control) {
        bail!("Destination path must be non-empty and free of control characters");
    }
    rpc_call(
        http,
        factory,
        conn,
        "core.move_storage",
        &json!([[hash], clean_dest]),
    )
    .await?;
    Ok(())
}

pub async fn set_seed_limits(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    external_id: &str,
    ratio: Option<f64>,
    _mins: Option<i32>,
) -> Result<()> {
    let hash = validate_torrent_hash(external_id, true, false)?;
    if let Some(r) = ratio.filter(|r| r.is_finite() && *r >= 0.0) {
        rpc_call(
            http,
            factory,
            conn,
            "core.set_torrent_options",
            &json!([[hash], {
                "stop_at_ratio": true,
                "stop_ratio": r
            }]),
        )
        .await?;
    }
    Ok(())
}
