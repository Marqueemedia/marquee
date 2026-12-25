//! NZBGet JSON-RPC 1.1 (`/jsonrpc`) download client adapter.
//!
//! Owns HTTP Basic-authenticated JSON-RPC calls for version checks, base64 NZB `append`,
//! `listgroups` + `history` queue mapping, targeted `lookup_missing_ids`, and item removal.
//! Does *not* own NZB prefetch (`downloads::payload`) or CDH orchestration (`marquee-core`).
//! Quirks: merges active groups and history into a single queue view; does not support
//! API-driven `seed_relocate_path` relocation.

use std::collections::HashSet;

use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use serde::Deserialize;
use serde_json::{Value, json};

use marquee_domain::{DownloadClientType, DownloadProtocol, UsenetPriority};

use crate::downloads::{AddDownloadRequest, ClientConnection, ClientTestResult, QueueItem};
use crate::http::{DEFAULT_MAX_RESPONSE_BYTES, read_limited_json};

#[derive(Deserialize)]
struct NzbgetRpcResponse {
    result: Option<Value>,
    error: Option<Value>,
}

fn rpc_url(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.ends_with("/jsonrpc") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/jsonrpc")
    }
}

async fn rpc_call(
    http: &reqwest::Client,
    conn: &ClientConnection,
    method: &str,
    params: Value,
) -> Result<Value> {
    let url = rpc_url(&conn.base_url);
    let mut req = http.post(&url).json(&json!({
        "version": "1.1",
        "method": method,
        "params": params
    }));
    if let Some(u) = conn.username.as_deref().filter(|s| !s.is_empty()) {
        req = req.basic_auth(u, conn.secret.as_deref());
    }

    let res = req
        .send()
        .await
        .map_err(|e| e.without_url())
        .with_context(|| format!("NZBGet RPC '{method}' failed"))?;
    if !res.status().is_success() {
        bail!("NZBGet RPC '{method}' returned HTTP {}", res.status());
    }

    let parsed: NzbgetRpcResponse = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
        .await
        .context("Invalid NZBGet JSON")?;
    if let Some(err) = parsed.error {
        bail!("NZBGet RPC '{method}' error: {err}");
    }
    Ok(parsed.result.unwrap_or(Value::Null))
}

pub async fn test(http: &reqwest::Client, conn: &ClientConnection) -> Result<ClientTestResult> {
    let val = rpc_call(http, conn, "version", json!([])).await?;
    let version = val.as_str().unwrap_or("unknown").to_string();
    Ok(ClientTestResult {
        ok: true,
        client_type: DownloadClientType::Nzbget,
        version: Some(version.clone()),
        message: format!("Connected to NZBGet {version}"),
    })
}

fn nzbget_priority_value(add: &AddDownloadRequest) -> i32 {
    if add.paused {
        return -100;
    }
    let prio = if add.is_recent.unwrap_or(true) {
        add.options.usenet_recent_priority
    } else {
        add.options.usenet_older_priority
    };
    match prio {
        UsenetPriority::Default | UsenetPriority::Normal => 0,
        UsenetPriority::Paused => -100,
        UsenetPriority::Low => -50,
        UsenetPriority::High => 50,
        UsenetPriority::Force => 900,
    }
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
    let filename = if add.title.ends_with(".nzb") {
        add.title.clone()
    } else {
        format!("{}.nzb", add.title)
    };
    let priority = nzbget_priority_value(add);
    let val = rpc_call(
        http,
        conn,
        "append",
        json!([
            filename,
            content,
            add.category,
            priority,
            false,
            add.paused,
            "",
            0,
            "SCORE",
            []
        ]),
    )
    .await?;

    let Some(id) = val.as_i64().filter(|&n| n > 0) else {
        bail!("NZBGet rejected append (returned {val})");
    };
    Ok(Some(id.to_string()))
}

fn nzbget_size_bytes(obj: &Value, hi_key: &str, lo_key: &str, mb_key: &str) -> u64 {
    if let (Some(hi), Some(lo)) = (
        obj.get(hi_key).and_then(Value::as_u64),
        obj.get(lo_key).and_then(Value::as_u64),
    ) {
        return (hi << 32) | (lo & 0xffff_ffff);
    }
    obj.get(mb_key)
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .saturating_mul(1024 * 1024)
}

fn parse_nzbget_history_entry(
    h: &Value,
    client_id: &str,
    client_name: &str,
) -> Option<(i64, QueueItem)> {
    let nzb_id_num = h.get("NZBID").and_then(Value::as_i64).unwrap_or(0);
    let raw_status = h.get("Status").and_then(Value::as_str).unwrap_or("");
    if raw_status.starts_with("DELETED") {
        return None;
    }
    let status = map_nzbget_history_status(raw_status);
    let total_bytes = nzbget_size_bytes(h, "FileSizeHi", "FileSizeLo", "FileSizeMB");

    let item = QueueItem {
        client_id: client_id.to_string(),
        client_name: client_name.to_string(),
        client_type: DownloadClientType::Nzbget,
        protocol: DownloadProtocol::Usenet,
        external_id: nzb_id_num.to_string(),
        title: h
            .get("Name")
            .and_then(Value::as_str)
            .unwrap_or("Unknown")
            .to_string(),
        category: h
            .get("Category")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        labels: Vec::new(),
        status: status.to_string(),
        status_detail: if raw_status.trim().to_ascii_uppercase().starts_with("WARNING") {
            Some(raw_status.to_string())
        } else {
            None
        },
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
        remote_output_path: h
            .get("FinalDir")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                h.get("DestDir")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            })
            .map(str::to_string),
        mapped_output_path: None,
        error_message: if status == "failed" {
            Some(format_nzbget_failure_reason(h, raw_status))
        } else {
            None
        },
    };
    Some((nzb_id_num, item))
}

/// Scan full NZBGet history for specific tracked `NZBID`s that may have aged beyond the 150-entry
/// default history window returned by `fetch_queue`.
pub async fn fetch_history_by_ids(
    http: &reqwest::Client,
    conn: &ClientConnection,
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

    let hist_val = rpc_call(http, conn, "history", json!([false])).await?;
    let mut items = Vec::new();
    if let Some(hist) = hist_val.as_array() {
        for h in hist {
            let nzb_id_num = h.get("NZBID").and_then(Value::as_i64).unwrap_or(0);
            if !want_ids.contains(&nzb_id_num) {
                continue;
            }
            if let Some((_, item)) = parse_nzbget_history_entry(h, client_id, client_name) {
                items.push(item);
            }
        }
    }
    Ok(items)
}

pub async fn fetch_queue(
    http: &reqwest::Client,
    conn: &ClientConnection,
    client_id: &str,
    client_name: &str,
) -> Result<Vec<QueueItem>> {
    let mut items = Vec::new();
    let mut seen_ids = HashSet::new();

    // Best-effort global status to report active DownloadRate & compute ETA.
    let global_rate_bps: u64 = rpc_call(http, conn, "status", json!([]))
        .await
        .ok()
        .and_then(|s| s.get("DownloadRate").and_then(Value::as_u64))
        .unwrap_or(0);
    let mut assigned_rate = false;

    // 1. Active queue via listgroups (propagate connectivity/auth errors)
    let groups_val = rpc_call(http, conn, "listgroups", json!([0])).await?;
    if let Some(groups) = groups_val.as_array() {
        for g in groups {
            let nzb_id_num = g.get("NZBID").and_then(Value::as_i64).unwrap_or(0);
            if nzb_id_num > 0 {
                seen_ids.insert(nzb_id_num);
            }
            let nzb_id = nzb_id_num.to_string();
            let total_bytes =
                nzbget_size_bytes(g, "FileSizeHi", "FileSizeLo", "FileSizeMB");
            let remaining_bytes =
                nzbget_size_bytes(g, "RemainingSizeHi", "RemainingSizeLo", "RemainingSizeMB");
            let pct = if total_bytes > 0 {
                ((total_bytes.saturating_sub(remaining_bytes)) as f64 / total_bytes as f64)
                    * 100.0
            } else {
                0.0
            };
            let raw_status = g.get("Status").and_then(Value::as_str).unwrap_or("");
            if raw_status.starts_with("DELETED") {
                continue;
            }
            let (status, default_detail) = map_nzbget_group_status(raw_status);
            let is_post_proc =
                matches!(status, "verifying" | "repairing" | "unpacking" | "moving");
            let post_stage_pct = is_post_proc
                .then(|| {
                    g.get("PostStageProgress")
                        .and_then(Value::as_u64)
                        .map(|p| ((p as f64) / 10.0).clamp(0.0, 100.0))
                })
                .flatten();
            let post_info = g
                .get("PostInfoText")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let status_detail = if is_post_proc {
                post_info.or_else(|| default_detail.map(str::to_string))
            } else {
                None
            };
            let effective_pct = post_stage_pct.unwrap_or_else(|| pct.clamp(0.0, 100.0));
            let download_speed_bps = if status == "downloading" && !assigned_rate && global_rate_bps > 0 {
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
                external_id: nzb_id,
                title: g
                    .get("NZBName")
                    .and_then(Value::as_str)
                    .unwrap_or("Unknown")
                    .to_string(),
                category: g
                    .get("Category")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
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
                remote_output_path: g
                    .get("DestDir")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                mapped_output_path: None,
                error_message: None,
            });
        }
    }

    // 2. History (completed & failed)
    let hist_val = rpc_call(http, conn, "history", json!([false])).await?;
    if let Some(hist) = hist_val.as_array() {
        for h in hist.iter().take(150) {
            let Some((nzb_id_num, item)) = parse_nzbget_history_entry(h, client_id, client_name)
            else {
                continue;
            };
            if nzb_id_num > 0 && seen_ids.contains(&nzb_id_num) {
                continue;
            }
            items.push(item);
        }
    }

    Ok(items)
}

pub async fn remove_download(
    http: &reqwest::Client,
    conn: &ClientConnection,
    external_id: &str,
    delete_files: bool,
) -> Result<()> {
    let id_num: i64 = external_id
        .parse()
        .context("NZBGet external_id must be a numeric NZBID")?;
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

fn map_nzbget_history_status(raw_status: &str) -> &'static str {
    let upper = raw_status.trim().to_ascii_uppercase();
    if upper.starts_with("SUCCESS") {
        "completed"
    } else if upper.starts_with("FAILURE") || upper.starts_with("WARNING") {
        "failed"
    } else {
        "queued"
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

fn format_nzbget_failure_reason(h: &Value, raw_status: &str) -> String {
    let unpack = h
        .get("UnpackStatus")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let par = h
        .get("ParStatus")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let mv = h
        .get("MoveStatus")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let del = h
        .get("DeleteStatus")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let health = h.get("Health").and_then(Value::as_u64);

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
mod tests {
    use super::*;

    #[test]
    fn maps_nzbget_post_processing_statuses() {
        assert_eq!(map_nzbget_group_status("UNPACKING").0, "unpacking");
        assert_eq!(map_nzbget_group_status("VERIFYING_SOURCES").0, "verifying");
        assert_eq!(map_nzbget_group_status("REPAIRING").0, "repairing");
        assert_eq!(map_nzbget_group_status("MOVING").0, "moving");
        assert_eq!(map_nzbget_group_status("PP_QUEUED").0, "unpacking");
        assert_eq!(map_nzbget_group_status("DOWNLOADING").0, "downloading");
    }

    #[test]
    fn formats_human_readable_nzbget_failure_reasons() {
        let health_fail =
            json!({ "Status": "FAILURE/HEALTH", "Health": 824, "DeleteStatus": "HEALTH" });
        assert!(format_nzbget_failure_reason(&health_fail, "FAILURE/HEALTH").contains("82.4%"));

        let pw_fail = json!({ "Status": "FAILURE/UNPACK", "UnpackStatus": "PASSWORD" });
        assert!(format_nzbget_failure_reason(&pw_fail, "FAILURE/UNPACK").contains("password-protected"));

        let par_fail = json!({ "Status": "FAILURE/PAR", "ParStatus": "FAILURE", "Health": 910 });
        assert!(format_nzbget_failure_reason(&par_fail, "FAILURE/PAR").contains("PAR2 repair failed"));
    }

    #[test]
    fn maps_nzbget_history_statuses_and_rejects_warnings_as_failed() {
        assert_eq!(map_nzbget_history_status("SUCCESS/ALL"), "completed");
        assert_eq!(map_nzbget_history_status("SUCCESS/UNPACK"), "completed");
        assert_eq!(map_nzbget_history_status("SUCCESS/PAR"), "completed");

        for warn in [
            "WARNING/DAMAGED",
            "WARNING/HEALTH",
            "WARNING/REPAIRABLE",
            "WARNING/PASSWORD",
            "WARNING/SPACE",
            "WARNING/UNPACK",
            "WARNING/SCRIPT",
        ] {
            assert_eq!(
                map_nzbget_history_status(warn),
                "failed",
                "expected {warn} to map to failed"
            );
        }
        assert_eq!(map_nzbget_history_status("FAILURE/HEALTH"), "failed");
        assert_eq!(map_nzbget_history_status("FAILURE/UNPACK"), "failed");

        let dmg = json!({ "Status": "WARNING/DAMAGED" });
        assert!(format_nzbget_failure_reason(&dmg, "WARNING/DAMAGED").contains("damaged"));
        let pw = json!({ "Status": "WARNING/PASSWORD" });
        assert!(format_nzbget_failure_reason(&pw, "WARNING/PASSWORD").contains("password-protected"));
        let space = json!({ "Status": "WARNING/SPACE" });
        assert!(format_nzbget_failure_reason(&space, "WARNING/SPACE").contains("disk space"));
        let health = json!({ "Status": "WARNING/HEALTH", "Health": 880 });
        assert!(format_nzbget_failure_reason(&health, "WARNING/HEALTH").contains("88.0%"));
    }

    #[tokio::test]
    async fn fetch_history_by_ids_finds_entries_beyond_150_cap() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mut entries = Vec::with_capacity(210);
        for i in 1..=210_i64 {
            entries.push(json!({
                "NZBID": i,
                "Name": format!("Release.{i}"),
                "Category": "movies",
                "Status": "SUCCESS/ALL",
                "FileSizeMB": 100,
                "FinalDir": format!("/downloads/Release.{i}")
            }));
        }

        let srv = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/jsonrpc"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "version": "1.1",
                "result": entries,
                "error": null
            })))
            .expect(1)
            .mount(&srv)
            .await;

        let conn = ClientConnection {
            client_type: DownloadClientType::Nzbget,
            base_url: srv.uri(),
            username: None,
            secret: None,
            ignore_tls_errors: false,
            completed_path: None,
        };
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let found = fetch_history_by_ids(&http, &conn, "1", "NZBGet", &["205".to_string()])
            .await
            .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].external_id, "205");
        assert_eq!(found[0].status, "completed");
        assert_eq!(
            found[0].remote_output_path.as_deref(),
            Some("/downloads/Release.205")
        );
    }

    #[tokio::test]
    async fn add_download_sends_configured_priority_param() {
        use marquee_domain::DownloadClientOptions;
        use wiremock::matchers::{body_json, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let srv = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/jsonrpc"))
            .and(body_json(json!({
                "version": "1.1",
                "method": "append",
                "params": [
                    "Show.S01E01.nzb",
                    "https://idx.example/get/1",
                    "tv",
                    50,
                    false,
                    false,
                    "",
                    0,
                    "SCORE",
                    []
                ]
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "version": "1.1",
                "result": 42,
                "error": null
            })))
            .expect(1)
            .mount(&srv)
            .await;

        let conn = ClientConnection {
            client_type: DownloadClientType::Nzbget,
            base_url: srv.uri(),
            username: None,
            secret: None,
            ignore_tls_errors: false,
            completed_path: None,
        };
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let id = add_download(
            &http,
            &conn,
            &AddDownloadRequest {
                download_url: "https://idx.example/get/1".to_string(),
                title: "Show.S01E01".to_string(),
                category: "tv".to_string(),
                options: DownloadClientOptions {
                    usenet_recent_priority: UsenetPriority::High,
                    usenet_older_priority: UsenetPriority::Low,
                    ..Default::default()
                },
                is_recent: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(id.as_deref(), Some("42"));
    }

    #[test]
    fn nzbget_group_status_maps_fetching_to_queued() {
        assert_eq!(
            map_nzbget_group_status("FETCHING"),
            ("queued", Some("Fetching NZB"))
        );
        assert_eq!(map_nzbget_group_status("DOWNLOADING"), ("downloading", None));
    }
}
