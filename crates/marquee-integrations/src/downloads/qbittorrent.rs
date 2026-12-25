//! qBittorrent WebUI API v2 (`/api/v2/*`) download client adapter.
//!
//! Owns qBittorrent auth handshakes, torrent submission, queue polling, file listing, tracker
//! error inspection, and post-import relocation (`setLocation`). Does *not* own payload prefetch
//! (`downloads::payload`) or CDH state transitions (`marquee-core`).
//! Quirks: caches `SID` session cookies per `(url, user, secret_digest)` in `HttpClientFactory`
//! with automatic 403 re-login retry; supports BitTorrent v1/v2 infohashes and category/tag mapping.

use std::collections::HashSet;

use anyhow::{Context, Result, bail};
use reqwest::StatusCode;
use reqwest::header::{COOKIE, SET_COOKIE};
use serde::Deserialize;

use marquee_domain::{DownloadClientType, DownloadProtocol, QbitContentLayout};

use crate::downloads::{
    AddDownloadRequest, ClientConnection, ClientTestResult, QueueItem, TorrentFileEntry,
    extract_magnet_infohash, extract_torrent_infohash, is_fatal_tracker_error,
    normalize_client_tags,
};
use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, SMALL_MAX_RESPONSE_BYTES, cache_secret_digest,
    read_limited_json, read_limited_text, redact_url_secrets,
};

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

#[derive(Clone)]
enum QbitAuth {
    None,
    Cookie(String),
    Bearer(String),
}

fn clean_base(conn: &ClientConnection) -> &str {
    conn.base_url.trim().trim_end_matches('/')
}

fn session_cache_key(conn: &ClientConnection) -> String {
    let base = clean_base(conn);
    let user = conn.username.as_deref().unwrap_or("").trim();
    let digest = cache_secret_digest(conn.secret.as_deref().unwrap_or(""));
    format!("qbit:{base}:{user}:{digest}")
}

fn apply_auth(req: reqwest::RequestBuilder, auth: &QbitAuth) -> reqwest::RequestBuilder {
    match auth {
        QbitAuth::None => req,
        QbitAuth::Cookie(c) => req.header(COOKIE, c),
        QbitAuth::Bearer(key) => req.bearer_auth(key),
    }
}

async fn authenticate(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    force_refresh: bool,
) -> Result<QbitAuth> {
    let username = conn.username.as_deref().unwrap_or("").trim();
    let secret = conn.secret.as_deref().unwrap_or("");
    if username.is_empty() && secret.trim().is_empty() {
        return Ok(QbitAuth::None);
    }
    if username.is_empty() {
        return Ok(QbitAuth::Bearer(secret.trim().to_string()));
    }

    let cache_key = session_cache_key(conn);
    if !force_refresh && let Some(cached) = factory.cached_session_get(&cache_key).await {
        return Ok(QbitAuth::Cookie(cached));
    }

    let url = format!("{}/api/v2/auth/login", clean_base(conn));
    let res = http
        .post(&url)
        .form(&[("username", username), ("password", secret)])
        .send()
        .await
        .map_err(|e| e.without_url())
        .with_context(|| {
            format!(
                "qBittorrent login request failed at {}",
                redact_url_secrets(&url)
            )
        })?;

    if !res.status().is_success() {
        bail!("qBittorrent login returned HTTP {}", res.status());
    }

    let cookie = res
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .filter_map(|s| s.split(';').next())
        .map(str::trim)
        .find(|pair| pair.starts_with("SID="))
        .map(str::to_string);

    let body = read_limited_text(res, SMALL_MAX_RESPONSE_BYTES)
        .await
        .unwrap_or_default();
    let body_trimmed = body.trim();
    if body_trimmed.eq_ignore_ascii_case("Fails.") {
        bail!("qBittorrent rejected credentials");
    }
    if cookie.is_none() && !body_trimmed.eq_ignore_ascii_case("Ok.") {
        bail!("qBittorrent login returned unexpected response without SID cookie");
    }

    Ok(match cookie {
        Some(c) => {
            factory.cached_session_put(cache_key, c.clone()).await;
            QbitAuth::Cookie(c)
        }
        None => QbitAuth::None,
    })
}

async fn send_authed<F>(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    mut build_req: F,
) -> Result<(reqwest::Response, QbitAuth)>
where
    F: FnMut(&QbitAuth) -> reqwest::RequestBuilder,
{
    let auth = authenticate(http, factory, conn, false).await?;
    let res = build_req(&auth)
        .send()
        .await
        .map_err(|e| e.without_url())?;
    if matches!(res.status(), StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
        && let QbitAuth::Cookie(ref failed_cookie) = auth
    {
        let cache_key = session_cache_key(conn);
        let evicted = factory
            .cached_session_invalidate_if_matches(&cache_key, failed_cookie)
            .await;
        let fresh = authenticate(http, factory, conn, evicted).await?;
        let fresh = match fresh {
            QbitAuth::Cookie(ref c) if c == failed_cookie => {
                authenticate(http, factory, conn, true).await?
            }
            other => other,
        };
        let retry_res = build_req(&fresh)
            .send()
            .await
            .map_err(|e| e.without_url())?;
        return Ok((retry_res, fresh));
    }
    Ok((res, auth))
}

pub async fn test(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
) -> Result<ClientTestResult> {
    let url = format!("{}/api/v2/app/version", clean_base(conn));
    let (res, auth) = send_authed(http, factory, conn, |a| apply_auth(http.get(&url), a))
        .await
        .context("qBittorrent version probe failed")?;
    if !res.status().is_success() {
        bail!("qBittorrent version endpoint returned HTTP {}", res.status());
    }
    let version = read_limited_text(res, SMALL_MAX_RESPONSE_BYTES)
        .await
        .unwrap_or_default()
        .trim()
        .to_string();
    let mode_suffix = if matches!(auth, QbitAuth::Bearer(_)) {
        " (API key)"
    } else {
        ""
    };
    Ok(ClientTestResult {
        ok: true,
        client_type: DownloadClientType::Qbittorrent,
        version: Some(version.clone()),
        message: format!("Connected to qBittorrent {version}{mode_suffix}"),
    })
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
    let url = format!("{}/api/v2/torrents/add", clean_base(conn));
    let mut merged_tags = add.tags.clone();
    merged_tags.extend(add.options.qbit_tags.iter().cloned());
    let clean_tags = normalize_client_tags(&merged_tags);
    let content_layout_val = add.options.qbit_content_layout.map(|layout| match layout {
        QbitContentLayout::Original => "Original",
        QbitContentLayout::Subfolder => "Subfolder",
        QbitContentLayout::NoSubfolder => "NoSubfolder",
    });

    let (res, _) = send_authed(http, factory, conn, |auth| {
        let mut form = reqwest::multipart::Form::new();
        if let Some(bytes) = &add.torrent_bytes {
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
            let part = reqwest::multipart::Part::bytes(bytes.clone())
                .file_name(filename)
                .mime_str("application/x-bittorrent")
                .expect("static MIME type is valid");
            form = form.part("torrents", part);
        } else {
            form = form.text(
                "urls",
                valid_url.unwrap_or(add.download_url.trim()).to_string(),
            );
        }

        if !add.category.trim().is_empty() {
            form = form.text("category", add.category.clone());
        }
        if !clean_tags.is_empty() {
            form = form.text("tags", clean_tags.join(","));
        }
        if add.paused {
            form = form.text("paused", "true").text("stopped", "true");
        }
        if add.options.qbit_sequential_download {
            form = form.text("sequentialDownload", "true");
        }
        if add.options.qbit_first_last_piece_prio {
            form = form.text("firstLastPiecePrio", "true");
        }
        if let Some(layout) = content_layout_val {
            form = form.text("contentLayout", layout);
        }
        if let Some(ratio) = add.seed_ratio_limit.filter(|r| r.is_finite() && *r >= 0.0) {
            form = form.text("ratioLimit", format!("{ratio:.2}"));
        }
        if let Some(mins) = add.seed_time_limit_mins.filter(|m| *m >= 0) {
            form = form.text("seedingTimeLimit", mins.to_string());
        }
        apply_auth(http.post(&url).multipart(form), auth)
    })
    .await
    .context("qBittorrent add torrent failed")?;

    let mode = if add.torrent_bytes.is_some() {
        "torrent_file"
    } else {
        "url"
    };
    if !res.status().is_success() {
        bail!("qBittorrent add returned HTTP {}", res.status());
    }
    let body = read_limited_text(res, SMALL_MAX_RESPONSE_BYTES)
        .await
        .unwrap_or_default();
    if body.trim().eq_ignore_ascii_case("Fails.") {
        bail!("qBittorrent rejected torrent ({mode})");
    }
    tracing::info!(
        title = %add.title,
        category = %add.category,
        mode,
        response = %body.trim(),
        "handed torrent to qBittorrent"
    );

    let external_id = add
        .torrent_bytes
        .as_deref()
        .and_then(extract_torrent_infohash)
        .or_else(|| extract_magnet_infohash(&add.download_url));

    if add.options.qbit_force_start
        && !add.paused
        && let Some(ref hash) = external_id
        && let Err(err) = set_force_start(http, factory, conn, hash, true).await
    {
        tracing::warn!(
            hash = %hash,
            error = %err,
            "qBittorrent setForceStart failed after torrent add"
        );
    }

    Ok(external_id)
}

async fn set_force_start(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    external_id: &str,
    enabled: bool,
) -> Result<()> {
    let hash = validate_qbit_hash(external_id)?;
    let url = format!("{}/api/v2/torrents/setForceStart", clean_base(conn));
    let val = if enabled { "true" } else { "false" };
    let (res, _) = send_authed(http, factory, conn, |a| {
        apply_auth(http.post(&url).form(&[("hashes", hash), ("value", val)]), a)
    })
    .await
    .context("qBittorrent setForceStart failed")?;
    if !res.status().is_success() {
        bail!("qBittorrent setForceStart returned HTTP {}", res.status());
    }
    Ok(())
}

/// Move a torrent to `category` via `/api/v2/torrents/setCategory` (e.g. post-import category).
/// If qBittorrent returns `409 Conflict` because the category does not exist yet, creates it via
/// `/api/v2/torrents/createCategory` and retries `setCategory` once.
pub async fn set_category(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    external_id: &str,
    category: &str,
) -> Result<()> {
    let hash = validate_qbit_hash(external_id)?;
    let category = category.trim();
    if category.is_empty() || category.len() > 128 || category.chars().any(char::is_control) {
        bail!("invalid qBittorrent category");
    }
    let url = format!("{}/api/v2/torrents/setCategory", clean_base(conn));
    let (res, _) = send_authed(http, factory, conn, |a| {
        apply_auth(
            http.post(&url)
                .form(&[("hashes", hash), ("category", category)]),
            a,
        )
    })
    .await
    .context("qBittorrent setCategory failed")?;
    if res.status() == reqwest::StatusCode::CONFLICT {
        let create_url = format!("{}/api/v2/torrents/createCategory", clean_base(conn));
        let (create_res, _) = send_authed(http, factory, conn, |a| {
            apply_auth(
                http.post(&create_url).form(&[("category", category)]),
                a,
            )
        })
        .await
        .context("qBittorrent createCategory failed")?;
        if !create_res.status().is_success()
            && create_res.status() != reqwest::StatusCode::CONFLICT
        {
            bail!(
                "qBittorrent createCategory returned HTTP {}",
                create_res.status()
            );
        }
        let (retry_res, _) = send_authed(http, factory, conn, |a| {
            apply_auth(
                http.post(&url)
                    .form(&[("hashes", hash), ("category", category)]),
                a,
            )
        })
        .await
        .context("qBittorrent setCategory retry failed")?;
        if !retry_res.status().is_success() {
            bail!(
                "qBittorrent setCategory returned HTTP {}",
                retry_res.status()
            );
        }
        return Ok(());
    }
    if !res.status().is_success() {
        bail!("qBittorrent setCategory returned HTTP {}", res.status());
    }
    Ok(())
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
    client_id: &str,
    client_name: &str,
) -> Result<Vec<QueueItem>> {
    fetch_queue_paginated(
        http,
        factory,
        conn,
        client_id,
        client_name,
        QBIT_QUEUE_PAGE_SIZE,
    )
    .await
}

async fn fetch_queue_paginated(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    client_id: &str,
    client_name: &str,
    page_size: usize,
) -> Result<Vec<QueueItem>> {
    let page_size = page_size.max(1);
    let url = format!("{}/api/v2/torrents/info", clean_base(conn));
    let mut items = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();

    for page in 0..QBIT_QUEUE_MAX_PAGES {
        let offset = page * page_size;
        let limit_str = page_size.to_string();
        let offset_str = offset.to_string();
        let (res, _) = send_authed(http, factory, conn, |a| {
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
        .context("qBittorrent queue fetch failed")?;
        if !res.status().is_success() {
            bail!("qBittorrent torrents/info returned HTTP {}", res.status());
        }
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
            let is_stalled = t.state == "stalledDL";
            let status = map_state(&t.state, t.progress);
            let output_path = resolve_output_path(&t.content_path, &t.save_path, &t.name);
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
                progress_pct: (t.progress * 100.0).clamp(0.0, 100.0),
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
                error_message,
            });
        }

        // Stop if this page was partial or if the server ignored `offset` and repeated entries.
        if fetched_len < page_size || added_on_page == 0 {
            break;
        }
    }

    Ok(items)
}

fn validate_qbit_hash(external_id: &str) -> Result<&str> {
    let trimmed = external_id.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("all")
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        bail!("Invalid qBittorrent torrent hash; 'all' and multi-hash delimiters are not allowed")
    }
    // qBittorrent WebAPI expects the 40-char truncated torrent ID for BitTorrent v2-only
    // 64-char SHA-256 infohashes.
    if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(&trimmed[..40]);
    }
    Ok(trimmed)
}

pub async fn remove_download(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    external_id: &str,
    delete_files: bool,
) -> Result<()> {
    let hash = validate_qbit_hash(external_id)?;
    let url = format!("{}/api/v2/torrents/delete", clean_base(conn));
    let del = if delete_files { "true" } else { "false" };
    let (res, _) = send_authed(http, factory, conn, |a| {
        apply_auth(
            http.post(&url)
                .form(&[("hashes", hash), ("deleteFiles", del)]),
            a,
        )
    })
    .await
    .context("qBittorrent delete failed")?;
    if !res.status().is_success() {
        bail!("qBittorrent delete returned HTTP {}", res.status());
    }
    Ok(())
}

pub async fn fetch_torrent_files(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    external_id: &str,
) -> Result<Vec<TorrentFileEntry>> {
    let hash = validate_qbit_hash(external_id)?;
    let url = format!("{}/api/v2/torrents/files", clean_base(conn));
    let (res, _) = send_authed(http, factory, conn, |a| {
        apply_auth(http.get(&url).query(&[("hash", hash)]), a)
    })
    .await
    .context("qBittorrent torrents/files request failed")?;
    if !res.status().is_success() {
        bail!("qBittorrent torrents/files returned HTTP {}", res.status());
    }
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
    external_id: &str,
) -> Result<Option<String>> {
    let hash = validate_qbit_hash(external_id)?;
    let url = format!("{}/api/v2/torrents/trackers", clean_base(conn));
    let (res, _) = send_authed(http, factory, conn, |a| {
        apply_auth(http.get(&url).query(&[("hash", hash)]), a)
    })
    .await
    .context("qBittorrent torrents/trackers request failed")?;
    if !res.status().is_success() {
        bail!(
            "qBittorrent torrents/trackers returned HTTP {}",
            res.status()
        );
    }
    let trackers: Vec<QbitTracker> = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
        .await
        .context("Invalid qBittorrent trackers JSON")?;
    // Ignore pseudo-trackers (`** [DHT] **`, `** [PeX] **`, `** [LSD] **`).
    let real_trackers: Vec<&QbitTracker> = trackers
        .iter()
        .filter(|t| {
            let u = t.url.trim();
            !u.is_empty() && !u.starts_with("**")
        })
        .collect();
    // If any real tracker is actively working (status == 2), do not fail the torrent.
    if real_trackers.is_empty() || real_trackers.iter().any(|t| t.status == 2) {
        return Ok(None);
    }
    for t in real_trackers {
        if is_fatal_tracker_error(&t.msg) {
            return Ok(Some(t.msg.trim().to_string()));
        }
    }
    Ok(None)
}

pub async fn relocate_download(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    external_id: &str,
    destination_path: &str,
) -> Result<()> {
    let hash = validate_qbit_hash(external_id)?;
    let base = clean_base(conn);

    // Disable Auto Torrent Management (Auto-TMM) for this torrent first. When Auto-TMM is
    // enabled in qBittorrent (global default or category rule), `setLocation` is silently
    // ignored or rejected.
    let auto_tmm_url = format!("{base}/api/v2/torrents/setAutoManagement");
    let (tmm_res, _) = send_authed(http, factory, conn, |a| {
        apply_auth(
            http.post(&auto_tmm_url)
                .form(&[("hashes", hash), ("enable", "false")]),
            a,
        )
    })
    .await
    .context("qBittorrent setAutoManagement failed")?;
    if !tmm_res.status().is_success() {
        if tmm_res.status() == StatusCode::NOT_FOUND {
            tracing::debug!(
                hash,
                "qBittorrent setAutoManagement returned 404; proceeding directly to setLocation"
            );
        } else {
            bail!(
                "qBittorrent setAutoManagement returned HTTP {}",
                tmm_res.status()
            );
        }
    }

    let url = format!("{base}/api/v2/torrents/setLocation");
    let (res, _) = send_authed(http, factory, conn, |a| {
        apply_auth(
            http.post(&url)
                .form(&[("hashes", hash), ("location", destination_path)]),
            a,
        )
    })
    .await
    .context("qBittorrent setLocation failed")?;
    if !res.status().is_success() {
        bail!("qBittorrent setLocation returned HTTP {}", res.status());
    }
    Ok(())
}

#[derive(Deserialize)]
struct QbitShareLimitsSnapshot {
    #[serde(default)]
    ratio_limit: Option<f64>,
    #[serde(default)]
    seeding_time_limit: Option<i64>,
    #[serde(default)]
    inactive_seeding_time_limit: Option<i64>,
}

async fn fetch_existing_share_limits(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    hash: &str,
) -> Option<QbitShareLimitsSnapshot> {
    let url = format!("{}/api/v2/torrents/info", clean_base(conn));
    let (res, _) = send_authed(http, factory, conn, |a| {
        apply_auth(http.get(&url).query(&[("hashes", hash)]), a)
    })
    .await
    .ok()?;
    if !res.status().is_success() {
        return None;
    }
    let rows: Vec<QbitShareLimitsSnapshot> =
        read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .ok()?;
    rows.into_iter().next()
}

pub async fn set_seed_limits(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    external_id: &str,
    ratio: Option<f64>,
    mins: Option<i32>,
) -> Result<()> {
    let hash = validate_qbit_hash(external_id)?;
    let url = format!("{}/api/v2/torrents/setShareLimits", clean_base(conn));
    let ratio_opt = ratio.filter(|r| r.is_finite() && *r >= 0.0);
    let mins_opt = mins.filter(|m| *m >= 0);
    if ratio_opt.is_none() && mins_opt.is_none() {
        return Ok(());
    }
    // qBittorrent's `setShareLimits` overwrites all three share-limit axes on every call.
    // Query the current torrent properties first so setting only ratio (or only seeding time)
    // preserves any existing per-torrent override on the other axes instead of resetting to `-2`.
    let existing = fetch_existing_share_limits(http, factory, conn, hash).await;
    let ratio_str = ratio_opt
        .map(|r| format!("{r:.2}"))
        .or_else(|| {
            existing
                .as_ref()
                .and_then(|e| e.ratio_limit)
                .filter(|r| r.is_finite())
                .map(|r| {
                    if r < 0.0 {
                        format!("{}", r as i64)
                    } else {
                        format!("{r:.2}")
                    }
                })
        })
        .unwrap_or_else(|| "-2".to_string());
    let mins_str = mins_opt
        .map(|m| m.to_string())
        .or_else(|| {
            existing
                .as_ref()
                .and_then(|e| e.seeding_time_limit)
                .map(|m| m.to_string())
        })
        .unwrap_or_else(|| "-2".to_string());
    let inactive_str = existing
        .as_ref()
        .and_then(|e| e.inactive_seeding_time_limit)
        .map(|m| m.to_string())
        .unwrap_or_else(|| "-2".to_string());
    let (res, _) = send_authed(http, factory, conn, |a| {
        apply_auth(
            http.post(&url).form(&[
                ("hashes", hash),
                ("ratioLimit", ratio_str.as_str()),
                ("seedingTimeLimit", mins_str.as_str()),
                ("inactiveSeedingTimeLimit", inactive_str.as_str()),
            ]),
            a,
        )
    })
    .await
    .context("qBittorrent setShareLimits failed")?;
    if !res.status().is_success() {
        bail!("qBittorrent setShareLimits returned HTTP {}", res.status());
    }
    Ok(())
}

fn resolve_output_path(content_path: &str, save_path: &str, name: &str) -> Option<String> {
    let primary = content_path.trim();
    if !primary.is_empty() {
        return Some(primary.to_string());
    }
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

fn map_state(state: &str, progress: f64) -> &'static str {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_output_path_prefers_content_path_and_joins_safe_name() {
        assert_eq!(
            resolve_output_path("/downloads/Movie (2025)", "/downloads", "Other").as_deref(),
            Some("/downloads/Movie (2025)")
        );
        assert_eq!(
            resolve_output_path("", "/downloads/", "Movie.2025.1080p.mkv").as_deref(),
            Some("/downloads/Movie.2025.1080p.mkv")
        );
        assert_eq!(
            resolve_output_path("  ", r"C:\downloads\", "Movie.2025.1080p.mkv").as_deref(),
            Some(r"C:\downloads\Movie.2025.1080p.mkv")
        );
        // Legitimate ellipsis in release titles is allowed.
        assert_eq!(
            resolve_output_path("", "/downloads", "Once.Upon.a.Time...2019.mkv").as_deref(),
            Some("/downloads/Once.Upon.a.Time...2019.mkv")
        );
    }

    #[test]
    fn resolve_output_path_never_falls_back_to_bare_save_path_on_empty_or_unsafe_name() {
        assert_eq!(resolve_output_path("", "/downloads", ""), None);
        assert_eq!(resolve_output_path("", "/downloads", "   "), None);
        assert_eq!(resolve_output_path("", "/downloads", "."), None);
        assert_eq!(resolve_output_path("", "/downloads", ".."), None);
        assert_eq!(resolve_output_path("", "/downloads", "../escape"), None);
        assert_eq!(resolve_output_path("", "/downloads", "sub/file.mkv"), None);
        assert_eq!(resolve_output_path("", "/downloads", r"sub\file.mkv"), None);
        assert_eq!(resolve_output_path("", "/downloads", "bad\0name.mkv"), None);
        assert_eq!(resolve_output_path("", "", "Movie.mkv"), None);
    }

    #[tokio::test]
    async fn fetch_queue_uses_swarm_num_complete_for_seeder_count() {
        use serde_json::json;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let srv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {
                    "hash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "name": "Queued.Healthy.Swarm.2025",
                    "category": "movies",
                    "tags": "4k",
                    "state": "queuedDL",
                    "size": 1000,
                    "amount_left": 1000,
                    "progress": 0.0,
                    "dlspeed": 0,
                    "eta": 8640000,
                    "num_seeds": 0,
                    "num_complete": 42,
                    "content_path": "/downloads/Queued.Healthy.Swarm.2025",
                    "save_path": "/downloads"
                },
                {
                    "hash": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                    "name": "Unknown.Swarm.Connected.2025",
                    "category": "movies",
                    "tags": "",
                    "state": "downloading",
                    "size": 1000,
                    "amount_left": 500,
                    "progress": 0.5,
                    "dlspeed": 1024,
                    "eta": 10,
                    "num_seeds": 3,
                    "num_complete": -1,
                    "content_path": "/downloads/Unknown.Swarm.Connected.2025",
                    "save_path": "/downloads"
                }
            ])))
            .mount(&srv)
            .await;

        let conn = ClientConnection {
            client_type: DownloadClientType::Qbittorrent,
            base_url: srv.uri(),
            username: None,
            secret: None,
            ignore_tls_errors: false,
            completed_path: None,
        };
        let factory = HttpClientFactory::new_default();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();

        let items = fetch_queue(&http, &factory, &conn, "1", "qBit")
            .await
            .unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].status, "queued");
        assert_eq!(items[0].seeder_count, Some(42));
        assert_eq!(items[1].seeder_count, Some(3));
    }

    #[tokio::test]
    async fn fetch_queue_supports_v2_infohash_matching_and_pagination() {
        use serde_json::json;
        use wiremock::matchers::{body_string_contains, method, path, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let v2_full = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let v2_trunc = &v2_full[..40];

        let srv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .and(query_param("limit", "2"))
            .and(query_param("offset", "0"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {
                    "hash": v2_trunc,
                    "infohash_v1": "",
                    "infohash_v2": v2_full.to_ascii_uppercase(),
                    "name": "V2.Only.Release.2025",
                    "state": "uploading",
                    "size": 2000,
                    "amount_left": 0,
                    "progress": 1.0,
                    "content_path": "/downloads/V2.Only.Release.2025"
                },
                {
                    "hash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "infohash_v1": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "infohash_v2": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                    "name": "Hybrid.Release.2025",
                    "state": "uploading",
                    "size": 3000,
                    "amount_left": 0,
                    "progress": 1.0,
                    "content_path": "/downloads/Hybrid.Release.2025"
                }
            ])))
            .expect(1)
            .mount(&srv)
            .await;

        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .and(query_param("limit", "2"))
            .and(query_param("offset", "2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {
                    "hash": "cccccccccccccccccccccccccccccccccccccccc",
                    "name": "Page2.Release.2025",
                    "state": "downloading",
                    "size": 1000,
                    "amount_left": 500,
                    "progress": 0.5,
                    "content_path": "/downloads/Page2.Release.2025"
                }
            ])))
            .expect(1)
            .mount(&srv)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/delete"))
            .and(body_string_contains(format!("hashes={v2_trunc}")))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&srv)
            .await;

        let conn = ClientConnection {
            client_type: DownloadClientType::Qbittorrent,
            base_url: srv.uri(),
            username: None,
            secret: None,
            ignore_tls_errors: false,
            completed_path: None,
        };
        let factory = HttpClientFactory::new_default();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();

        let items = fetch_queue_paginated(&http, &factory, &conn, "1", "qBit", 2)
            .await
            .unwrap();
        assert_eq!(items.len(), 3);
        // v2-only torrent exposes full 64-char lowercase infohash_v2
        assert_eq!(items[0].external_id, v2_full);
        // Hybrid torrent keeps its 40-char v1 hash
        assert_eq!(
            items[1].external_id,
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        );
        assert_eq!(items[2].title, "Page2.Release.2025");

        // Deleting with the 64-char v2 hash truncates to qBittorrent's 40-char torrent ID.
        remove_download(&http, &factory, &conn, v2_full, true)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn relocate_download_disables_auto_tmm_before_set_location() {
        use std::sync::{Arc, Mutex};
        use wiremock::matchers::{body_string_contains, method, path};
        use wiremock::{Mock, MockServer, Request, ResponseTemplate};

        let srv = MockServer::start().await;
        let call_order: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
        let order_tmm = Arc::clone(&call_order);
        let order_loc = Arc::clone(&call_order);

        let hash = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/setAutoManagement"))
            .and(body_string_contains(format!("hashes={hash}")))
            .and(body_string_contains("enable=false"))
            .respond_with(move |_req: &Request| {
                order_tmm.lock().unwrap().push("setAutoManagement");
                ResponseTemplate::new(200)
            })
            .expect(1)
            .mount(&srv)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/setLocation"))
            .and(body_string_contains(format!("hashes={hash}")))
            .and(body_string_contains("location=%2Fdata%2Fseeding%2Fmovies"))
            .respond_with(move |_req: &Request| {
                order_loc.lock().unwrap().push("setLocation");
                ResponseTemplate::new(200)
            })
            .expect(1)
            .mount(&srv)
            .await;

        let conn = ClientConnection {
            client_type: DownloadClientType::Qbittorrent,
            base_url: srv.uri(),
            username: None,
            secret: None,
            ignore_tls_errors: false,
            completed_path: None,
        };
        let factory = HttpClientFactory::new_default();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();

        relocate_download(&http, &factory, &conn, hash, "/data/seeding/movies")
            .await
            .unwrap();
        assert_eq!(
            *call_order.lock().unwrap(),
            vec!["setAutoManagement", "setLocation"]
        );
    }

    #[tokio::test]
    async fn fetch_fatal_tracker_error_detects_unregistered_only_when_no_tracker_works() {
        use serde_json::json;
        use wiremock::matchers::{method, path, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let srv = MockServer::start().await;
        let dead_hash = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let healthy_hash = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/trackers"))
            .and(query_param("hash", dead_hash))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                { "url": "** [DHT] **", "status": 2, "msg": "" },
                { "url": "https://tracker.example/announce", "status": 4, "msg": "Unregistered torrent" }
            ])))
            .expect(1)
            .mount(&srv)
            .await;

        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/trackers"))
            .and(query_param("hash", healthy_hash))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                { "url": "https://dead.example/announce", "status": 4, "msg": "Unregistered torrent" },
                { "url": "https://good.example/announce", "status": 2, "msg": "" }
            ])))
            .expect(1)
            .mount(&srv)
            .await;

        let conn = ClientConnection {
            client_type: DownloadClientType::Qbittorrent,
            base_url: srv.uri(),
            username: None,
            secret: None,
            ignore_tls_errors: false,
            completed_path: None,
        };
        let factory = HttpClientFactory::new_default();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();

        assert_eq!(
            fetch_fatal_tracker_error(&http, &factory, &conn, dead_hash)
                .await
                .unwrap()
                .as_deref(),
            Some("Unregistered torrent")
        );
        assert_eq!(
            fetch_fatal_tracker_error(&http, &factory, &conn, healthy_hash)
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn set_seed_limits_preserves_unset_axis_from_existing_torrent_properties() {
        use serde_json::json;
        use wiremock::matchers::{body_string_contains, method, path, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let srv = MockServer::start().await;
        let hash = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .and(query_param("hashes", hash))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {
                    "hash": hash,
                    "ratio_limit": 2.5,
                    "seeding_time_limit": 1440,
                    "inactive_seeding_time_limit": 720
                }
            ])))
            .expect(1)
            .mount(&srv)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/setShareLimits"))
            .and(body_string_contains(format!("hashes={hash}")))
            .and(body_string_contains("ratioLimit=3.00"))
            .and(body_string_contains("seedingTimeLimit=1440"))
            .and(body_string_contains("inactiveSeedingTimeLimit=720"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&srv)
            .await;

        let conn = ClientConnection {
            client_type: DownloadClientType::Qbittorrent,
            base_url: srv.uri(),
            username: None,
            secret: None,
            ignore_tls_errors: false,
            completed_path: None,
        };
        let factory = HttpClientFactory::new_default();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();

        set_seed_limits(&http, &factory, &conn, hash, Some(3.0), None)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn add_download_sends_qbit_options_force_start_and_set_category() {
        use marquee_domain::DownloadClientOptions;
        use wiremock::matchers::{body_string_contains, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let srv = MockServer::start().await;
        let hash = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/add"))
            .and(body_string_contains("sequentialDownload"))
            .and(body_string_contains("firstLastPiecePrio"))
            .and(body_string_contains("contentLayout"))
            .and(body_string_contains("NoSubfolder"))
            .and(body_string_contains("extra-tag"))
            .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
            .expect(1)
            .mount(&srv)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/setForceStart"))
            .and(body_string_contains(format!("hashes={hash}")))
            .and(body_string_contains("value=true"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&srv)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/setCategory"))
            .and(body_string_contains(format!("hashes={hash}")))
            .and(body_string_contains("category=seeded"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&srv)
            .await;

        let conn = ClientConnection {
            client_type: DownloadClientType::Qbittorrent,
            base_url: srv.uri(),
            username: None,
            secret: None,
            ignore_tls_errors: false,
            completed_path: None,
        };
        let factory = HttpClientFactory::new_default();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();

        let add_req = AddDownloadRequest {
            download_url: format!("magnet:?xt=urn:btih:{hash}&dn=Test"),
            title: "Test".to_string(),
            category: "movies".to_string(),
            tags: vec!["marquee".to_string()],
            options: DownloadClientOptions {
                qbit_sequential_download: true,
                qbit_first_last_piece_prio: true,
                qbit_force_start: true,
                qbit_content_layout: Some(QbitContentLayout::NoSubfolder),
                qbit_tags: vec!["extra-tag".to_string()],
                ..Default::default()
            },
            ..Default::default()
        };
        let out = add_download(&http, &factory, &conn, &add_req).await.unwrap();
        assert_eq!(out.as_deref(), Some(hash));

        set_category(&http, &factory, &conn, hash, "seeded")
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn set_category_auto_creates_on_409_and_rejects_invalid_names() {
        use wiremock::matchers::{body_string_contains, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let srv = MockServer::start().await;
        let hash = "cccccccccccccccccccccccccccccccccccccccc";

        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/setCategory"))
            .and(body_string_contains(format!("hashes={hash}")))
            .and(body_string_contains("category=seeded"))
            .respond_with(ResponseTemplate::new(409))
            .up_to_n_times(1)
            .expect(1)
            .mount(&srv)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/createCategory"))
            .and(body_string_contains("category=seeded"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&srv)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/setCategory"))
            .and(body_string_contains(format!("hashes={hash}")))
            .and(body_string_contains("category=seeded"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&srv)
            .await;

        let conn = ClientConnection {
            client_type: DownloadClientType::Qbittorrent,
            base_url: srv.uri(),
            username: None,
            secret: None,
            ignore_tls_errors: false,
            completed_path: None,
        };
        let factory = HttpClientFactory::new_default();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();

        set_category(&http, &factory, &conn, hash, "  seeded  ")
            .await
            .unwrap();

        assert!(set_category(&http, &factory, &conn, hash, "   ").await.is_err());
        assert!(
            set_category(&http, &factory, &conn, hash, "bad\ncat")
                .await
                .is_err()
        );
        let too_long = "a".repeat(129);
        assert!(
            set_category(&http, &factory, &conn, hash, &too_long)
                .await
                .is_err()
        );
    }
}
