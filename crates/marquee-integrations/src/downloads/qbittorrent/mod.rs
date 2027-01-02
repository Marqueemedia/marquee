//! qBittorrent WebUI API v2 (`/api/v2/*`) download client adapter.
//!
//! Owns torrent submission, queue polling, file listing, tracker error inspection, category
//! updates, share-limit updates, and `setLocation` relocation. Does *not* own cookie auth or
//! single-flight login locks (`qbittorrent::auth`), payload prefetch (`downloads::payload`), or
//! CDH orchestration (`marquee-core`).
//! Invariants: never retries non-idempotent mutations; aborts `set_seed_limits` if querying
//! existing limits fails so unset axes are never clobbered with `-2`; guards HTML 200 responses.

mod auth;
mod queue;

pub use self::queue::{fetch_fatal_tracker_error, fetch_queue, fetch_torrent_files};
#[cfg(test)]
use self::queue::{fetch_queue_paginated, resolve_output_path};

#[cfg(test)]
mod tests;

use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::StatusCode;
use serde::Deserialize;
use tokio_util::bytes::Bytes;

use marquee_domain::{DownloadClientType, QbitContentLayout};

use self::auth::{
    QbitAuth, apply_auth, clean_base, send_authed, send_authed_preserve_business_403,
    send_authed_read, validate_qbit_hash,
};
use crate::downloads::{
    AddDownloadRequest, ClientConnection, ClientTestResult, extract_magnet_infohash,
    extract_torrent_infohash, normalize_client_tags, sanitize_torrent_filename,
};
use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, SMALL_MAX_RESPONSE_BYTES, read_limited_json,
    read_limited_text, redact_secrets_in_text,
};
use crate::resilience::HttpResilience;

fn validate_qbit_category(raw: &str) -> Result<Option<String>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > 128 || trimmed.chars().any(char::is_control) {
        bail!("invalid qBittorrent category");
    }
    Ok(Some(trimmed.to_string()))
}

fn truncate_redacted(raw: &str, max_chars: usize) -> String {
    let redacted = redact_secrets_in_text(raw.trim());
    redacted.chars().take(max_chars).collect()
}

pub async fn test(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    resilience: &HttpResilience,
) -> Result<ClientTestResult> {
    let url = format!("{}/api/v2/app/version", clean_base(conn));
    let cb_key = format!("qbittorrent:{}", clean_base(conn));
    resilience.check_circuit(&cb_key).await?;
    let (res, auth) =
        match send_authed_read(http, factory, conn, |a| apply_auth(http.get(&url), a)).await {
        Ok(ok) => ok,
        Err(err) => {
            resilience.record_circuit_failure(&cb_key).await;
            return Err(err).context("qBittorrent version probe failed");
        }
    };
    if !res.status().is_success() {
        if res.status().is_server_error() || res.status() == StatusCode::TOO_MANY_REQUESTS {
            resilience.record_circuit_failure(&cb_key).await;
        }
        bail!("qBittorrent version endpoint returned HTTP {}", res.status());
    }
    resilience.record_circuit_success(&cb_key).await;
    let version = read_limited_text(res, SMALL_MAX_RESPONSE_BYTES)
        .await
        .context("Failed to read qBittorrent version response")?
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
    let clean_category = validate_qbit_category(&add.category)?;
    let url = format!("{}/api/v2/torrents/add", clean_base(conn));
    let mut merged_tags = add.tags.clone();
    merged_tags.extend(add.options.qbit_tags.iter().cloned());
    let clean_tags = normalize_client_tags(&merged_tags);
    let content_layout_val = add.options.qbit_content_layout.map(|layout| match layout {
        QbitContentLayout::Original => "Original",
        QbitContentLayout::Subfolder => "Subfolder",
        QbitContentLayout::NoSubfolder => "NoSubfolder",
    });
    let torrent_bytes = add.torrent_bytes.as_ref().map(|b| Bytes::copy_from_slice(b));
    let filename = sanitize_torrent_filename(&add.title);

    let (res, _) = send_authed(http, factory, conn, |auth| {
        let mut form = reqwest::multipart::Form::new();
        if let Some(ref bytes) = torrent_bytes {
            let part = reqwest::multipart::Part::stream_with_length(
                reqwest::Body::from(bytes.clone()),
                bytes.len() as u64,
            )
            .file_name(filename.clone())
            .mime_str("application/x-bittorrent")
            .expect("static MIME type is valid");
            form = form.part("torrents", part);
        } else {
            form = form.text(
                "urls",
                valid_url.unwrap_or(add.download_url.trim()).to_string(),
            );
        }

        if let Some(ref cat) = clean_category {
            form = form.text("category", cat.clone());
        }
        if !clean_tags.is_empty() {
            form = form.text("tags", clean_tags.join(","));
        }
        if add.paused {
            form = form.text("paused", "true").text("stopped", "true");
        } else {
            form = form.text("paused", "false").text("stopped", "false");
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
        .context("Failed to read qBittorrent add response")?;
    let trimmed = body.trim();
    if trimmed.eq_ignore_ascii_case("Fails.") {
        bail!("qBittorrent rejected torrent ({mode})");
    }
    if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("Ok.") {
        bail!(
            "qBittorrent add returned unexpected response ({mode}): {}",
            truncate_redacted(trimmed, 256)
        );
    }
    tracing::info!(
        title = %add.title,
        category = ?clean_category,
        mode,
        response = %truncate_redacted(trimmed, 256),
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
        && let Err(err) = set_force_start_with_retry(http, factory, conn, hash, true).await
    {
        tracing::warn!(
            hash = %hash,
            error = %redact_secrets_in_text(&err.to_string()),
            "qBittorrent setForceStart failed after torrent add"
        );
    }

    Ok(external_id)
}

async fn set_force_start_with_retry(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    external_id: &str,
    enabled: bool,
) -> Result<()> {
    let hash = validate_qbit_hash(external_id)?;
    let info_url = format!("{}/api/v2/torrents/info", clean_base(conn));
    // libtorrent registers newly added torrents asynchronously; retry once if not yet visible.
    for attempt in 0..2 {
        let (check, _) = send_authed_read(http, factory, conn, |a| {
            apply_auth(http.get(&info_url).query(&[("hashes", hash.as_str())]), a)
        })
        .await?;
        if check.status().is_success() {
            let rows: Vec<serde_json::Value> =
                read_limited_json(check, SMALL_MAX_RESPONSE_BYTES)
                    .await
                    .unwrap_or_default();
            if !rows.is_empty() || attempt == 1 {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    let url = format!("{}/api/v2/torrents/setForceStart", clean_base(conn));
    let val = if enabled { "true" } else { "false" };
    let (res, _) = send_authed(http, factory, conn, |a| {
        apply_auth(
            http.post(&url)
                .form(&[("hashes", hash.as_str()), ("value", val)]),
            a,
        )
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
    let category = validate_qbit_category(category)?
        .ok_or_else(|| anyhow::anyhow!("invalid qBittorrent category"))?;
    let url = format!("{}/api/v2/torrents/setCategory", clean_base(conn));
    let (res, _) = send_authed(http, factory, conn, |a| {
        apply_auth(
            http.post(&url)
                .form(&[("hashes", hash.as_str()), ("category", category.as_str())]),
            a,
        )
    })
    .await
    .context("qBittorrent setCategory failed")?;
    if res.status() == StatusCode::CONFLICT {
        let create_url = format!("{}/api/v2/torrents/createCategory", clean_base(conn));
        let (create_res, _) = send_authed(http, factory, conn, |a| {
            apply_auth(
                http.post(&create_url)
                    .form(&[("category", category.as_str())]),
                a,
            )
        })
        .await
        .context("qBittorrent createCategory failed")?;
        if !create_res.status().is_success() && create_res.status() != StatusCode::CONFLICT {
            bail!(
                "qBittorrent createCategory returned HTTP {}",
                create_res.status()
            );
        }
        let (retry_res, _) = send_authed(http, factory, conn, |a| {
            apply_auth(
                http.post(&url)
                    .form(&[("hashes", hash.as_str()), ("category", category.as_str())]),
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
                .form(&[("hashes", hash.as_str()), ("deleteFiles", del)]),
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

pub async fn relocate_download(
    http: &reqwest::Client,
    factory: &HttpClientFactory,
    conn: &ClientConnection,
    external_id: &str,
    destination_path: &str,
) -> Result<()> {
    let hash = validate_qbit_hash(external_id)?;
    let clean_dest = destination_path.trim();
    if clean_dest.is_empty() || clean_dest.chars().any(char::is_control) {
        bail!("Destination path must be non-empty and free of control characters");
    }
    let base = clean_base(conn);

    let auto_tmm_url = format!("{base}/api/v2/torrents/setAutoManagement");
    let (tmm_res, _) = send_authed(http, factory, conn, |a| {
        apply_auth(
            http.post(&auto_tmm_url)
                .form(&[("hashes", hash.as_str()), ("enable", "false")]),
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
    let (res, _) = send_authed_preserve_business_403(http, factory, conn, |a| {
        apply_auth(
            http.post(&url)
                .form(&[("hashes", hash.as_str()), ("location", clean_dest)]),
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
) -> Result<Option<QbitShareLimitsSnapshot>> {
    let url = format!("{}/api/v2/torrents/info", clean_base(conn));
    let (res, _) = send_authed_read(http, factory, conn, |a| {
        apply_auth(http.get(&url).query(&[("hashes", hash)]), a)
    })
    .await
    .context("qBittorrent torrents/info failed while reading existing share limits")?;
    if !res.status().is_success() {
        bail!(
            "qBittorrent torrents/info returned HTTP {} while reading share limits",
            res.status()
        );
    }
    let rows: Vec<QbitShareLimitsSnapshot> = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
        .await
        .context("Invalid qBittorrent share-limits JSON")?;
    Ok(rows.into_iter().next())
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
    // Fail closed if reading current share limits errors so we never clobber unset axes with `-2`.
    let existing = fetch_existing_share_limits(http, factory, conn, &hash).await?;
    let ratio_str = ratio_opt
        .map(|r| format!("{r:.2}"))
        .or_else(|| {
            existing
                .as_ref()
                .and_then(|e| e.ratio_limit)
                .filter(|r| r.is_finite())
                .map(|r| {
                    if r <= -1.5 {
                        "-2".to_string()
                    } else if r < 0.0 {
                        "-1".to_string()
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
                ("hashes", hash.as_str()),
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
