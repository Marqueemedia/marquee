//! Transmission JSON-RPC (`/transmission/rpc`) download client adapter.
//!
//! Owns Transmission RPC calls for session checks, metainfo/magnet submission, queue polling,
//! file listing, removal, and `torrent-set-location` relocation. Does *not* own torrent prefetch
//! (`downloads::payload`) or CDH orchestration (`marquee-core`).
//! Invariants: serializes HTTP 409 `X-Transmission-Session-Id` negotiation via `session_lock`;
//! validates 40/64-char hex infohashes; never overwrites existing labels on `torrent-duplicate`;
//! redacts upstream RPC errors.

use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};

use marquee_domain::{DownloadClientType, DownloadProtocol};

use crate::downloads::{
    AddDownloadRequest, ClientConnection, ClientTestResult, QueueItem, TorrentFileEntry,
    join_safe_output_path, normalize_client_tags, validate_torrent_hash,
};
use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, cache_secret_digest, read_limited_json,
    redact_secrets_in_text,
};
use crate::resilience::HttpResilience;

const SESSION_HEADER: &str = "X-Transmission-Session-Id";
const RPC_VERSION_HEADER: &str = "X-Transmission-Rpc-Version";

/// Parse `(major, minor)` from Transmission's `X-Transmission-Rpc-Version` header
/// (supports legacy integer e.g. `"17"` and Transmission 4.1+ semver e.g. `"5.4.0"` / `"6.0.0"`).
fn parse_rpc_version_header(headers: &reqwest::header::HeaderMap) -> Option<(u32, u32)> {
    let raw = headers.get(RPC_VERSION_HEADER)?.to_str().ok()?.trim();
    let mut parts = raw.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);
    Some((major, minor))
}

#[derive(Deserialize)]
struct RpcResponse {
    result: String,
    #[serde(default)]
    arguments: Value,
}

fn rpc_url(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.ends_with("/transmission/rpc") {
        trimmed.to_string()
    } else if trimmed.ends_with("/transmission") {
        format!("{trimmed}/rpc")
    } else {
        format!("{trimmed}/transmission/rpc")
    }
}

fn session_cache_key(conn: &ClientConnection) -> String {
    let url = rpc_url(&conn.base_url);
    let user = conn.username.as_deref().unwrap_or("").trim();
    let digest = cache_secret_digest(conn.secret.as_deref().unwrap_or(""));
    format!("tx:{url}:{user}:{digest}")
}

fn is_modern_rpc_version(ver: (u32, u32)) -> bool {
    // Legacy RPC integers topped out at 17; Transmission 4.1+ switched to semver 5.x/6.x.
    ver.0 >= 18 || (5..15).contains(&ver.0)
}

async fn rpc_call_inner(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    resilience: Option<&HttpResilience>,
    method: &str,
    arguments: Value,
) -> Result<Value> {
    let url = rpc_url(&conn.base_url);
    let cache_key = session_cache_key(conn);
    let cb_key = format!("transmission:{url}");
    if let Some(r) = resilience {
        r.check_circuit(&cb_key).await?;
    }
    let payload = json!({ "method": method, "arguments": arguments });

    let send = |session_id: Option<&str>| {
        let mut req = http.post(&url).json(&payload);
        if let Some(u) = conn.username.as_deref().filter(|s| !s.is_empty()) {
            req = req.basic_auth(u, conn.secret.as_deref());
        }
        if let Some(sid) = session_id {
            req = req.header(SESSION_HEADER, sid);
        }
        req.send()
    };

    let cached_sid = factory.cached_session_get(&cache_key).await;
    let mut res = match send(cached_sid.as_deref()).await {
        Ok(r) => r,
        Err(e) => {
            if let Some(r) = resilience {
                r.record_circuit_failure(&cb_key).await;
            }
            return Err(e.without_url()).context("Transmission RPC request failed");
        }
    };
    if res.status() == StatusCode::CONFLICT {
        let lock = factory.session_lock(&cache_key).await;
        let _guard = lock.lock().await;
        let current_cached = factory.cached_session_get(&cache_key).await;
        let sid = if let Some(fresh) = current_cached.filter(|s| Some(s) != cached_sid.as_ref()) {
            fresh
        } else {
            if let Some(rpc_ver) = parse_rpc_version_header(res.headers()) {
                tracing::debug!(
                    rpc_version = ?rpc_ver,
                    "detected Transmission RPC version during 409 session negotiation"
                );
            }
            let sid = res
                .headers()
                .get(SESSION_HEADER)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .context("Transmission 409 missing X-Transmission-Session-Id header")?;
            factory.cached_session_put(cache_key, sid.clone()).await;
            sid
        };
        res = match send(Some(&sid)).await {
            Ok(r) => r,
            Err(e) => {
                if let Some(r) = resilience {
                    r.record_circuit_failure(&cb_key).await;
                }
                return Err(e.without_url()).context("Transmission RPC retry failed");
            }
        };
    }

    if !res.status().is_success() {
        if let Some(r) = resilience
            && (res.status().is_server_error() || res.status() == StatusCode::TOO_MANY_REQUESTS)
        {
            r.record_circuit_failure(&cb_key).await;
        }
        bail!("Transmission RPC returned HTTP {}", res.status());
    }
    if let Some(r) = resilience {
        r.record_circuit_success(&cb_key).await;
    }

    if let Some(rpc_ver) = parse_rpc_version_header(res.headers())
        && is_modern_rpc_version(rpc_ver)
    {
        tracing::debug!(
            rpc_version = ?rpc_ver,
            method,
            "Transmission >= 4.1 RPC header observed (legacy compatibility envelope active)"
        );
    }

    let parsed: RpcResponse = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
        .await
        .context("Invalid Transmission JSON")?;
    if parsed.result != "success" {
        bail!(
            "Transmission RPC error: {}",
            redact_secrets_in_text(&parsed.result)
        );
    }
    Ok(parsed.arguments)
}

async fn rpc_call(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    method: &str,
    arguments: Value,
) -> Result<Value> {
    rpc_call_inner(http, factory, conn, None, method, arguments).await
}

pub async fn test(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    resilience: &HttpResilience,
) -> Result<ClientTestResult> {
    let args = rpc_call_inner(
        http,
        factory,
        conn,
        Some(resilience),
        "session-get",
        json!({}),
    )
    .await?;
    let version = args
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    Ok(ClientTestResult {
        ok: true,
        client_type: DownloadClientType::Transmission,
        version: Some(version.clone()),
        message: format!("Connected to Transmission {version}"),
    })
}

pub async fn add_download(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    add: &AddDownloadRequest,
) -> Result<Option<String>> {
    let args = if let Some(bytes) = &add.torrent_bytes {
        json!({
            "metainfo": BASE64_STANDARD.encode(bytes),
            "paused": add.paused,
        })
    } else {
        let valid_url = crate::downloads::validate_download_url(&add.download_url, true)?;
        json!({
            "filename": valid_url,
            "paused": add.paused,
        })
    };
    let mut raw_labels: Vec<String> = Vec::new();
    let cat = add.category.trim();
    if !cat.is_empty() {
        raw_labels.push(cat.to_string());
    }
    raw_labels.extend(add.tags.iter().cloned());
    let labels = normalize_client_tags(&raw_labels);

    let resp = rpc_call(http, factory, conn, "torrent-add", args).await?;
    let added = resp.get("torrent-added");
    let duplicate = resp.get("torrent-duplicate");
    let is_duplicate = added.is_none() && duplicate.is_some();
    let hash = added
        .or(duplicate)
        .and_then(|t| t.get("hashString"))
        .and_then(Value::as_str)
        .map(str::to_string);

    if let Some(ref h) = hash {
        let ratio_opt = add.seed_ratio_limit.filter(|r| r.is_finite() && *r >= 0.0);
        // Never overwrite existing labels on `torrent-duplicate`.
        let apply_labels = !is_duplicate && !labels.is_empty();
        if apply_labels || ratio_opt.is_some() {
            let mut set_args = json!({ "ids": [h] });
            if apply_labels {
                set_args["labels"] = json!(labels);
            }
            if let Some(ratio) = ratio_opt {
                set_args["seedRatioLimit"] = json!(ratio);
                set_args["seedRatioMode"] = json!(1);
            }
            if let Err(err) = rpc_call(http, factory, conn, "torrent-set", set_args).await {
                if apply_labels && let Some(ratio) = ratio_opt {
                    tracing::warn!(
                        hash = %h,
                        error = %redact_secrets_in_text(&err.to_string()),
                        "Transmission torrent-set with labels+ratio failed (server may be <3.0); retrying ratio only"
                    );
                    if let Err(ratio_err) = rpc_call(
                        http,
                        factory,
                        conn,
                        "torrent-set",
                        json!({
                            "ids": [h],
                            "seedRatioLimit": ratio,
                            "seedRatioMode": 1
                        }),
                    )
                    .await
                    {
                        tracing::warn!(
                            hash = %h,
                            error = %redact_secrets_in_text(&ratio_err.to_string()),
                            "Transmission torrent-set seed ratio limit failed after torrent-add succeeded; CDH will enforce limits"
                        );
                    }
                } else {
                    tracing::warn!(
                        hash = %h,
                        error = %redact_secrets_in_text(&err.to_string()),
                        "Transmission torrent-set post-add options failed after torrent-add succeeded"
                    );
                }
            }
        }
    }

    Ok(hash)
}

fn truncate_redacted(raw: &str, max_chars: usize) -> String {
    let redacted = redact_secrets_in_text(raw.trim());
    redacted.chars().take(max_chars).collect()
}

fn extract_transmission_fatal_tracker_error(t: &Value) -> Option<String> {
    let fallback_err = t
        .get("errorString")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let err_code = t.get("error").and_then(Value::as_i64).unwrap_or(0);

    if let Some(stats) = t.get("trackerStats").and_then(Value::as_array) {
        let relevant: Vec<&Value> = stats
            .iter()
            .filter(|s| {
                s.get("lastAnnounceSucceeded").is_some()
                    || s.get("lastAnnounceResult").is_some()
                    || s.get("hasAnnounced").is_some()
            })
            .collect();
        if !relevant.is_empty() {
            // Keep torrent alive if any tracker succeeded, is actively announcing, or hasn't announced yet.
            let any_healthy_or_pending = relevant.iter().any(|s| {
                s.get("announceState").and_then(Value::as_i64) == Some(3)
                    || s.get("hasAnnounced").and_then(Value::as_bool) == Some(false)
                    || s.get("lastAnnounceSucceeded").and_then(Value::as_bool) == Some(true)
            });
            if any_healthy_or_pending {
                return None;
            }
            let mut first_fatal: Option<&str> = None;
            for s in &relevant {
                let msg = s
                    .get("lastAnnounceResult")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|m| !m.is_empty())
                    .or(fallback_err);
                match msg {
                    Some(m) if crate::downloads::is_fatal_tracker_error(m) => {
                        if first_fatal.is_none() {
                            first_fatal = Some(m);
                        }
                    }
                    _ => return None,
                }
            }
            return first_fatal.map(|m| truncate_redacted(m, 256));
        }
    }

    if err_code == 2
        && let Some(msg) = fallback_err
        && crate::downloads::is_fatal_tracker_error(msg)
    {
        return Some(truncate_redacted(msg, 256));
    }
    None
}

pub async fn fetch_fatal_tracker_error(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    resilience: &HttpResilience,
    external_id: &str,
) -> Result<Option<String>> {
    let hash = validate_torrent_hash(external_id, true, false)?;
    let args = rpc_call_inner(
        http,
        factory,
        conn,
        Some(resilience),
        "torrent-get",
        json!({
            "ids": [hash],
            "fields": ["error", "errorString", "trackerStats"]
        }),
    )
    .await?;
    let Some(torrent) = args
        .get("torrents")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
    else {
        return Ok(None);
    };
    Ok(extract_transmission_fatal_tracker_error(torrent))
}

pub async fn fetch_queue(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    resilience: &HttpResilience,
    client_id: &str,
    client_name: &str,
) -> Result<Vec<QueueItem>> {
    let mut args = rpc_call_inner(
        http,
        factory,
        conn,
        Some(resilience),
        "torrent-get",
        json!({
            "fields": [
                "id", "hashString", "name", "status", "totalSize",
                "leftUntilDone", "percentDone", "rateDownload", "eta",
                "uploadRatio", "secondsSeeding", "metadataPercentComplete", "peersSendingToUs",
                "trackerStats", "downloadDir", "error", "errorString", "labels"
            ]
        }),
    )
    .await?;

    let torrents = match args.get_mut("torrents").and_then(Value::as_array_mut) {
        Some(arr) => std::mem::take(arr),
        None => return Ok(Vec::new()),
    };

    Ok(torrents
        .into_iter()
        .map(|t| {
            let hash = t
                .get("hashString")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let raw_name = t.get("name").and_then(Value::as_str).unwrap_or("");
            let name = if raw_name.trim().is_empty() {
                "Unknown".to_string()
            } else {
                raw_name.to_string()
            };
            let err_code = t.get("error").and_then(Value::as_i64).unwrap_or(0);
            let err_str = t
                .get("errorString")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(redact_secrets_in_text);
            let status_num = t.get("status").and_then(Value::as_i64).unwrap_or(0);
            let raw_pct = t.get("percentDone").and_then(Value::as_f64).unwrap_or(0.0);
            let pct = if raw_pct.is_finite() { raw_pct } else { 0.0 };
            let fatal_tracker = extract_transmission_fatal_tracker_error(&t);
            let is_fatal_tracker = pct < 1.0 && fatal_tracker.is_some();
            let status = if err_code >= 3 || is_fatal_tracker {
                "failed"
            } else {
                match status_num {
                    0 if pct >= 1.0 => "completed",
                    0 => "paused",
                    2 => "verifying",
                    1 | 3 => "queued",
                    4 => "downloading",
                    5 | 6 => "seeding",
                    _ => "downloading",
                }
            };
            let labels: Vec<String> = t
                .get("labels")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let category = labels.first().cloned();
            let download_dir = t
                .get("downloadDir")
                .and_then(Value::as_str)
                .and_then(|dir| join_safe_output_path(dir, raw_name));
            let eta = t.get("eta").and_then(Value::as_i64).filter(|&e| e >= 0);

            let rate_dl = t.get("rateDownload").and_then(Value::as_u64).unwrap_or(0);
            let meta_pct = t
                .get("metadataPercentComplete")
                .and_then(Value::as_f64)
                .unwrap_or(1.0);
            let is_metadata_stalled = status_num == 4 && meta_pct < 1.0;
            let is_stalled = status_num == 4 && rate_dl == 0 && pct < 1.0 && !is_metadata_stalled;
            let connected_seeds = t
                .get("peersSendingToUs")
                .and_then(Value::as_i64)
                .filter(|&n| n >= 0)
                .map(|n| n as i32);
            let swarm_seeds = t
                .get("trackerStats")
                .and_then(Value::as_array)
                .and_then(|stats| {
                    stats
                        .iter()
                        .filter_map(|s| s.get("seederCount").and_then(Value::as_i64))
                        .filter(|&n| n >= 0)
                        .max()
                })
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
                client_type: DownloadClientType::Transmission,
                protocol: DownloadProtocol::Torrent,
                external_id: hash,
                title: name,
                category,
                labels,
                status: status.to_string(),
                status_detail: None,
                size_bytes: t.get("totalSize").and_then(Value::as_u64).unwrap_or(0),
                remaining_bytes: t.get("leftUntilDone").and_then(Value::as_u64).unwrap_or(0),
                progress_pct: (pct * 100.0).clamp(0.0, 100.0),
                download_speed_bps: rate_dl,
                eta_seconds: eta,
                seed_ratio: t
                    .get("uploadRatio")
                    .and_then(Value::as_f64)
                    .filter(|r| r.is_finite() && *r >= 0.0),
                seed_time_secs: t
                    .get("secondsSeeding")
                    .and_then(Value::as_i64)
                    .filter(|s| *s >= 0),
                is_metadata_stalled,
                is_stalled,
                seeder_count,
                remote_output_path: download_dir,
                mapped_output_path: None,
                output_path_is_shared_root: false,
                fatal_tracker_error: fatal_tracker.clone(),
                is_actively_uploading: false,
                error_message: if status == "failed" {
                    if is_fatal_tracker {
                        fatal_tracker
                            .or(err_str)
                            .map(|m| format!("Tracker error: {m}"))
                    } else {
                        err_str
                    }
                } else {
                    None
                },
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
    rpc_call(
        http,
        factory,
        conn,
        "torrent-remove",
        json!({
            "ids": [hash],
            "delete-local-data": delete_files
        }),
    )
    .await?;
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
    let args = rpc_call_inner(
        http,
        factory,
        conn,
        Some(resilience),
        "torrent-get",
        json!({
            "ids": [hash],
            "fields": ["files"]
        }),
    )
    .await?;

    let mut out = Vec::new();
    if let Some(files) = args
        .get("torrents")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|t| t.get("files"))
        .and_then(Value::as_array)
    {
        for f in files {
            if let Some(name) = f.get("name").and_then(Value::as_str) {
                out.push(TorrentFileEntry {
                    path: name.to_string(),
                    size_bytes: f.get("length").and_then(Value::as_u64).unwrap_or(0),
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
        "torrent-set-location",
        json!({
            "ids": [hash],
            "location": clean_dest,
            "move": true
        }),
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
            "torrent-set",
            json!({
                "ids": [hash],
                "seedRatioLimit": r,
                "seedRatioMode": 1
            }),
        )
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fetch_queue_uses_max_of_connected_and_tracker_swarm_seeders() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let srv = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/transmission/rpc"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "result": "success",
                "arguments": {
                    "torrents": [
                        {
                            "id": 1,
                            "hashString": "1111111111111111111111111111111111111111",
                            "name": "Queued.Healthy.Torrent",
                            "status": 3,
                            "totalSize": 2000,
                            "leftUntilDone": 2000,
                            "percentDone": 0.0,
                            "rateDownload": 0,
                            "eta": -1,
                            "peersSendingToUs": 0,
                            "trackerStats": [
                                { "seederCount": -1 },
                                { "seederCount": 19 },
                                { "seederCount": 7 }
                            ],
                            "downloadDir": "/downloads",
                            "error": 0,
                            "errorString": "",
                            "labels": ["movies"]
                        },
                        {
                            "id": 2,
                            "hashString": "2222222222222222222222222222222222222222",
                            "name": "Downloading.Connected.Torrent",
                            "status": 4,
                            "totalSize": 2000,
                            "leftUntilDone": 1000,
                            "percentDone": 0.5,
                            "rateDownload": 4096,
                            "eta": 10,
                            "peersSendingToUs": 5,
                            "trackerStats": [{ "seederCount": -1 }],
                            "downloadDir": "/downloads",
                            "error": 0,
                            "errorString": "",
                            "labels": []
                        }
                    ]
                }
            })))
            .mount(&srv)
            .await;

        let conn = ClientConnection {
            client_type: DownloadClientType::Transmission,
            base_url: srv.uri(),
            username: None,
            secret: None,
            ignore_tls_errors: false,
            completed_path: None,
        };
        let factory = HttpClientFactory::new_default();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let resilience = HttpResilience::new();

        let items = fetch_queue(&http, &factory, &conn, &resilience, "1", "Transmission")
            .await
            .unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].status, "queued");
        assert_eq!(items[0].seeder_count, Some(19));
        assert_eq!(items[1].seeder_count, Some(5));
    }

    #[tokio::test]
    async fn fetch_queue_treats_local_error_code_3_as_failed_even_at_100_percent() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let srv = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/transmission/rpc"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "result": "success",
                "arguments": {
                    "torrents": [
                        {
                            "id": 10,
                            "hashString": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                            "name": "Missing.Local.Data.2025",
                            "status": 0,
                            "totalSize": 4000,
                            "leftUntilDone": 0,
                            "percentDone": 1.0,
                            "rateDownload": 0,
                            "eta": -1,
                            "downloadDir": "/downloads",
                            "error": 3,
                            "errorString": "No data found! Ensure your drives are connected.",
                            "labels": ["movies"]
                        },
                        {
                            "id": 11,
                            "hashString": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                            "name": "Tracker.Error.Seeding.2025",
                            "status": 6,
                            "totalSize": 4000,
                            "leftUntilDone": 0,
                            "percentDone": 1.0,
                            "rateDownload": 0,
                            "eta": -1,
                            "downloadDir": "/downloads",
                            "error": 2,
                            "errorString": "Tracker returned 502 Bad Gateway",
                            "labels": ["movies"]
                        }
                    ]
                }
            })))
            .mount(&srv)
            .await;

        let conn = ClientConnection {
            client_type: DownloadClientType::Transmission,
            base_url: srv.uri(),
            username: None,
            secret: None,
            ignore_tls_errors: false,
            completed_path: None,
        };
        let factory = HttpClientFactory::new_default();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let resilience = HttpResilience::new();

        let items = fetch_queue(&http, &factory, &conn, &resilience, "1", "Transmission")
            .await
            .unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].status, "failed");
        assert_eq!(
            items[0].error_message.as_deref(),
            Some("No data found! Ensure your drives are connected.")
        );
        assert_eq!(items[1].status, "seeding");
        assert_eq!(items[1].error_message, None);
    }

    #[test]
    fn parse_rpc_version_handles_legacy_and_semver() {
        let mut h = reqwest::header::HeaderMap::new();
        h.insert(RPC_VERSION_HEADER, "5.4.0".parse().unwrap());
        assert_eq!(parse_rpc_version_header(&h), Some((5, 4)));
        assert!(is_modern_rpc_version((5, 4)));
        h.insert(RPC_VERSION_HEADER, "17".parse().unwrap());
        assert_eq!(parse_rpc_version_header(&h), Some((17, 0)));
        assert!(!is_modern_rpc_version((17, 0)));
    }

    #[tokio::test]
    async fn fetch_queue_populates_seed_time_and_multi_tracker_fatal_error_preserving_seeding() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let srv = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/transmission/rpc"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "result": "success",
                "arguments": {
                    "torrents": [
                        {
                            "id": 21,
                            "hashString": "1111111111111111111111111111111111111111",
                            "name": "Trumped.All.Trackers.2026",
                            "status": 6,
                            "totalSize": 4000,
                            "leftUntilDone": 0,
                            "percentDone": 1.0,
                            "rateDownload": 0,
                            "secondsSeeding": 7200,
                            "eta": -1,
                            "trackerStats": [
                                {
                                    "hasAnnounced": true,
                                    "lastAnnounceSucceeded": false,
                                    "lastAnnounceResult": "Torrent has been trumped"
                                },
                                {
                                    "hasAnnounced": true,
                                    "lastAnnounceSucceeded": false,
                                    "lastAnnounceResult": "Unregistered torrent"
                                }
                            ],
                            "downloadDir": "/downloads",
                            "error": 2,
                            "errorString": "Torrent has been trumped",
                            "labels": ["movies"]
                        },
                        {
                            "id": 22,
                            "hashString": "2222222222222222222222222222222222222222",
                            "name": "Mixed.Trackers.Healthy.2026",
                            "status": 6,
                            "totalSize": 4000,
                            "leftUntilDone": 0,
                            "percentDone": 1.0,
                            "rateDownload": 0,
                            "secondsSeeding": 3600,
                            "eta": -1,
                            "trackerStats": [
                                {
                                    "hasAnnounced": true,
                                    "lastAnnounceSucceeded": false,
                                    "lastAnnounceResult": "Unregistered torrent"
                                },
                                {
                                    "hasAnnounced": true,
                                    "lastAnnounceSucceeded": true,
                                    "lastAnnounceResult": "Success"
                                }
                            ],
                            "downloadDir": "/downloads",
                            "error": 2,
                            "errorString": "Unregistered torrent",
                            "labels": ["movies"]
                        }
                    ]
                }
            })))
            .mount(&srv)
            .await;

        let conn = ClientConnection {
            client_type: DownloadClientType::Transmission,
            base_url: srv.uri(),
            username: None,
            secret: None,
            ignore_tls_errors: false,
            completed_path: None,
        };
        let factory = HttpClientFactory::new_default();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let resilience = HttpResilience::new();

        let items = fetch_queue(&http, &factory, &conn, &resilience, "1", "Transmission")
            .await
            .unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].status, "seeding");
        assert_eq!(items[0].error_message, None);
        assert_eq!(items[0].seed_time_secs, Some(7200));
        assert_eq!(
            items[0].fatal_tracker_error.as_deref(),
            Some("Torrent has been trumped")
        );
        assert_eq!(items[1].status, "seeding");
        assert_eq!(items[1].seed_time_secs, Some(3600));
        assert_eq!(items[1].fatal_tracker_error, None);
    }

    #[test]
    fn rpc_url_handles_transmission_suffix_without_doubling() {
        assert_eq!(rpc_url("http://tx:9091"), "http://tx:9091/transmission/rpc");
        assert_eq!(
            rpc_url("http://tx:9091/"),
            "http://tx:9091/transmission/rpc"
        );
        assert_eq!(
            rpc_url("http://tx:9091/transmission"),
            "http://tx:9091/transmission/rpc"
        );
        assert_eq!(
            rpc_url("http://tx:9091/transmission/"),
            "http://tx:9091/transmission/rpc"
        );
        assert_eq!(
            rpc_url("http://tx:9091/transmission/rpc"),
            "http://tx:9091/transmission/rpc"
        );
    }
}
