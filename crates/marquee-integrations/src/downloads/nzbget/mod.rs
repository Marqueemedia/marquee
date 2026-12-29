//! NZBGet JSON-RPC 1.1 (`/jsonrpc`) download client adapter.
//!
//! Owns HTTP Basic-authenticated JSON-RPC calls for version checks, base64 NZB `append`,
//! concurrent `status` + `listgroups` + `history` polling, targeted `lookup_missing_ids`, and
//! item removal. Does *not* own NZB prefetch (`downloads::payload`) or CDH orchestration.
//! Quirks: merges active groups and history into one queue view; maps `UsenetPriority::Paused` to
//! `AddPaused=true` with priority `0`; requires JSON arrays for `listgroups`/`history`.

use std::collections::HashSet;

use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};

use marquee_domain::{DownloadClientType, DownloadProtocol, UsenetPriority};

use crate::downloads::{
    AddDownloadRequest, ClientConnection, ClientTestResult, QueueItem, sanitize_nzb_filename,
};
use crate::http::{DEFAULT_MAX_RESPONSE_BYTES, read_limited_json, redact_secrets_in_text};
use crate::resilience::HttpResilience;

#[derive(Deserialize)]
struct NzbgetRpcResponse {
    result: Option<Value>,
    error: Option<Value>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct NzbgetStatus {
    #[serde(default)]
    download_rate: u64,
}

#[derive(Default, Deserialize)]
struct NzbgetGroup {
    #[serde(rename = "NZBID", default)]
    nzb_id: i64,
    #[serde(rename = "NZBName", default)]
    nzb_name: String,
    #[serde(rename = "Category", default)]
    category: String,
    #[serde(rename = "Status", default)]
    status: String,
    #[serde(rename = "FileSizeHi")]
    file_size_hi: Option<u64>,
    #[serde(rename = "FileSizeLo")]
    file_size_lo: Option<u64>,
    #[serde(rename = "FileSizeMB", default)]
    file_size_mb: u64,
    #[serde(rename = "RemainingSizeHi")]
    remaining_size_hi: Option<u64>,
    #[serde(rename = "RemainingSizeLo")]
    remaining_size_lo: Option<u64>,
    #[serde(rename = "RemainingSizeMB", default)]
    remaining_size_mb: u64,
    #[serde(rename = "PostStageProgress")]
    post_stage_progress: Option<u64>,
    #[serde(rename = "PostInfoText", default)]
    post_info_text: String,
    #[serde(rename = "DestDir", default)]
    dest_dir: String,
}

#[derive(Default, Deserialize)]
struct NzbgetHistoryEntry {
    #[serde(rename = "NZBID", default)]
    nzb_id: i64,
    #[serde(rename = "Name", default)]
    name: String,
    #[serde(rename = "Category", default)]
    category: String,
    #[serde(rename = "Status", default)]
    status: String,
    #[serde(rename = "FileSizeHi")]
    file_size_hi: Option<u64>,
    #[serde(rename = "FileSizeLo")]
    file_size_lo: Option<u64>,
    #[serde(rename = "FileSizeMB", default)]
    file_size_mb: u64,
    #[serde(rename = "FinalDir", default)]
    final_dir: String,
    #[serde(rename = "DestDir", default)]
    dest_dir: String,
    #[serde(rename = "UnpackStatus", default)]
    unpack_status: String,
    #[serde(rename = "ParStatus", default)]
    par_status: String,
    #[serde(rename = "MoveStatus", default)]
    move_status: String,
    #[serde(rename = "DeleteStatus", default)]
    delete_status: String,
    #[serde(rename = "Health")]
    health: Option<u64>,
}

fn rpc_url(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.ends_with("/jsonrpc") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/jsonrpc")
    }
}

async fn rpc_call_inner(
    http: &reqwest::Client,
    conn: &ClientConnection,
    resilience: Option<&HttpResilience>,
    method: &str,
    params: Value,
) -> Result<Value> {
    let url = rpc_url(&conn.base_url);
    let cb_key = format!("nzbget:{url}");
    if let Some(r) = resilience {
        r.check_circuit(&cb_key).await?;
    }

    let mut req = http.post(&url).json(&json!({
        "version": "1.1",
        "method": method,
        "params": params
    }));
    if let Some(u) = conn
        .username
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        req = req.basic_auth(u, conn.secret.as_deref());
    }

    let res = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            if let Some(r) = resilience {
                r.record_circuit_failure(&cb_key).await;
            }
            return Err(e.without_url()).with_context(|| format!("NZBGet RPC '{method}' failed"));
        }
    };
    if !res.status().is_success() {
        if let Some(r) = resilience
            && (res.status().is_server_error() || res.status() == StatusCode::TOO_MANY_REQUESTS)
        {
            r.record_circuit_failure(&cb_key).await;
        }
        bail!("NZBGet RPC '{method}' returned HTTP {}", res.status());
    }
    if let Some(r) = resilience {
        r.record_circuit_success(&cb_key).await;
    }

    let parsed: NzbgetRpcResponse = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
        .await
        .context("Invalid NZBGet JSON")?;
    if let Some(err) = parsed.error {
        bail!(
            "NZBGet RPC '{method}' error: {}",
            redact_secrets_in_text(&err.to_string())
        );
    }
    Ok(parsed.result.unwrap_or(Value::Null))
}

async fn rpc_call(
    http: &reqwest::Client,
    conn: &ClientConnection,
    method: &str,
    params: Value,
) -> Result<Value> {
    rpc_call_inner(http, conn, None, method, params).await
}

async fn rpc_call_read(
    http: &reqwest::Client,
    conn: &ClientConnection,
    resilience: &HttpResilience,
    method: &str,
    params: Value,
) -> Result<Value> {
    rpc_call_inner(http, conn, Some(resilience), method, params).await
}

pub async fn test(
    http: &reqwest::Client,
    conn: &ClientConnection,
    resilience: &HttpResilience,
) -> Result<ClientTestResult> {
    let val = rpc_call_read(http, conn, resilience, "version", json!([])).await?;
    let Some(version) = val.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
        bail!("NZBGet version RPC returned an empty or non-string response");
    };
    let version = version.to_string();
    Ok(ClientTestResult {
        ok: true,
        client_type: DownloadClientType::Nzbget,
        version: Some(version.clone()),
        message: format!("Connected to NZBGet {version}"),
    })
}

fn resolve_nzbget_priority_and_paused(add: &AddDownloadRequest) -> (i32, bool) {
    let prio = if add.is_recent.unwrap_or(true) {
        add.options.usenet_recent_priority
    } else {
        add.options.usenet_older_priority
    };
    let add_paused = add.paused || prio == UsenetPriority::Paused;
    let priority = match prio {
        UsenetPriority::Default | UsenetPriority::Normal | UsenetPriority::Paused => 0,
        UsenetPriority::Low => -50,
        UsenetPriority::High => 50,
        UsenetPriority::Force => 900,
    };
    (priority, add_paused)
}

pub async fn add_download(
    http: &reqwest::Client,
    conn: &ClientConnection,
    add: &AddDownloadRequest,
) -> Result<Option<String>> {
    let content = if let Some(bytes) = &add.nzb_bytes {
        BASE64_STANDARD.encode(bytes)
    } else {
        crate::downloads::validate_download_url(&add.download_url, false)?.to_string()
    };
    let filename = sanitize_nzb_filename(&add.title);
    let category = add.category.trim();
    let (priority, add_paused) = resolve_nzbget_priority_and_paused(add);
    let val = rpc_call(
        http,
        conn,
        "append",
        json!([
            filename,
            content,
            category,
            priority,
            false,
            add_paused,
            "",
            0,
            "FORCE",
            []
        ]),
    )
    .await?;

    let Some(id) = val.as_i64().filter(|&n| n > 0) else {
        bail!("NZBGet rejected append (returned {val})");
    };
    Ok(Some(id.to_string()))
}

fn combine_size_bytes(hi: Option<u64>, lo: Option<u64>, mb: u64) -> u64 {
    if let (Some(h), Some(l)) = (hi, lo) {
        return (h << 32) | (l & 0xffff_ffff);
    }
    mb.saturating_mul(1024 * 1024)
}

fn parse_nzbget_history_entry(
    h: NzbgetHistoryEntry,
    client_id: &str,
    client_name: &str,
) -> Option<(i64, QueueItem)> {
    if h.nzb_id <= 0 {
        return None;
    }
    let raw_status = h.status.trim();
    let status = map_nzbget_history_status(raw_status)?;
    let total_bytes = combine_size_bytes(h.file_size_hi, h.file_size_lo, h.file_size_mb);
    let upper = raw_status.to_ascii_uppercase();
    let error_message = if status == "failed" {
        Some(format_nzbget_failure_reason(&h, raw_status))
    } else {
        None
    };
    let remote_output_path = if !h.final_dir.is_empty() {
        Some(h.final_dir)
    } else if !h.dest_dir.is_empty() {
        Some(h.dest_dir)
    } else {
        None
    };
    let category = (!h.category.is_empty()).then_some(h.category);
    let title = if h.name.is_empty() {
        "Unknown".to_string()
    } else {
        h.name
    };

    let item = QueueItem {
        client_id: client_id.to_string(),
        client_name: client_name.to_string(),
        client_type: DownloadClientType::Nzbget,
        protocol: DownloadProtocol::Usenet,
        external_id: h.nzb_id.to_string(),
        title,
        category,
        labels: Vec::new(),
        status: status.to_string(),
        status_detail: upper
            .starts_with("WARNING")
            .then(|| raw_status.to_string()),
        size_bytes: total_bytes,
        remaining_bytes: 0,
        progress_pct: if status == "completed" { 100.0 } else { 0.0 },
        download_speed_bps: 0,
        eta_seconds: None,
        seed_ratio: None,
        seed_time_secs: None,
        is_metadata_stalled: false,
        is_stalled: false,
        seeder_count: None,
        remote_output_path,
        mapped_output_path: None,
        output_path_is_shared_root: false,
        fatal_tracker_error: None,
        is_actively_uploading: false,
        error_message,
    };
    Some((h.nzb_id, item))
}

fn parse_history_array(val: Value) -> Result<Vec<NzbgetHistoryEntry>> {
    if !val.is_array() {
        bail!("NZBGet history RPC did not return a JSON array");
    }
    serde_json::from_value(val).context("Invalid NZBGet history entry schema")
}

fn parse_groups_array(val: Value) -> Result<Vec<NzbgetGroup>> {
    if !val.is_array() {
        bail!("NZBGet listgroups RPC did not return a JSON array");
    }
    serde_json::from_value(val).context("Invalid NZBGet listgroups entry schema")
}

/// Scan full NZBGet history for specific tracked `NZBID`s that may have aged beyond the 150-entry
/// default history window returned by `fetch_queue`.
pub async fn fetch_history_by_ids(
    http: &reqwest::Client,
    conn: &ClientConnection,
    resilience: &HttpResilience,
    client_id: &str,
    client_name: &str,
    external_ids: &[String],
) -> Result<Vec<QueueItem>> {
    let want_ids: HashSet<i64> = external_ids
        .iter()
        .filter_map(|raw| raw.trim().parse::<i64>().ok())
        .filter(|&id| id > 0)
        .collect();
    if want_ids.is_empty() {
        return Ok(Vec::new());
    }

    let hist_val = rpc_call_read(http, conn, resilience, "history", json!([false])).await?;
    let hist = parse_history_array(hist_val)?;
    let mut items = Vec::new();
    for h in hist {
        if !want_ids.contains(&h.nzb_id) {
            continue;
        }
        if let Some((_, item)) = parse_nzbget_history_entry(h, client_id, client_name) {
            items.push(item);
        }
    }
    Ok(items)
}

pub async fn fetch_queue(
    http: &reqwest::Client,
    conn: &ClientConnection,
    resilience: &HttpResilience,
    client_id: &str,
    client_name: &str,
) -> Result<Vec<QueueItem>> {
    let (status_res, groups_res, hist_res) = tokio::join!(
        rpc_call_read(http, conn, resilience, "status", json!([])),
        rpc_call_read(http, conn, resilience, "listgroups", json!([0])),
        rpc_call_read(http, conn, resilience, "history", json!([false])),
    );

    let global_rate_bps: u64 = status_res
        .ok()
        .and_then(|v| serde_json::from_value::<NzbgetStatus>(v).ok())
        .map(|s| s.download_rate)
        .unwrap_or(0);
    let groups = parse_groups_array(groups_res?)?;
    let hist = parse_history_array(hist_res?)?;

    let mut items = Vec::new();
    let mut seen_ids = HashSet::new();
    let mut assigned_rate = false;

    for g in groups {
        if g.nzb_id <= 0 {
            continue;
        }
        let raw_status = g.status.trim();
        if raw_status.to_ascii_uppercase().starts_with("DELETED") {
            continue;
        }
        seen_ids.insert(g.nzb_id);

        let total_bytes = combine_size_bytes(g.file_size_hi, g.file_size_lo, g.file_size_mb);
        let remaining_bytes =
            combine_size_bytes(g.remaining_size_hi, g.remaining_size_lo, g.remaining_size_mb);
        let pct = if total_bytes > 0 {
            ((total_bytes.saturating_sub(remaining_bytes)) as f64 / total_bytes as f64) * 100.0
        } else {
            0.0
        };
        let (status, default_detail) = map_nzbget_group_status(raw_status);
        let is_post_proc = matches!(status, "verifying" | "repairing" | "unpacking" | "moving");
        let post_stage_pct = is_post_proc
            .then(|| {
                g.post_stage_progress
                    .map(|p| ((p as f64) / 10.0).clamp(0.0, 100.0))
            })
            .flatten();
        let post_info = g.post_info_text.trim();
        let status_detail = if is_post_proc {
            if !post_info.is_empty() {
                Some(post_info.to_string())
            } else {
                default_detail.map(str::to_string)
            }
        } else {
            None
        };
        let effective_pct = post_stage_pct.unwrap_or_else(|| pct.clamp(0.0, 100.0));
        let download_speed_bps =
            if status == "downloading" && !assigned_rate && global_rate_bps > 0 {
                assigned_rate = true;
                global_rate_bps
            } else {
                0
            };
        let eta_seconds = if download_speed_bps > 0 && remaining_bytes > 0 {
            Some(remaining_bytes.div_ceil(download_speed_bps))
        } else {
            None
        };

        items.push(QueueItem {
            client_id: client_id.to_string(),
            client_name: client_name.to_string(),
            client_type: DownloadClientType::Nzbget,
            protocol: DownloadProtocol::Usenet,
            external_id: g.nzb_id.to_string(),
            title: if g.nzb_name.is_empty() {
                "Unknown".to_string()
            } else {
                g.nzb_name
            },
            category: (!g.category.is_empty()).then_some(g.category),
            labels: Vec::new(),
            status: status.to_string(),
            status_detail,
            size_bytes: total_bytes,
            remaining_bytes,
            progress_pct: effective_pct,
            download_speed_bps,
            eta_seconds: eta_seconds.map(|s| s.min(i64::MAX as u64) as i64),
            seed_ratio: None,
            seed_time_secs: None,
            is_metadata_stalled: false,
            is_stalled: false,
            seeder_count: None,
            remote_output_path: (!g.dest_dir.is_empty()).then_some(g.dest_dir),
            mapped_output_path: None,
            output_path_is_shared_root: false,
            fatal_tracker_error: None,
            is_actively_uploading: false,
            error_message: None,
        });
    }

    for h in hist.into_iter().take(150) {
        let Some((nzb_id_num, item)) = parse_nzbget_history_entry(h, client_id, client_name) else {
            continue;
        };
        if seen_ids.contains(&nzb_id_num) {
            continue;
        }
        items.push(item);
    }

    Ok(items)
}

pub async fn remove_download(
    http: &reqwest::Client,
    conn: &ClientConnection,
    external_id: &str,
    delete_files: bool,
) -> Result<()> {
    let id_num: i32 = external_id
        .trim()
        .parse()
        .ok()
        .filter(|&n| n > 0)
        .context("NZBGet external_id must be a positive 32-bit numeric NZBID")?;
    let (group_cmd, hist_cmd) = if delete_files {
        ("GroupFinalDelete", "HistoryFinalDelete")
    } else {
        ("GroupDelete", "HistoryDelete")
    };
    let group_res = rpc_call(http, conn, "editqueue", json!([group_cmd, "", [id_num]])).await;
    let group_ok = matches!(&group_res, Ok(v) if v.as_bool() == Some(true));
    if group_ok {
        return Ok(());
    }
    let hist_res = rpc_call(http, conn, "editqueue", json!([hist_cmd, "", [id_num]])).await;
    let hist_ok = matches!(&hist_res, Ok(v) if v.as_bool() == Some(true));
    if !hist_ok {
        group_res?;
        hist_res?;
        bail!("NZBGet editqueue returned false for NZBID {id_num}");
    }
    Ok(())
}

fn map_nzbget_history_status(raw_status: &str) -> Option<&'static str> {
    let upper = raw_status.trim().to_ascii_uppercase();
    if upper.starts_with("SUCCESS") || upper == "WARNING/SCRIPT" {
        Some("completed")
    } else if upper.starts_with("FAILURE")
        || upper.starts_with("WARNING")
        || upper == "DELETED/FETCH"
        || upper == "DELETED/DUPE"
    {
        Some("failed")
    } else if upper.starts_with("DELETED") {
        None
    } else {
        Some("queued")
    }
}

fn map_nzbget_group_status(raw: &str) -> (&'static str, Option<&'static str>) {
    match raw.trim().to_ascii_uppercase().as_str() {
        "PAUSED" => ("paused", None),
        "QUEUED" => ("queued", None),
        "FETCHING" => ("queued", Some("Fetching NZB")),
        "LOADING_PARS" => ("verifying", Some("Loading PAR2 files")),
        "VERIFYING_SOURCES" => ("verifying", Some("Verifying files")),
        "VERIFYING_REPAIRED" => ("verifying", Some("Verifying repaired files")),
        "REPAIRING" => ("repairing", Some("Repairing archive")),
        "RENAMING" => ("unpacking", Some("Renaming files")),
        "UNPACKING" => ("unpacking", Some("Unpacking archive")),
        "MOVING" => ("moving", Some("Moving files")),
        "EXECUTING_SCRIPT" => ("unpacking", Some("Running post-process script")),
        "PP_QUEUED" => ("unpacking", Some("Queued for post-processing")),
        "PP_FINISHED" => ("unpacking", Some("Finishing post-processing")),
        _ => ("downloading", None),
    }
}

fn format_nzbget_failure_reason(h: &NzbgetHistoryEntry, raw_status: &str) -> String {
    let unpack = h.unpack_status.trim();
    let par = h.par_status.trim();
    let mv = h.move_status.trim();
    let del = h.delete_status.trim();
    let health = h.health;

    if unpack.eq_ignore_ascii_case("PASSWORD") || raw_status.eq_ignore_ascii_case("WARNING/PASSWORD")
    {
        return format!("NZBGet unpack failed: archive is password-protected ({raw_status})");
    }
    if unpack.eq_ignore_ascii_case("SPACE") || raw_status.eq_ignore_ascii_case("WARNING/SPACE") {
        return format!("NZBGet unpack failed: insufficient disk space ({raw_status})");
    }
    if del.eq_ignore_ascii_case("HEALTH")
        || raw_status.eq_ignore_ascii_case("FAILURE/HEALTH")
        || raw_status.eq_ignore_ascii_case("WARNING/HEALTH")
    {
        if let Some(hp) = health {
            return format!(
                "NZBGet aborted: article health dropped to {:.1}% (missing articles / DMCA)",
                hp as f64 / 10.0
            );
        }
        return "NZBGet aborted: article health too low (missing articles / DMCA)".to_string();
    }
    if raw_status.eq_ignore_ascii_case("WARNING/DAMAGED")
        || raw_status.eq_ignore_ascii_case("WARNING/REPAIRABLE")
    {
        return format!("NZBGet download is damaged or incomplete ({raw_status})");
    }
    if par.eq_ignore_ascii_case("FAILURE") {
        if let Some(hp) = health
            && hp < 1000
        {
            return format!(
                "NZBGet PAR2 repair failed at {:.1}% health (too many damaged/missing blocks)",
                hp as f64 / 10.0
            );
        }
        return "NZBGet PAR2 repair failed (too many damaged/missing blocks)".to_string();
    }
    if unpack.eq_ignore_ascii_case("FAILURE") {
        return "NZBGet unpack failed (corrupt or incomplete archive)".to_string();
    }
    if mv.eq_ignore_ascii_case("FAILURE") {
        return "NZBGet failed to move unpacked files to destination folder".to_string();
    }
    if del.eq_ignore_ascii_case("BAD") || raw_status.eq_ignore_ascii_case("FAILURE/BAD") {
        return "NZBGet marked download as bad/corrupt".to_string();
    }
    if del.eq_ignore_ascii_case("SCAN") || raw_status.eq_ignore_ascii_case("FAILURE/SCAN") {
        return "NZBGet failed to scan/parse NZB file".to_string();
    }
    if raw_status.eq_ignore_ascii_case("DELETED/FETCH") {
        return "NZBGet failed to fetch NZB file from indexer".to_string();
    }
    if raw_status.eq_ignore_ascii_case("DELETED/DUPE") {
        return "NZBGet rejected download as duplicate".to_string();
    }
    if let Some(hp) = health
        && hp < 1000
    {
        return format!(
            "NZBGet failed ({raw_status}, health {:.1}%)",
            hp as f64 / 10.0
        );
    }
    format!("NZBGet failed ({raw_status})")
}

#[cfg(test)]
mod tests;
