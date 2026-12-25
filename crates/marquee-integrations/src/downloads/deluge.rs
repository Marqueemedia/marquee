//! Deluge Web JSON-RPC (`/json`) download client adapter.
//!
//! Owns password-only `auth.login` session handling, torrent submission, Label-plugin category
//! assignment, queue/file queries, removal, and `core.move_storage` relocation. Does *not* own
//! torrent prefetch (`downloads::payload`) or CDH orchestration (`marquee-core`).
//! Quirks: caches the `_session_id` cookie in `HttpClientFactory` and re-authenticates once on
//! 401/403 or unauthenticated RPC responses.

use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use reqwest::StatusCode;
use reqwest::header::{COOKIE, SET_COOKIE};
use serde::Deserialize;
use serde_json::{Value, json};

use marquee_domain::{DownloadClientType, DownloadProtocol};

use crate::downloads::{
    AddDownloadRequest, ClientConnection, ClientTestResult, QueueItem, TorrentFileEntry,
    starts_with_ascii_ci,
};
use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, cache_secret_digest, read_limited_json,
    redact_url_secrets,
};

#[derive(Deserialize)]
struct DelugeRpcResponse {
    result: Option<Value>,
    error: Option<Value>,
}

fn rpc_url(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.ends_with("/json") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/json")
    }
}

fn session_cache_key(conn: &ClientConnection) -> String {
    let url = rpc_url(&conn.base_url);
    let digest = cache_secret_digest(conn.secret.as_deref().unwrap_or(""));
    format!("deluge:{url}:{digest}")
}

async fn login(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    force_refresh: bool,
) -> Result<Option<String>> {
    let cache_key = session_cache_key(conn);
    if !force_refresh && let Some(cached) = factory.cached_session_get(&cache_key).await {
        return Ok(Some(cached));
    }

    let url = rpc_url(&conn.base_url);
    let password = conn.secret.as_deref().unwrap_or("");
    let res = http
        .post(&url)
        .json(&json!({
            "id": 1,
            "method": "auth.login",
            "params": [password]
        }))
        .send()
        .await
        .map_err(|e| e.without_url())
        .with_context(|| format!("Deluge auth.login failed at {}", redact_url_secrets(&url)))?;

    if !res.status().is_success() {
        bail!("Deluge auth.login returned HTTP {}", res.status());
    }

    let cookie = res
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .filter_map(|s| s.split(';').next())
        .map(str::trim)
        .find(|pair| pair.starts_with("_session_id="))
        .map(str::to_string);

    let parsed: DelugeRpcResponse = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
        .await
        .context("Invalid Deluge auth JSON")?;
    if parsed.error.is_some() || parsed.result == Some(Value::Bool(false)) {
        bail!("Deluge rejected password");
    }

    // Fresh or restarted Deluge Web UI instances often start disconnected from `deluged`.
    ensure_daemon_connected(http, conn, cookie.as_deref()).await;

    if let Some(ref c) = cookie {
        factory.cached_session_put(cache_key, c.clone()).await;
    }

    Ok(cookie)
}

async fn ensure_daemon_connected(
    http: &reqwest::Client,
    conn: &ClientConnection,
    cookie: Option<&str>,
) -> bool {
    let Ok(Value::Bool(false)) = rpc_call_raw(http, conn, cookie, "web.connected", json!([])).await
    else {
        return false;
    };
    let Ok(Value::Array(hosts)) = rpc_call_raw(http, conn, cookie, "web.get_hosts", json!([])).await
    else {
        return false;
    };
    let host_id = hosts
        .iter()
        .find(|h| {
            h.get(1)
                .and_then(Value::as_str)
                .is_some_and(|addr| addr == "127.0.0.1" || addr == "localhost")
        })
        .or_else(|| hosts.first())
        .and_then(|h| h.get(0))
        .and_then(Value::as_str);

    if let Some(id) = host_id {
        rpc_call_raw(http, conn, cookie, "web.connect", json!([id]))
            .await
            .is_ok()
    } else {
        false
    }
}

enum DelugeRpcError {
    AuthExpired(anyhow::Error),
    DaemonDisconnected(anyhow::Error),
    Other(anyhow::Error),
}

impl DelugeRpcError {
    fn into_anyhow(self) -> anyhow::Error {
        match self {
            Self::AuthExpired(e) | Self::DaemonDisconnected(e) | Self::Other(e) => e,
        }
    }
}

fn is_deluge_unauthenticated_json(err: &Value) -> bool {
    if err.get("code").and_then(Value::as_i64) == Some(1) {
        return true;
    }
    err.get("message")
        .and_then(Value::as_str)
        .or_else(|| err.as_str())
        .is_some_and(|msg| msg.to_ascii_lowercase().contains("not authenticated"))
}

fn is_deluge_disconnected_json(err: &Value) -> bool {
    if err.get("code").and_then(Value::as_i64) == Some(2) {
        return true;
    }
    err.get("message")
        .and_then(Value::as_str)
        .or_else(|| err.as_str())
        .is_some_and(|msg| {
            let low = msg.to_ascii_lowercase();
            low.contains("not connected")
                || low.contains("unknown method")
                || low.contains("no daemon")
        })
}

async fn rpc_call_raw(
    http: &reqwest::Client,
    conn: &ClientConnection,
    cookie: Option<&str>,
    method: &str,
    params: Value,
) -> std::result::Result<Value, DelugeRpcError> {
    let url = rpc_url(&conn.base_url);
    let mut req = http.post(&url).json(&json!({
        "id": 2,
        "method": method,
        "params": params
    }));
    if let Some(c) = cookie {
        req = req.header(COOKIE, c);
    }
    let res = req
        .send()
        .await
        .map_err(|e| e.without_url())
        .with_context(|| format!("Deluge RPC '{method}' failed"))
        .map_err(DelugeRpcError::Other)?;
    let status = res.status();
    if !status.is_success() {
        let err = anyhow::anyhow!("Deluge RPC '{method}' returned HTTP {status}");
        if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
            return Err(DelugeRpcError::AuthExpired(err));
        }
        return Err(DelugeRpcError::Other(err));
    }
    let parsed: DelugeRpcResponse = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
        .await
        .context("Invalid Deluge JSON")
        .map_err(DelugeRpcError::Other)?;
    if let Some(err) = parsed.error {
        let anyhow_err = anyhow::anyhow!("Deluge RPC '{method}' error: {err}");
        if is_deluge_unauthenticated_json(&err) {
            return Err(DelugeRpcError::AuthExpired(anyhow_err));
        }
        if is_deluge_disconnected_json(&err) {
            return Err(DelugeRpcError::DaemonDisconnected(anyhow_err));
        }
        return Err(DelugeRpcError::Other(anyhow_err));
    }
    Ok(parsed.result.unwrap_or(Value::Null))
}

async fn rpc_call(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    method: &str,
    params: Value,
) -> Result<Value> {
    let cookie = login(http, factory, conn, false).await?;
    match rpc_call_raw(http, conn, cookie.as_deref(), method, params.clone()).await {
        Ok(val) => Ok(val),
        Err(DelugeRpcError::AuthExpired(_)) => {
            let cache_key = session_cache_key(conn);
            let evicted = match cookie.as_deref() {
                Some(failed) => {
                    factory
                        .cached_session_invalidate_if_matches(&cache_key, failed)
                        .await
                }
                None => true,
            };
            let fresh = login(http, factory, conn, evicted).await?;
            let fresh = if let (Some(failed), Some(got)) = (cookie.as_deref(), fresh.as_deref())
                && failed == got
            {
                login(http, factory, conn, true).await?
            } else {
                fresh
            };
            rpc_call_raw(http, conn, fresh.as_deref(), method, params)
                .await
                .map_err(DelugeRpcError::into_anyhow)
        }
        Err(DelugeRpcError::DaemonDisconnected(err)) => {
            // Cached Web UI session stayed valid across a `deluged` daemon restart: reconnect
            // to the daemon host once and retry the RPC call.
            if ensure_daemon_connected(http, conn, cookie.as_deref()).await {
                rpc_call_raw(http, conn, cookie.as_deref(), method, params)
                    .await
                    .map_err(DelugeRpcError::into_anyhow)
            } else {
                Err(err)
            }
        }
        Err(DelugeRpcError::Other(err)) => Err(err),
    }
}

pub async fn test(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
) -> Result<ClientTestResult> {
    // Deluge 2.x replaced `daemon.info` with `daemon.get_version`; try 2.x first and fall back to 1.x.
    let version_val = match rpc_call(http, factory, conn, "daemon.get_version", json!([])).await {
        Ok(v) => v,
        Err(v2_err) => rpc_call(http, factory, conn, "daemon.info", json!([]))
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
    let options = json!({ "add_paused": add.paused });

    let (method, params) = if let Some(bytes) = &add.torrent_bytes {
        let safe_name: String = add
            .title
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ') {
                    c
                } else {
                    '_'
                }
            })
            .take(120)
            .collect();
        let filename = if safe_name.trim().is_empty() {
            "release.torrent".to_string()
        } else {
            format!("{}.torrent", safe_name.trim())
        };
        (
            "core.add_torrent_file",
            json!([filename, BASE64_STANDARD.encode(bytes), options]),
        )
    } else {
        let trimmed_url = valid_url.unwrap_or(add.download_url.trim());
        if starts_with_ascii_ci(trimmed_url, b"magnet:") {
            ("core.add_torrent_magnet", json!([trimmed_url, options]))
        } else {
            ("core.add_torrent_url", json!([trimmed_url, options]))
        }
    };

    let hash_val = rpc_call(http, factory, conn, method, params).await?;

    let hash = hash_val.as_str().map(str::to_string);
    if let Some(ref h) = hash {
        if let Some(cat_label) = sanitize_deluge_label(&add.category) {
            if let Err(err) = rpc_call(http, factory, conn, "label.add", json!([cat_label])).await {
                tracing::debug!(label = %cat_label, error = ?err, "Deluge label.add skipped");
            }
            if let Err(err) =
                rpc_call(http, factory, conn, "label.set_torrent", json!([h, cat_label])).await
            {
                tracing::warn!(hash = %h, label = %cat_label, error = ?err, "Deluge label.set_torrent failed");
            }
        }
        if let Some(ratio) = add.seed_ratio_limit.filter(|r| r.is_finite() && *r >= 0.0)
            && let Err(err) = rpc_call(
                http,
                factory,
                conn,
                "core.set_torrent_options",
                json!([[h], {
                    "stop_at_ratio": true,
                    "stop_ratio": ratio
                }]),
            )
            .await
        {
            tracing::warn!(
                hash = %h,
                error = ?err,
                "Deluge core.set_torrent_options failed after torrent add succeeded; CDH will enforce seed limits"
            );
        }
    }

    Ok(hash)
}

pub async fn fetch_queue(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    client_id: &str,
    client_name: &str,
) -> Result<Vec<QueueItem>> {
    let result = rpc_call(
        http,
        factory,
        conn,
        "core.get_torrents_status",
        json!([
            {},
            [
                "name",
                "state",
                "total_size",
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
                "tracker_status"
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
            let name = t
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("Unknown")
                .to_string();
            let state = t.get("state").and_then(Value::as_str).unwrap_or("");
            let progress = t.get("progress").and_then(Value::as_f64).unwrap_or(0.0);
            let total_size = t.get("total_size").and_then(Value::as_u64).unwrap_or(0);
            let remaining =
                ((total_size as f64) * (1.0 - (progress / 100.0).clamp(0.0, 1.0))) as u64;
            let raw_msg = t
                .get("message")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let raw_tracker_status = t
                .get("tracker_status")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let fatal_tracker_msg = if progress < 100.0 {
                raw_tracker_status
                    .filter(|m| crate::downloads::is_fatal_tracker_error(m))
                    .or_else(|| raw_msg.filter(|m| crate::downloads::is_fatal_tracker_error(m)))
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
                .and_then(|dir| resolve_output_path(dir, raw_name));
            let error_message = if status == "failed" {
                if let Some(tmsg) = fatal_tracker_msg {
                    Some(format!("Tracker error: {tmsg}"))
                } else {
                    raw_msg.map(str::to_string)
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
    let val = rpc_call(
        http,
        factory,
        conn,
        "core.remove_torrent",
        json!([external_id, delete_files]),
    )
    .await?;
    if val.as_bool() == Some(false) {
        bail!("Deluge failed to remove torrent '{external_id}'");
    }
    Ok(())
}

pub async fn fetch_torrent_files(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    external_id: &str,
) -> Result<Vec<TorrentFileEntry>> {
    let val = rpc_call(
        http,
        factory,
        conn,
        "core.get_torrent_status",
        json!([external_id, ["files"]]),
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
    rpc_call(
        http,
        factory,
        conn,
        "core.move_storage",
        json!([[external_id], destination_path]),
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
    if let Some(r) = ratio.filter(|r| r.is_finite() && *r >= 0.0) {
        rpc_call(
            http,
            factory,
            conn,
            "core.set_torrent_options",
            json!([[external_id], {
                "stop_at_ratio": true,
                "stop_ratio": r
            }]),
        )
        .await?;
    }
    Ok(())
}

fn resolve_output_path(save_path: &str, name: &str) -> Option<String> {
    let dir = save_path.trim();
    if dir.is_empty() {
        return None;
    }
    let leaf = name.trim();
    if leaf.is_empty()
        || leaf == "."
        || leaf == ".."
        || leaf.contains('/')
        || leaf.contains('\\')
        || leaf.contains('\0')
    {
        return None;
    }
    let sep = if dir.contains('\\') && !dir.contains('/') {
        '\\'
    } else {
        '/'
    };
    let clean_dir = dir.trim_end_matches(['/', '\\']);
    if clean_dir.is_empty() {
        Some(format!("{sep}{leaf}"))
    } else {
        Some(format!("{clean_dir}{sep}{leaf}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn fetch_queue_uses_total_seeds_swarm_count_for_deluge() {

        let srv = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/json"))
            .and(body_string_contains("auth.login"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("set-cookie", "_session_id=test-deluge-sid; Path=/")
                    .set_body_json(json!({ "id": 1, "result": true, "error": null })),
            )
            .mount(&srv)
            .await;
        Mock::given(method("POST"))
            .and(path("/json"))
            .and(body_string_contains("web.connected"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "id": 2, "result": true, "error": null })),
            )
            .mount(&srv)
            .await;
        Mock::given(method("POST"))
            .and(path("/json"))
            .and(body_string_contains("core.get_torrents_status"))
            .and(body_string_contains("total_seeds"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": 2,
                "result": {
                    "3333333333333333333333333333333333333333": {
                        "name": "Queued.Deluge.Release",
                        "state": "Queued",
                        "total_size": 5000,
                        "progress": 0.0,
                        "download_payload_rate": 0,
                        "eta": 0,
                        "ratio": 0.0,
                        "seeding_time": 0,
                        "num_seeds": 0,
                        "total_seeds": 31,
                        "save_path": "/downloads",
                        "label": "marqueemovies",
                        "message": ""
                    }
                },
                "error": null
            })))
            .mount(&srv)
            .await;

        let conn = ClientConnection {
            client_type: DownloadClientType::Deluge,
            base_url: srv.uri(),
            username: None,
            secret: Some("deluge".to_string()),
            ignore_tls_errors: false,
            completed_path: None,
        };
        let factory = HttpClientFactory::new_default();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();

        let items = fetch_queue(&http, &factory, &conn, "1", "Deluge")
            .await
            .unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].status, "queued");
        assert_eq!(items[0].seeder_count, Some(31));
    }

    #[tokio::test]
    async fn deluge_allocating_maps_to_queued() {
        let srv = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/json"))
            .and(body_string_contains("auth.login"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": 1,
                "result": true,
                "error": null
            })))
            .mount(&srv)
            .await;
        Mock::given(method("POST"))
            .and(path("/json"))
            .and(body_string_contains("core.get_torrents_status"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": 2,
                "result": {
                    "4444444444444444444444444444444444444444": {
                        "name": "Allocating.Deluge.Release",
                        "state": "Allocating",
                        "total_size": 5000,
                        "progress": 0.0,
                        "download_payload_rate": 0,
                        "eta": 0,
                        "ratio": 0.0,
                        "seeding_time": 0,
                        "num_seeds": 0,
                        "total_seeds": 10,
                        "save_path": "/downloads",
                        "label": "marqueemovies",
                        "message": ""
                    }
                },
                "error": null
            })))
            .mount(&srv)
            .await;

        let conn = ClientConnection {
            client_type: DownloadClientType::Deluge,
            base_url: srv.uri(),
            username: None,
            secret: Some("deluge".to_string()),
            ignore_tls_errors: false,
            completed_path: None,
        };
        let factory = HttpClientFactory::new_default();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();

        let items = fetch_queue(&http, &factory, &conn, "1", "Deluge")
            .await
            .unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].status, "queued");
    }
}
