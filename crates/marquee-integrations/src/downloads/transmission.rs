//! Transmission JSON-RPC (`/transmission/rpc`) download client adapter.
//!
//! Owns Transmission RPC calls for session checks, metainfo/magnet submission, queue polling,
//! file listing, removal, and `torrent-set-location` relocation. Does *not* own torrent prefetch
//! (`downloads::payload`) or CDH state transitions (`marquee-core`).
//! Quirks: handles HTTP 409 `X-Transmission-Session-Id` CSRF negotiation and caches the session
//! token per `(url, user, secret_digest)` in `HttpClientFactory` alongside optional Basic Auth.

use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};

use marquee_domain::{DownloadClientType, DownloadProtocol};

use crate::downloads::{
    AddDownloadRequest, ClientConnection, ClientTestResult, QueueItem, TorrentFileEntry,
    normalize_client_tags,
};
use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, cache_secret_digest, read_limited_json,
};

const SESSION_HEADER: &str = "X-Transmission-Session-Id";
const RPC_VERSION_HEADER: &str = "X-Transmission-Rpc-Version";

/// Parse the major RPC protocol version from Transmission's `X-Transmission-Rpc-Version` header
/// (e.g. `"17"` or `"18.0.0"` in Transmission 4.1+).
fn parse_rpc_version_header(headers: &reqwest::header::HeaderMap) -> Option<u32> {
    let raw = headers.get(RPC_VERSION_HEADER)?.to_str().ok()?.trim();
    raw.split('.').next()?.parse::<u32>().ok()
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

async fn rpc_call(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    method: &str,
    arguments: Value,
) -> Result<Value> {
    let url = rpc_url(&conn.base_url);
    let cache_key = session_cache_key(conn);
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
    let mut res = send(cached_sid.as_deref())
        .await
        .map_err(|e| e.without_url())
        .context("Transmission RPC request failed")?;
    if res.status() == StatusCode::CONFLICT {
        if let Some(rpc_ver) = parse_rpc_version_header(res.headers()) {
            tracing::debug!(
                rpc_version = rpc_ver,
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
        res = send(Some(&sid))
            .await
            .map_err(|e| e.without_url())
            .context("Transmission RPC retry failed")?;
    }

    if !res.status().is_success() {
        bail!("Transmission RPC returned HTTP {}", res.status());
    }

    if let Some(rpc_ver) = parse_rpc_version_header(res.headers())
        && rpc_ver >= 18
    {
        tracing::debug!(
            rpc_version = rpc_ver,
            method,
            "Transmission >= 4.1 RPC header observed (legacy compatibility envelope active)"
        );
    }

    let parsed: RpcResponse = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
        .await
        .context("Invalid Transmission JSON")?;
    if parsed.result != "success" {
        bail!("Transmission RPC error: {}", parsed.result);
    }
    Ok(parsed.arguments)
}

pub async fn test(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
) -> Result<ClientTestResult> {
    let args = rpc_call(http, factory, conn, "session-get", json!({})).await?;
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
    let hash = resp
        .get("torrent-added")
        .or_else(|| resp.get("torrent-duplicate"))
        .and_then(|t| t.get("hashString"))
        .and_then(Value::as_str)
        .map(str::to_string);

    if let Some(ref h) = hash {
        let ratio_opt = add.seed_ratio_limit.filter(|r| r.is_finite() && *r >= 0.0);
        if !labels.is_empty() || ratio_opt.is_some() {
            let mut set_args = json!({ "ids": [h] });
            if !labels.is_empty() {
                set_args["labels"] = json!(labels);
            }
            if let Some(ratio) = ratio_opt {
                set_args["seedRatioLimit"] = json!(ratio);
                set_args["seedRatioMode"] = json!(1);
            }
            if let Err(err) = rpc_call(http, factory, conn, "torrent-set", set_args).await {
                if !labels.is_empty()
                    && let Some(ratio) = ratio_opt
                {
                    tracing::warn!(
                        hash = %h,
                        error = ?err,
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
                            error = ?ratio_err,
                            "Transmission torrent-set seed ratio limit failed after torrent-add succeeded; CDH will enforce limits"
                        );
                    }
                } else {
                    tracing::warn!(
                        hash = %h,
                        error = ?err,
                        "Transmission torrent-set post-add options failed after torrent-add succeeded"
                    );
                }
            }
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
    let args = rpc_call(
        http,
        factory,
        conn,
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

    let torrents = args
        .get("torrents")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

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
                .map(str::to_string);
            let status_num = t.get("status").and_then(Value::as_i64).unwrap_or(0);
            let pct = t.get("percentDone").and_then(Value::as_f64).unwrap_or(0.0);
            let is_fatal_tracker = err_code == 2
                && pct < 1.0
                && err_str
                    .as_deref()
                    .is_some_and(crate::downloads::is_fatal_tracker_error);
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
                .and_then(|dir| resolve_output_path(dir, raw_name));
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
                error_message: if status == "failed" {
                    if is_fatal_tracker {
                        err_str.map(|m| format!("Tracker error: {m}"))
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
    rpc_call(
        http,
        factory,
        conn,
        "torrent-remove",
        json!({
            "ids": [external_id],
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
    external_id: &str,
) -> Result<Vec<TorrentFileEntry>> {
    let args = rpc_call(
        http,
        factory,
        conn,
        "torrent-get",
        json!({
            "ids": [external_id],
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
    rpc_call(
        http,
        factory,
        conn,
        "torrent-set-location",
        json!({
            "ids": [external_id],
            "location": destination_path,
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
    if let Some(r) = ratio.filter(|r| r.is_finite() && *r >= 0.0) {
        rpc_call(
            http,
            factory,
            conn,
            "torrent-set",
            json!({
                "ids": [external_id],
                "seedRatioLimit": r,
                "seedRatioMode": 1
            }),
        )
        .await?;
    }
    Ok(())
}

fn resolve_output_path(download_dir: &str, name: &str) -> Option<String> {
    let dir = download_dir.trim();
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
                            "trackerStats": [
                                { "seederCount": -1 }
                            ],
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

        let items = fetch_queue(&http, &factory, &conn, "1", "Transmission")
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

        let items = fetch_queue(&http, &factory, &conn, "1", "Transmission")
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
    fn resolve_output_path_joins_safe_names_and_rejects_unsafe_ones() {
        assert_eq!(
            resolve_output_path("/downloads/", "Movie.2025.1080p.mkv").as_deref(),
            Some("/downloads/Movie.2025.1080p.mkv")
        );
        assert_eq!(
            resolve_output_path(r"C:\downloads\", "Movie.2025.1080p.mkv").as_deref(),
            Some(r"C:\downloads\Movie.2025.1080p.mkv")
        );
        assert_eq!(resolve_output_path("/downloads", ""), None);
        assert_eq!(resolve_output_path("/downloads", "   "), None);
        assert_eq!(resolve_output_path("/downloads", "."), None);
        assert_eq!(resolve_output_path("/downloads", ".."), None);
        assert_eq!(resolve_output_path("/downloads", "../escape"), None);
        assert_eq!(resolve_output_path("/downloads", "sub/file.mkv"), None);
        assert_eq!(resolve_output_path("/downloads", r"sub\file.mkv"), None);
        assert_eq!(resolve_output_path("/downloads", "bad\0name"), None);
        assert_eq!(resolve_output_path("", "Movie.mkv"), None);
    }
}
