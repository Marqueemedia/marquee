//! SABnzbd REST API (`/api`, `output=json`) download client adapter.
//!
//! Owns SABnzbd `apikey` requests, multipart `mode=addfile` / `addurl` submission, queue +
//! history polling, targeted `lookup_missing_ids`, and item deletion. Does *not* own NZB prefetch
//! (`downloads::payload`) or CDH orchestration (`marquee-core`).
//! Quirks: uses GET for read modes (with circuit breaker) and POST form/multipart for mutations;
//! validates `nzo_id` against wildcards (`"all"`, `"failed"`); requires `queue.slots`/`history.slots`.

use std::collections::HashMap;

use anyhow::{Context, Result, bail};
use reqwest::StatusCode;
use serde_json::Value;

use marquee_domain::{DownloadClientType, DownloadProtocol, UsenetPriority};

use crate::downloads::{
    AddDownloadRequest, ClientConnection, ClientTestResult, QueueItem, sanitize_nzb_filename,
};
use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, read_limited_json, redact_secrets_in_text, redact_url_secrets,
};
use crate::resilience::HttpResilience;

fn api_url(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.ends_with("/api") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/api")
    }
}

async fn sab_request(
    http: &reqwest::Client,
    conn: &ClientConnection,
    resilience: Option<&HttpResilience>,
    params: &[(&str, String)],
    use_post: bool,
) -> Result<Value> {
    let url = api_url(&conn.base_url);
    let cb_key = format!("sabnzbd:{url}");
    if let Some(r) = resilience {
        r.check_circuit(&cb_key).await?;
    }

    let mut payload: Vec<(&str, String)> = vec![("output", "json".to_string())];
    if let Some(key) = conn
        .secret
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        payload.push(("apikey", key.to_string()));
    }
    payload.extend_from_slice(params);

    let req = if use_post {
        http.post(&url).form(&payload)
    } else {
        http.get(&url).query(&payload)
    };
    let res = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            if let Some(r) = resilience {
                r.record_circuit_failure(&cb_key).await;
            }
            return Err(e.without_url())
                .with_context(|| format!("SABnzbd request failed at {}", redact_url_secrets(&url)));
        }
    };
    if !res.status().is_success() {
        if let Some(r) = resilience
            && (res.status().is_server_error() || res.status() == StatusCode::TOO_MANY_REQUESTS)
        {
            r.record_circuit_failure(&cb_key).await;
        }
        bail!("SABnzbd returned HTTP {}", res.status());
    }
    if let Some(r) = resilience {
        r.record_circuit_success(&cb_key).await;
    }

    let val: Value = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
        .await
        .context("Invalid SABnzbd JSON")?;
    if let Some(err) = val.get("error").and_then(Value::as_str) {
        bail!("SABnzbd error: {}", redact_secrets_in_text(err));
    }
    if val.get("status").and_then(Value::as_bool) == Some(false) {
        bail!("SABnzbd returned status=false");
    }
    Ok(val)
}

async fn sab_get(
    http: &reqwest::Client,
    conn: &ClientConnection,
    resilience: &HttpResilience,
    params: &[(&str, String)],
) -> Result<Value> {
    sab_request(http, conn, Some(resilience), params, false).await
}

async fn sab_post(
    http: &reqwest::Client,
    conn: &ClientConnection,
    params: &[(&str, String)],
) -> Result<Value> {
    sab_request(http, conn, None, params, true).await
}

fn validate_sab_nzo_id(raw: &str) -> Result<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("all")
        || trimmed.eq_ignore_ascii_case("failed")
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        bail!("Invalid SABnzbd nzo_id");
    }
    Ok(trimmed)
}

fn sanitize_sab_nzbname(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '/' | '\\'))
        .collect();
    let trimmed = cleaned.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

pub async fn test(
    http: &reqwest::Client,
    conn: &ClientConnection,
    resilience: &HttpResilience,
) -> Result<ClientTestResult> {
    let val = sab_get(http, conn, resilience, &[("mode", "version".to_string())]).await?;
    let version = val
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();

    // `mode=version` is unauthenticated in SABnzbd and succeeds even with an invalid API key.
    // Probe `mode=queue` (limit=1) so Test Connection actually validates the Full API Key.
    let q_val = sab_get(
        http,
        conn,
        resilience,
        &[("mode", "queue".to_string()), ("limit", "1".to_string())],
    )
    .await
    .context("SABnzbd reachable, but authenticated queue check failed (check Full API Key)")?;
    if q_val
        .get("queue")
        .and_then(|q| q.get("slots"))
        .and_then(Value::as_array)
        .is_none()
    {
        bail!("SABnzbd queue response missing 'queue.slots' array (check Full API Key)");
    }

    Ok(ClientTestResult {
        ok: true,
        client_type: DownloadClientType::Sabnzbd,
        version: Some(version.clone()),
        message: format!("Connected to SABnzbd {version}"),
    })
}

fn sab_priority_param(add: &AddDownloadRequest) -> Option<&'static str> {
    if add.paused {
        return Some("-2");
    }
    let prio = if add.is_recent.unwrap_or(true) {
        add.options.usenet_recent_priority
    } else {
        add.options.usenet_older_priority
    };
    match prio {
        UsenetPriority::Default => None,
        UsenetPriority::Paused => Some("-2"),
        UsenetPriority::Low => Some("-1"),
        UsenetPriority::Normal => Some("0"),
        UsenetPriority::High => Some("1"),
        UsenetPriority::Force => Some("2"),
    }
}

pub async fn add_download(
    http: &reqwest::Client,
    conn: &ClientConnection,
    add: &AddDownloadRequest,
) -> Result<Option<String>> {
    let priority = sab_priority_param(add);
    let nzbname = sanitize_sab_nzbname(&add.title);
    let category = add.category.trim();

    let val = if let Some(nzb_bytes) = &add.nzb_bytes {
        let url = api_url(&conn.base_url);
        let filename = sanitize_nzb_filename(&add.title);
        let part = reqwest::multipart::Part::bytes(nzb_bytes.clone())
            .file_name(filename)
            .mime_str("application/x-nzb")
            .expect("static MIME type is valid");
        let mut form = reqwest::multipart::Form::new()
            .text("mode", "addfile")
            .text("output", "json");
        if let Some(key) = conn
            .secret
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            form = form.text("apikey", key.to_string());
        }
        if let Some(name) = nzbname {
            form = form.text("nzbname", name);
        }
        if !category.is_empty() {
            form = form.text("cat", category.to_string());
        }
        if let Some(p) = priority {
            form = form.text("priority", p.to_string());
        }
        form = form.part("name", part);

        let res = http
            .post(&url)
            .multipart(form)
            .send()
            .await
            .map_err(|e| e.without_url())
            .with_context(|| format!("SABnzbd addfile failed at {}", redact_url_secrets(&url)))?;
        if !res.status().is_success() {
            bail!("SABnzbd addfile returned HTTP {}", res.status());
        }
        let v: Value = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .context("Invalid SABnzbd addfile JSON")?;
        if let Some(err) = v.get("error").and_then(Value::as_str) {
            bail!("SABnzbd error: {}", redact_secrets_in_text(err));
        }
        v
    } else {
        let valid_url = crate::downloads::validate_download_url(&add.download_url, false)?;
        let mut params = vec![("mode", "addurl".to_string()), ("name", valid_url.to_string())];
        if let Some(name) = nzbname {
            params.push(("nzbname", name));
        }
        if !category.is_empty() {
            params.push(("cat", category.to_string()));
        }
        if let Some(p) = priority {
            params.push(("priority", p.to_string()));
        }
        sab_post(http, conn, &params).await?
    };

    if val.get("status").and_then(Value::as_bool) != Some(true) {
        bail!("SABnzbd rejected NZB");
    }
    let nzo_id = val
        .get("nzo_ids")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Ok(nzo_id)
}

fn parse_sab_history_slot(s: &Value, client_id: &str, client_name: &str) -> Option<QueueItem> {
    let nzo_id = s
        .get("nzo_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())?
        .to_string();
    let raw_status = s.get("status").and_then(Value::as_str).unwrap_or("");
    let status = map_sab_history_status(raw_status)?;
    let action_line = s
        .get("action_line")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_string);
    let is_post_proc = matches!(status, "verifying" | "repairing" | "unpacking" | "moving");
    let status_detail = if is_post_proc {
        action_line.clone().or_else(|| {
            let trimmed = raw_status.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        })
    } else {
        None
    };
    let progress_pct = if status == "failed" {
        0.0
    } else if status == "completed" {
        100.0
    } else {
        action_line
            .as_deref()
            .and_then(parse_sab_action_progress)
            .unwrap_or(100.0)
    };
    let fail_msg = s
        .get("fail_message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(redact_secrets_in_text);
    let bytes = s.get("bytes").and_then(Value::as_u64).unwrap_or(0);

    Some(QueueItem {
        client_id: client_id.to_string(),
        client_name: client_name.to_string(),
        client_type: DownloadClientType::Sabnzbd,
        protocol: DownloadProtocol::Usenet,
        external_id: nzo_id,
        title: s
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("Unknown")
            .to_string(),
        category: s
            .get("category")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|c| !c.is_empty() && *c != "*")
            .map(str::to_string),
        labels: Vec::new(),
        status: status.to_string(),
        status_detail,
        size_bytes: bytes,
        remaining_bytes: 0,
        progress_pct,
        download_speed_bps: 0,
        eta_seconds: None,
        seed_ratio: None,
        seed_time_secs: None,
        is_metadata_stalled: false,
        is_stalled: false,
        seeder_count: None,
        remote_output_path: s
            .get("storage")
            .and_then(Value::as_str)
            .filter(|p| !p.is_empty())
            .map(str::to_string),
        mapped_output_path: None,
        output_path_is_shared_root: false,
        fatal_tracker_error: None,
        is_actively_uploading: false,
        error_message: fail_msg,
    })
}

/// Query SABnzbd history explicitly for specific tracked `nzo_id`s that may have aged beyond
/// the 150-entry default history window.
pub async fn fetch_history_by_ids(
    http: &reqwest::Client,
    conn: &ClientConnection,
    resilience: &HttpResilience,
    client_id: &str,
    client_name: &str,
    external_ids: &[String],
) -> Result<Vec<QueueItem>> {
    let valid_ids: Vec<&str> = external_ids
        .iter()
        .filter_map(|raw| validate_sab_nzo_id(raw).ok())
        .collect();
    if valid_ids.is_empty() {
        return Ok(Vec::new());
    }

    let mut items = Vec::new();
    for chunk in valid_ids.chunks(50) {
        let joined = chunk.join(",");
        let h_val = sab_get(
            http,
            conn,
            resilience,
            &[("mode", "history".to_string()), ("nzo_ids", joined)],
        )
        .await?;
        let Some(slots) = h_val
            .get("history")
            .and_then(|h| h.get("slots"))
            .and_then(Value::as_array)
        else {
            bail!("SABnzbd history response missing 'history.slots' array");
        };
        for s in slots {
            if let Some(item) = parse_sab_history_slot(s, client_id, client_name) {
                items.push(item);
            }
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
    let mut items: Vec<QueueItem> = Vec::new();
    let mut index_by_id: HashMap<String, usize> = HashMap::new();

    // 1. Active queue
    let q_val = sab_get(http, conn, resilience, &[("mode", "queue".to_string())]).await?;
    let Some(queue_obj) = q_val.get("queue") else {
        bail!("SABnzbd queue response missing 'queue' object");
    };
    let Some(slots) = queue_obj.get("slots").and_then(Value::as_array) else {
        bail!("SABnzbd queue response missing 'queue.slots' array");
    };
    let speed_bps = queue_obj
        .get("kbpersec")
        .and_then(parse_f64_field)
        .filter(|kb| kb.is_finite() && *kb >= 0.0)
        .map(|kb| (kb * 1024.0) as u64)
        .unwrap_or(0);

    // SABnzbd reports one aggregate download speed (`queue.kbpersec`) across the client.
    // Assign it only to the first actively downloading slot so multi-slot sums don't multiply it.
    let mut assigned_speed = false;
    for s in slots {
        let Some(nzo_id) = s
            .get("nzo_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string)
        else {
            continue;
        };
        let mb = s.get("mb").and_then(parse_f64_field).unwrap_or(0.0);
        let mbleft = s.get("mbleft").and_then(parse_f64_field).unwrap_or(0.0);
        let pct = s.get("percentage").and_then(parse_f64_field).unwrap_or(0.0);
        let raw_status = s.get("status").and_then(Value::as_str).unwrap_or("");
        let Some((status, status_detail)) = map_sab_queue_status(raw_status) else {
            continue;
        };
        let slot_speed = if status == "downloading" && !assigned_speed {
            assigned_speed = true;
            speed_bps
        } else {
            0
        };
        let eta_seconds = s
            .get("timeleft")
            .and_then(Value::as_str)
            .and_then(parse_sab_timeleft)
            .filter(|&secs| secs > 0);

        let item = QueueItem {
            client_id: client_id.to_string(),
            client_name: client_name.to_string(),
            client_type: DownloadClientType::Sabnzbd,
            protocol: DownloadProtocol::Usenet,
            external_id: nzo_id.clone(),
            title: s
                .get("filename")
                .and_then(Value::as_str)
                .unwrap_or("Unknown")
                .to_string(),
            category: s
                .get("cat")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|c| !c.is_empty() && *c != "*")
                .map(str::to_string),
            labels: Vec::new(),
            status: status.to_string(),
            status_detail,
            size_bytes: if mb.is_finite() {
                (mb.max(0.0) * 1024.0 * 1024.0) as u64
            } else {
                0
            },
            remaining_bytes: if mbleft.is_finite() {
                (mbleft.max(0.0) * 1024.0 * 1024.0) as u64
            } else {
                0
            },
            progress_pct: if pct.is_finite() {
                pct.clamp(0.0, 100.0)
            } else {
                0.0
            },
            download_speed_bps: slot_speed,
            eta_seconds,
            seed_ratio: None,
            seed_time_secs: None,
            is_metadata_stalled: false,
            is_stalled: false,
            seeder_count: None,
            remote_output_path: None,
            mapped_output_path: None,
            output_path_is_shared_root: false,
            fatal_tracker_error: None,
            is_actively_uploading: false,
            error_message: None,
        };
        if let Some(&idx) = index_by_id.get(&nzo_id) {
            items[idx] = item;
        } else {
            index_by_id.insert(nzo_id, items.len());
            items.push(item);
        }
    }

    // 2. Recent history (completed & failed jobs)
    let h_val = sab_get(
        http,
        conn,
        resilience,
        &[("mode", "history".to_string()), ("limit", "150".to_string())],
    )
    .await?;
    let Some(slots) = h_val
        .get("history")
        .and_then(|h| h.get("slots"))
        .and_then(Value::as_array)
    else {
        bail!("SABnzbd history response missing 'history.slots' array");
    };
    for s in slots {
        let Some(item) = parse_sab_history_slot(s, client_id, client_name) else {
            continue;
        };
        if let Some(&idx) = index_by_id.get(&item.external_id) {
            items[idx] = item;
        } else {
            index_by_id.insert(item.external_id.clone(), items.len());
            items.push(item);
        }
    }

    Ok(items)
}

fn sab_delete_matched(val: &Value, nzo_id: &str) -> bool {
    let status_ok = val.get("status").and_then(Value::as_bool).unwrap_or(false);
    if !status_ok {
        return false;
    }
    val.get("nzo_ids")
        .and_then(Value::as_array)
        .is_some_and(|ids| ids.iter().filter_map(Value::as_str).any(|id| id == nzo_id))
}

fn sab_history_delete_matched(val: &Value, nzo_id: &str) -> bool {
    let status_ok = val.get("status").and_then(Value::as_bool).unwrap_or(false);
    if !status_ok {
        return false;
    }
    match val.get("nzo_ids").and_then(Value::as_array) {
        // Modern SABnzbd includes `nzo_ids` confirming the exact deleted slot(s).
        // Reject `{"status": true, "nzo_ids": []}` when the ID was not actually deleted.
        Some(ids) => ids.iter().filter_map(Value::as_str).any(|id| id == nzo_id),
        // Legacy SABnzbd versions return `{"status": true}` without `nzo_ids`.
        None => true,
    }
}

pub async fn remove_download(
    http: &reqwest::Client,
    conn: &ClientConnection,
    external_id: &str,
    delete_files: bool,
) -> Result<()> {
    let nzo_id = validate_sab_nzo_id(external_id)?;
    let del_files = if delete_files { "1" } else { "0" };
    let queue_res = sab_post(
        http,
        conn,
        &[
            ("mode", "queue".to_string()),
            ("name", "delete".to_string()),
            ("value", nzo_id.to_string()),
            ("del_files", del_files.to_string()),
        ],
    )
    .await;
    // SABnzbd returns `{"status": true, "nzo_ids": []}` when `nzo_id` is absent from the
    // active queue (e.g. already moved to history). Only short-circuit when `nzo_ids`
    // actually confirms `nzo_id` was removed from the queue.
    let queue_deleted = queue_res
        .as_ref()
        .ok()
        .is_some_and(|v| sab_delete_matched(v, nzo_id));
    if queue_deleted {
        return Ok(());
    }

    let hist_res = sab_post(
        http,
        conn,
        &[
            ("mode", "history".to_string()),
            ("name", "delete".to_string()),
            ("value", nzo_id.to_string()),
            ("del_files", del_files.to_string()),
        ],
    )
    .await;
    let hist_ok = hist_res
        .as_ref()
        .ok()
        .is_some_and(|v| sab_history_delete_matched(v, nzo_id));
    if !hist_ok {
        queue_res?;
        hist_res?;
        bail!("SABnzbd did not delete item '{nzo_id}' from queue or history");
    }
    Ok(())
}

fn parse_f64_field(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.parse::<f64>().ok()))
}

fn map_sab_queue_status(raw: &str) -> Option<(&'static str, Option<String>)> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "paused" => Some(("paused", None)),
        "queued" => Some(("queued", None)),
        "propagating" | "fetching" | "grabbing" => Some(("queued", Some(raw.trim().to_string()))),
        "verifying" | "quickcheck" => Some(("verifying", Some(raw.trim().to_string()))),
        "repairing" => Some(("repairing", Some(raw.trim().to_string()))),
        "extracting" | "unpacking" | "running" => Some(("unpacking", Some(raw.trim().to_string()))),
        "moving" => Some(("moving", Some(raw.trim().to_string()))),
        "failed" => Some(("failed", None)),
        "completed" => Some(("completed", None)),
        "deleted" => None,
        _ => Some(("downloading", None)),
    }
}

fn map_sab_history_status(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "failed" => Some("failed"),
        "completed" => Some("completed"),
        "deleted" => None,
        "verifying" | "quickcheck" => Some("verifying"),
        "repairing" => Some("repairing"),
        "moving" => Some("moving"),
        _ => Some("unpacking"),
    }
}

/// Extracts a 0..=100 percentage from SABnzbd's `action_line` (e.g. `"Unpacking: 42/100 MB"` or `"Repairing: 65%"`).
fn parse_sab_action_progress(line: &str) -> Option<f64> {
    for token in line.split_whitespace() {
        let trimmed = token.trim_matches(|c: char| !c.is_ascii_digit() && c != '.' && c != '%');
        if let Some(num_str) = trimmed.strip_suffix('%')
            && let Ok(pct) = num_str.parse::<f64>()
            && pct.is_finite()
        {
            return Some(pct.clamp(0.0, 100.0));
        }
    }
    for token in line.split_whitespace() {
        let trimmed = token.trim_matches(|c: char| !c.is_ascii_digit() && c != '.' && c != '/');
        if let Some((num_s, den_s)) = trimmed.split_once('/')
            && let (Ok(num), Ok(den)) = (num_s.parse::<f64>(), den_s.parse::<f64>())
            && num.is_finite()
            && den.is_finite()
            && den > 0.0
        {
            return Some(((num / den) * 100.0).clamp(0.0, 100.0));
        }
    }
    None
}

/// Parses SABnzbd's `timeleft` string (`HH:MM:SS` or `D:HH:MM:SS`) into total seconds.
fn parse_sab_timeleft(raw: &str) -> Option<i64> {
    let parts: Vec<i64> = raw
        .trim()
        .split(':')
        .map(|p| p.trim().parse::<i64>().ok())
        .collect::<Option<Vec<_>>>()?;
    match parts.as_slice() {
        [h, m, s] => Some(
            h.saturating_mul(3600)
                .saturating_add(m.saturating_mul(60))
                .saturating_add(*s),
        ),
        [d, h, m, s] => Some(
            d.saturating_mul(86400)
                .saturating_add(h.saturating_mul(3600))
                .saturating_add(m.saturating_mul(60))
                .saturating_add(*s),
        ),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
