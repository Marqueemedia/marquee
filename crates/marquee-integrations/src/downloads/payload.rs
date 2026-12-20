//! SSRF-hardened torrent and NZB payload prefetching and download URL validation.
//!
//! Owns `resolve_torrent_payload`, `resolve_torrent_payload_with_proxy`,
//! `resolve_nzb_payload_with_proxy`, `validate_download_url`, and `looks_like_nzb_xml`.
//! Does *not* own bencode infohash extraction (`downloads::infohash`) or client API calls.
//! Invariants: fails closed on cloud-metadata SSRF, disallowed schemes, control-character
//! injection, missing redirect `Location`, and redirect-hop exhaustion (`MAX_REDIRECT_HOPS = 5`);
//! bounds streaming reads to 16 MiB (torrents) and 32 MiB (NZBs).

use std::time::Duration;

use anyhow::{Result, bail};
use reqwest::header::LOCATION;
use url::Url;

use crate::http::{
    HttpClientFactory, check_proxy_target_ssrf, is_ssrf_blocked_error, redact_url_secrets,
    reject_cloud_metadata_url,
};

use super::infohash::{extract_magnet_infohash, extract_torrent_infohash};

const MAX_TORRENT_BYTES: usize = 16 * 1024 * 1024;
const MAX_NZB_BYTES: usize = 32 * 1024 * 1024;
const MAX_REDIRECT_HOPS: usize = 5;
const PREFETCH_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
pub enum ResolvedTorrentPayload {
    /// Final URL to hand to the download client (typically a `magnet:` URI or fallback HTTP URL).
    Url(String),
    /// Raw bencoded `.torrent` file bytes fetched directly by Marquee.
    TorrentBytes(Vec<u8>),
}

#[derive(Debug, Clone)]
pub enum ResolvedNzbPayload {
    /// Fallback HTTP/HTTPS URL to hand to SABnzbd/NZBGet when pre-fetch did not yield valid NZB XML.
    Url(String),
    /// Raw `.nzb` XML bytes fetched directly by Marquee.
    NzbBytes(Vec<u8>),
}

/// Returns `true` if `bytes` looks like a valid NZB XML document (starts with optional UTF-8 BOM +
/// whitespace followed by `<nzb` or `<?xml` containing `<nzb` in the leading 4 KiB).
pub fn looks_like_nzb_xml(bytes: &[u8]) -> bool {
    let trimmed = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let head_len = trimmed.len().min(4096);
    let head = match std::str::from_utf8(&trimmed[..head_len]) {
        Ok(s) => s,
        Err(e) if e.error_len().is_none() && e.valid_up_to() > 0 => {
            match std::str::from_utf8(&trimmed[..e.valid_up_to()]) {
                Ok(s) => s,
                Err(_) => return false,
            }
        }
        Err(_) => return false,
    };
    let head_trim = head.trim_start();
    if !(starts_with_ascii_ci(head_trim, b"<?xml")
        || starts_with_ascii_ci(head_trim, b"<nzb")
        || starts_with_ascii_ci(head_trim, b"<!doctype nzb"))
    {
        return false;
    }
    head_trim.to_ascii_lowercase().contains("<nzb")
}

#[inline]
pub(crate) fn starts_with_ascii_ci(s: &str, prefix: &[u8]) -> bool {
    s.as_bytes()
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

/// Validates an untrusted download URL before prefetching or forwarding to a download client:
/// rejects control characters (blocking multi-URL `\n` injection in qBittorrent), rejects
/// unsupported schemes (`file://`, local paths, etc.), enforces `allow_magnet`, and blocks
/// cloud metadata endpoints.
pub(crate) fn validate_download_url(raw: &str, allow_magnet: bool) -> Result<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("Download URL cannot be empty");
    }
    if trimmed.chars().any(char::is_control) {
        bail!("Download URL contains disallowed control characters");
    }
    if starts_with_ascii_ci(trimmed, b"magnet:") {
        if !allow_magnet {
            bail!("Magnet links are not supported by this download client");
        }
        if extract_magnet_infohash(trimmed).is_none() {
            bail!("Magnet link must contain a valid xt=urn:btih or xt=urn:btmh infohash");
        }
        return Ok(trimmed);
    }
    reject_cloud_metadata_url(trimmed)?;
    Ok(trimmed)
}

enum PrefetchOutcome {
    RedirectedMagnet(String),
    Bytes(Vec<u8>, String),
    FallbackUrl(String),
}

/// Shared SSRF-safe, redirect-bounded, size-capped HTTP payload prefetcher used by both
/// torrent and NZB payload resolution.
async fn prefetch_payload_bytes(
    http_factory: &HttpClientFactory,
    download_url: &str,
    allow_magnet: bool,
    allow_insecure_tls: bool,
    proxy_url: Option<&str>,
    max_bytes: usize,
    kind_label: &str,
) -> Result<PrefetchOutcome> {
    let trimmed = validate_download_url(download_url, allow_magnet)?;
    if allow_magnet && starts_with_ascii_ci(trimmed, b"magnet:") {
        return Ok(PrefetchOutcome::RedirectedMagnet(trimmed.to_string()));
    }

    let clean_proxy = proxy_url.map(str::trim).filter(|s| !s.is_empty());
    let client = http_factory.build_no_redirects(allow_insecure_tls, clean_proxy)?;

    let mut current_url = trimmed.to_string();
    for _ in 0..=MAX_REDIRECT_HOPS {
        validate_download_url(&current_url, false)?;
        if clean_proxy.is_some() {
            check_proxy_target_ssrf(&current_url).await?;
        }
        let mut res = match client
            .get(&current_url)
            .header(
                "User-Agent",
                format!("Marquee/{}", env!("CARGO_PKG_VERSION")),
            )
            .timeout(PREFETCH_TIMEOUT)
            .send()
            .await
        {
            Ok(r) => r,
            Err(err) => {
                if is_ssrf_blocked_error(&err) {
                    bail!(
                        "Blocked {kind_label} URL targeting restricted cloud metadata/link-local address"
                    );
                }
                let err_detail = format!("{:#}", anyhow::Error::from(err.without_url()));
                tracing::warn!(
                    url = %redact_url_secrets(&current_url),
                    error = %err_detail,
                    kind = kind_label,
                    "failed to pre-fetch payload from indexer; falling back to passing URL to client"
                );
                return Ok(PrefetchOutcome::FallbackUrl(trimmed.to_string()));
            }
        };

        if matches!(
            res.status(),
            reqwest::StatusCode::MOVED_PERMANENTLY
                | reqwest::StatusCode::FOUND
                | reqwest::StatusCode::SEE_OTHER
                | reqwest::StatusCode::TEMPORARY_REDIRECT
                | reqwest::StatusCode::PERMANENT_REDIRECT
        ) {
            let Some(loc_raw) = res.headers().get(LOCATION).and_then(|v| v.to_str().ok()) else {
                bail!("{kind_label} download redirect response omitted Location header");
            };
            let loc = loc_raw.trim();
            if loc.chars().any(char::is_control) {
                bail!("{kind_label} redirect Location contains disallowed control characters");
            }
            if allow_magnet && starts_with_ascii_ci(loc, b"magnet:") {
                validate_download_url(loc, true)?;
                return Ok(PrefetchOutcome::RedirectedMagnet(loc.to_string()));
            }
            let next_url = if let Ok(base) = Url::parse(&current_url) {
                base.join(loc)
                    .map(|u| u.to_string())
                    .unwrap_or_else(|_| loc.to_string())
            } else {
                loc.to_string()
            };
            validate_download_url(&next_url, false)?;
            current_url = next_url;
            continue;
        }

        if !res.status().is_success() {
            tracing::warn!(
                url = %redact_url_secrets(&current_url),
                status = %res.status(),
                kind = kind_label,
                "indexer download URL returned non-success status; falling back to passing URL to client"
            );
            return Ok(PrefetchOutcome::FallbackUrl(trimmed.to_string()));
        }

        if let Some(len) = res.content_length()
            && len > max_bytes as u64
        {
            tracing::warn!(
                url = %redact_url_secrets(&current_url),
                len,
                max_bytes,
                kind = kind_label,
                "pre-fetched payload exceeds size limit; falling back to passing URL to client"
            );
            return Ok(PrefetchOutcome::FallbackUrl(trimmed.to_string()));
        }

        let mut buf: Vec<u8> = Vec::new();
        loop {
            match res.chunk().await {
                Ok(Some(chunk)) => {
                    if buf.len().saturating_add(chunk.len()) > max_bytes {
                        tracing::warn!(
                            url = %redact_url_secrets(&current_url),
                            max_bytes,
                            kind = kind_label,
                            "pre-fetched payload exceeded streaming size limit; falling back to passing URL to client"
                        );
                        return Ok(PrefetchOutcome::FallbackUrl(trimmed.to_string()));
                    }
                    buf.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                Err(err) => {
                    tracing::warn!(
                        url = %redact_url_secrets(&current_url),
                        error = %err.without_url(),
                        kind = kind_label,
                        "failed reading payload bytes; falling back to passing URL to client"
                    );
                    return Ok(PrefetchOutcome::FallbackUrl(trimmed.to_string()));
                }
            }
        }

        return Ok(PrefetchOutcome::Bytes(buf, current_url));
    }

    bail!("{kind_label} download URL exceeded {MAX_REDIRECT_HOPS} redirect hops without resolving")
}

/// Resolves an HTTP/HTTPS torrent download URL (such as a Prowlarr proxy download link) on the
/// Marquee server before handing it to a torrent client:
/// - Rejects unsupported schemes, control characters, and cloud-metadata SSRF on every hop AND resolved DNS.
/// - Follows HTTP redirects up to 5 hops; if any redirect targets a `magnet:` URI, returns it directly.
/// - Streams up to 16 MiB; if the response is a valid bencoded `.torrent` file, returns the raw bytes.
/// - Fails closed on SSRF blocks, invalid schemes, missing `Location`, or redirect-limit exhaustion.
pub async fn resolve_torrent_payload(
    http_factory: &HttpClientFactory,
    download_url: &str,
    allow_insecure_tls: bool,
) -> Result<ResolvedTorrentPayload> {
    resolve_torrent_payload_with_proxy(http_factory, download_url, allow_insecure_tls, None).await
}

/// Proxy-aware variant of `resolve_torrent_payload`, routing through `proxy_url` (with explicit
/// pre-dial SSRF validation on every hop) when the originating indexer has `use_proxy = true`.
pub async fn resolve_torrent_payload_with_proxy(
    http_factory: &HttpClientFactory,
    download_url: &str,
    allow_insecure_tls: bool,
    proxy_url: Option<&str>,
) -> Result<ResolvedTorrentPayload> {
    match prefetch_payload_bytes(
        http_factory,
        download_url,
        true,
        allow_insecure_tls,
        proxy_url,
        MAX_TORRENT_BYTES,
        "Torrent",
    )
    .await?
    {
        PrefetchOutcome::RedirectedMagnet(url) | PrefetchOutcome::FallbackUrl(url) => {
            Ok(ResolvedTorrentPayload::Url(url))
        }
        PrefetchOutcome::Bytes(buf, final_url) => {
            if extract_torrent_infohash(&buf).is_some() {
                return Ok(ResolvedTorrentPayload::TorrentBytes(buf));
            }
            tracing::warn!(
                url = %redact_url_secrets(&final_url),
                len = buf.len(),
                "pre-fetched payload was not a valid bencoded .torrent file; falling back to passing URL to client"
            );
            Ok(ResolvedTorrentPayload::Url(download_url.trim().to_string()))
        }
    }
}

/// Pre-fetches an HTTP/HTTPS `.nzb` download URL on the Marquee server (optionally via `proxy_url`)
/// so SABnzbd/NZBGet behind VPNs or separate networks do not need direct access to Prowlarr or the
/// indexer. Falls back to `ResolvedNzbPayload::Url` on transient network or non-NZB responses,
/// while failing closed on SSRF blocks, disallowed schemes, or redirect exhaustion.
pub async fn resolve_nzb_payload_with_proxy(
    http_factory: &HttpClientFactory,
    download_url: &str,
    allow_insecure_tls: bool,
    proxy_url: Option<&str>,
) -> Result<ResolvedNzbPayload> {
    match prefetch_payload_bytes(
        http_factory,
        download_url,
        false,
        allow_insecure_tls,
        proxy_url,
        MAX_NZB_BYTES,
        "NZB",
    )
    .await?
    {
        PrefetchOutcome::RedirectedMagnet(url) | PrefetchOutcome::FallbackUrl(url) => {
            Ok(ResolvedNzbPayload::Url(url))
        }
        PrefetchOutcome::Bytes(buf, final_url) => {
            if looks_like_nzb_xml(&buf) {
                return Ok(ResolvedNzbPayload::NzbBytes(buf));
            }
            tracing::warn!(
                url = %redact_url_secrets(&final_url),
                len = buf.len(),
                "pre-fetched payload was not valid NZB XML; falling back to passing URL to client"
            );
            Ok(ResolvedNzbPayload::Url(download_url.trim().to_string()))
        }
    }
}
