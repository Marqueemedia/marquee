pub mod blackhole;
pub mod deluge;
pub mod nzbget;
pub mod qbittorrent;
pub mod rtorrent;
pub mod sabnzbd;
pub mod transmission;

use std::time::Duration;

use anyhow::{Result, bail};
use async_trait::async_trait;
use reqwest::header::LOCATION;
use serde::{Deserialize, Serialize};
use sha1::{Digest as _, Sha1};
use sha2::Sha256;
use url::Url;
use utoipa::ToSchema;

use marquee_domain::{DownloadClientType, DownloadProtocol};

use crate::http::{
    HttpClientFactory, check_proxy_target_ssrf, is_ssrf_blocked_error, redact_url_secrets,
    reject_cloud_metadata_url,
};

const MAX_TORRENT_BYTES: usize = 16 * 1024 * 1024;
const MAX_NZB_BYTES: usize = 32 * 1024 * 1024;
const MAX_REDIRECT_HOPS: usize = 5;
const PREFETCH_TIMEOUT: Duration = Duration::from_secs(10);

pub fn client_protocol(client_type: DownloadClientType) -> DownloadProtocol {
    match client_type {
        DownloadClientType::Qbittorrent
        | DownloadClientType::Transmission
        | DownloadClientType::Deluge
        | DownloadClientType::Rtorrent
        | DownloadClientType::TorrentBlackhole => DownloadProtocol::Torrent,
        DownloadClientType::Sabnzbd
        | DownloadClientType::Nzbget
        | DownloadClientType::UsenetBlackhole => DownloadProtocol::Usenet,
    }
}

pub fn is_blackhole(client_type: DownloadClientType) -> bool {
    matches!(
        client_type,
        DownloadClientType::TorrentBlackhole | DownloadClientType::UsenetBlackhole
    )
}

/// Returns true if the download client supports pre-import torrent relocation
/// (`seed_relocate_path`) via its remote API.
pub fn supports_relocate(client_type: DownloadClientType) -> bool {
    matches!(
        client_type,
        DownloadClientType::Qbittorrent
            | DownloadClientType::Transmission
            | DownloadClientType::Deluge
    )
}

/// Returns true if a tracker status/error message indicates a permanent, release-specific
/// tracker rejection (e.g. unregistered, deleted, banned, trumped, nuked, or duplicate torrent).
/// Deliberately ignores transient network/timeout/HTTP errors and passkey/auth issues so good
/// releases are never blocklisted due to connectivity or account configuration problems.
pub fn is_fatal_tracker_error(message: &str) -> bool {
    let lower = message.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    const FATAL_PATTERNS: &[&str] = &[
        "unregistered torrent",
        "torrent not registered",
        "torrent is not registered",
        "torrent not found",
        "info_hash not found",
        "infohash not found",
        "torrent has been deleted",
        "torrent deleted",
        "torrent has been banned",
        "torrent banned",
        "banned torrent",
        "torrent trumped",
        "release trumped",
        "torrent nuked",
        "duplicate torrent",
    ];
    FATAL_PATTERNS.iter().any(|p| lower.contains(p))
}

#[derive(Clone)]
pub struct ClientConnection {
    pub client_type: DownloadClientType,
    pub base_url: String,
    pub username: Option<String>,
    pub secret: Option<String>,
    pub ignore_tls_errors: bool,
    /// Used by Blackhole clients as the completed downloads folder (stored in `seed_relocate_path`).
    pub completed_path: Option<String>,
}

impl std::fmt::Debug for ClientConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientConnection")
            .field("client_type", &self.client_type)
            .field("base_url", &redact_url_secrets(&self.base_url))
            .field("username", &self.username)
            .field("secret", &self.secret.as_ref().map(|_| "[REDACTED]"))
            .field("ignore_tls_errors", &self.ignore_tls_errors)
            .field("completed_path", &self.completed_path)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct ClientTestResult {
    pub ok: bool,
    pub client_type: DownloadClientType,
    pub version: Option<String>,
    pub message: String,
}

#[derive(Clone, Default)]
pub struct AddDownloadRequest {
    pub download_url: String,
    /// Optional raw `.torrent` file bytes pre-fetched by Marquee (e.g. from Prowlarr)
    /// so download clients behind VPNs/separate networks do not have to reach the indexer.
    pub torrent_bytes: Option<Vec<u8>>,
    /// Optional raw `.nzb` XML bytes pre-fetched by Marquee so SABnzbd/NZBGet behind VPNs,
    /// separate Docker networks, or indexer proxies do not have to fetch the URL directly.
    pub nzb_bytes: Option<Vec<u8>>,
    pub title: String,
    pub category: String,
    pub tags: Vec<String>,
    pub paused: bool,
    pub seed_ratio_limit: Option<f64>,
    pub seed_time_limit_mins: Option<i32>,
}

impl std::fmt::Debug for AddDownloadRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let redacted_url = if starts_with_ascii_ci(self.download_url.trim(), b"magnet:") {
            "[magnet URI]"
        } else {
            ""
        };
        let url_display = if !redacted_url.is_empty() {
            redacted_url.to_string()
        } else {
            redact_url_secrets(&self.download_url)
        };
        let bytes_desc = self
            .torrent_bytes
            .as_ref()
            .map(|b| format!("<{} bytes>", b.len()));
        let nzb_bytes_desc = self
            .nzb_bytes
            .as_ref()
            .map(|b| format!("<{} bytes>", b.len()));
        f.debug_struct("AddDownloadRequest")
            .field("download_url", &url_display)
            .field("torrent_bytes", &bytes_desc)
            .field("nzb_bytes", &nzb_bytes_desc)
            .field("title", &self.title)
            .field("category", &self.category)
            .field("tags", &self.tags)
            .field("paused", &self.paused)
            .field("seed_ratio_limit", &self.seed_ratio_limit)
            .field("seed_time_limit_mins", &self.seed_time_limit_mins)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct AddDownloadResult {
    pub external_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct TorrentFileEntry {
    pub path: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct QueueItem {
    pub client_id: String,
    pub client_name: String,
    pub client_type: DownloadClientType,
    pub protocol: DownloadProtocol,
    pub external_id: String,
    pub title: String,
    pub category: Option<String>,
    /// Multi-value labels/tags reported by clients that store category and tags together (e.g. Transmission).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    /// `queued` | `downloading` | `paused` | `verifying` | `repairing` | `unpacking` | `moving` | `seeding` | `completed` | `failed`
    pub status: String,
    /// Optional human-readable sub-stage detail (e.g. SABnzbd `action_line` or NZBGet `PostInfoText`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_detail: Option<String>,
    pub size_bytes: u64,
    pub remaining_bytes: u64,
    pub progress_pct: f64,
    pub download_speed_bps: u64,
    pub eta_seconds: Option<i64>,
    pub seed_ratio: Option<f64>,
    pub seed_time_secs: Option<i64>,
    pub is_metadata_stalled: bool,
    pub is_stalled: bool,
    pub seeder_count: Option<i32>,
    pub remote_output_path: Option<String>,
    pub mapped_output_path: Option<String>,
    pub error_message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct RemotePathMappingRule {
    pub host: String,
    pub remote_path: String,
    pub local_path: String,
}

#[async_trait]
pub trait DownloadClient: Send + Sync {
    async fn test(&self) -> Result<ClientTestResult>;
    async fn list_queue(&self) -> Result<Vec<QueueItem>>;
    async fn add(&self, req: &AddDownloadRequest) -> Result<AddDownloadResult>;
    async fn remove(&self, external_id: &str, delete_files: bool) -> Result<()>;
    async fn list_files(&self, external_id: &str) -> Result<Vec<TorrentFileEntry>>;
    async fn relocate(&self, external_id: &str, target_path: &str) -> Result<()>;
    async fn set_seed_limits(
        &self,
        external_id: &str,
        ratio: Option<f64>,
        mins: Option<i32>,
    ) -> Result<()>;
    /// Look up specific tracked download IDs that may have aged past the default queue/history
    /// window (e.g. busy SABnzbd/NZBGet servers with >150 history entries).
    async fn lookup_missing_ids(&self, _external_ids: &[String]) -> Result<Vec<QueueItem>> {
        Ok(Vec::new())
    }
    /// Inspect tracker status for a stalled/incomplete torrent and return a fatal tracker error
    /// message if all trackers rejected the release permanently (e.g. unregistered/deleted/banned).
    async fn tracker_error(&self, _external_id: &str) -> Result<Option<String>> {
        Ok(None)
    }
}

#[derive(Debug, Clone)]
pub struct HttpDownloadClient {
    http_factory: HttpClientFactory,
    client_id: String,
    client_name: String,
    conn: ClientConnection,
}

impl HttpDownloadClient {
    pub fn new(
        http_factory: HttpClientFactory,
        client_id: impl Into<String>,
        client_name: impl Into<String>,
        conn: ClientConnection,
    ) -> Self {
        Self {
            http_factory,
            client_id: client_id.into(),
            client_name: client_name.into(),
            conn,
        }
    }

    fn client(&self) -> Result<reqwest::Client> {
        if !is_blackhole(self.conn.client_type) {
            reject_cloud_metadata_url(&self.conn.base_url)?;
        }
        self.http_factory
            .build_no_redirects(self.conn.ignore_tls_errors, None)
    }
}

pub fn build_download_client(
    http_factory: HttpClientFactory,
    client_id: impl Into<String>,
    client_name: impl Into<String>,
    conn: ClientConnection,
) -> Box<dyn DownloadClient> {
    Box::new(HttpDownloadClient::new(
        http_factory,
        client_id,
        client_name,
        conn,
    ))
}

#[async_trait]
impl DownloadClient for HttpDownloadClient {
    async fn test(&self) -> Result<ClientTestResult> {
        if is_blackhole(self.conn.client_type) {
            return blackhole::test(&self.conn).await;
        }
        let http = self.client()?;
        match self.conn.client_type {
            DownloadClientType::Qbittorrent => {
                qbittorrent::test(&http, &self.http_factory, &self.conn).await
            }
            DownloadClientType::Transmission => {
                transmission::test(&http, &self.http_factory, &self.conn).await
            }
            DownloadClientType::Deluge => {
                deluge::test(&http, &self.http_factory, &self.conn).await
            }
            DownloadClientType::Rtorrent => rtorrent::test(&http, &self.conn).await,
            DownloadClientType::Sabnzbd => sabnzbd::test(&http, &self.conn).await,
            DownloadClientType::Nzbget => nzbget::test(&http, &self.conn).await,
            DownloadClientType::TorrentBlackhole | DownloadClientType::UsenetBlackhole => {
                blackhole::test(&self.conn).await
            }
        }
    }

    async fn list_queue(&self) -> Result<Vec<QueueItem>> {
        if is_blackhole(self.conn.client_type) {
            return blackhole::fetch_queue(&self.conn, &self.client_id, &self.client_name).await;
        }
        let http = self.client()?;
        match self.conn.client_type {
            DownloadClientType::Qbittorrent => {
                qbittorrent::fetch_queue(
                    &http,
                    &self.http_factory,
                    &self.conn,
                    &self.client_id,
                    &self.client_name,
                )
                .await
            }
            DownloadClientType::Transmission => {
                transmission::fetch_queue(
                    &http,
                    &self.http_factory,
                    &self.conn,
                    &self.client_id,
                    &self.client_name,
                )
                .await
            }
            DownloadClientType::Deluge => {
                deluge::fetch_queue(
                    &http,
                    &self.http_factory,
                    &self.conn,
                    &self.client_id,
                    &self.client_name,
                )
                .await
            }
            DownloadClientType::Rtorrent => {
                rtorrent::fetch_queue(&http, &self.conn, &self.client_id, &self.client_name).await
            }
            DownloadClientType::Sabnzbd => {
                sabnzbd::fetch_queue(&http, &self.conn, &self.client_id, &self.client_name).await
            }
            DownloadClientType::Nzbget => {
                nzbget::fetch_queue(&http, &self.conn, &self.client_id, &self.client_name).await
            }
            DownloadClientType::TorrentBlackhole | DownloadClientType::UsenetBlackhole => {
                blackhole::fetch_queue(&self.conn, &self.client_id, &self.client_name).await
            }
        }
    }

    async fn add(&self, req: &AddDownloadRequest) -> Result<AddDownloadResult> {
        if req.torrent_bytes.is_none() && req.nzb_bytes.is_none() {
            let allow_magnet = !matches!(
                self.conn.client_type,
                DownloadClientType::Sabnzbd
                    | DownloadClientType::Nzbget
                    | DownloadClientType::UsenetBlackhole
            );
            validate_download_url(&req.download_url, allow_magnet)?;
        }
        let http = if is_blackhole(self.conn.client_type) {
            self.http_factory
                .build_no_redirects(self.conn.ignore_tls_errors, None)?
        } else {
            self.client()?
        };
        let external_id = match self.conn.client_type {
            DownloadClientType::Qbittorrent => {
                qbittorrent::add_download(&http, &self.http_factory, &self.conn, req).await?
            }
            DownloadClientType::Transmission => {
                transmission::add_download(&http, &self.http_factory, &self.conn, req).await?
            }
            DownloadClientType::Deluge => {
                deluge::add_download(&http, &self.http_factory, &self.conn, req).await?
            }
            DownloadClientType::Rtorrent => rtorrent::add_download(&http, &self.conn, req).await?,
            DownloadClientType::Sabnzbd => sabnzbd::add_download(&http, &self.conn, req).await?,
            DownloadClientType::Nzbget => nzbget::add_download(&http, &self.conn, req).await?,
            DownloadClientType::TorrentBlackhole | DownloadClientType::UsenetBlackhole => {
                blackhole::add_download(&http, &self.conn, req).await?
            }
        };
        Ok(AddDownloadResult { external_id })
    }

    async fn remove(&self, external_id: &str, delete_files: bool) -> Result<()> {
        if is_blackhole(self.conn.client_type) {
            return blackhole::remove_download(&self.conn, external_id, delete_files).await;
        }
        let http = self.client()?;
        match self.conn.client_type {
            DownloadClientType::Qbittorrent => {
                qbittorrent::remove_download(
                    &http,
                    &self.http_factory,
                    &self.conn,
                    external_id,
                    delete_files,
                )
                .await
            }
            DownloadClientType::Transmission => {
                transmission::remove_download(
                    &http,
                    &self.http_factory,
                    &self.conn,
                    external_id,
                    delete_files,
                )
                .await
            }
            DownloadClientType::Deluge => {
                deluge::remove_download(
                    &http,
                    &self.http_factory,
                    &self.conn,
                    external_id,
                    delete_files,
                )
                .await
            }
            DownloadClientType::Rtorrent => {
                rtorrent::remove_download(&http, &self.conn, external_id, delete_files).await
            }
            DownloadClientType::Sabnzbd => {
                sabnzbd::remove_download(&http, &self.conn, external_id, delete_files).await
            }
            DownloadClientType::Nzbget => {
                nzbget::remove_download(&http, &self.conn, external_id, delete_files).await
            }
            DownloadClientType::TorrentBlackhole | DownloadClientType::UsenetBlackhole => {
                blackhole::remove_download(&self.conn, external_id, delete_files).await
            }
        }
    }

    async fn list_files(&self, external_id: &str) -> Result<Vec<TorrentFileEntry>> {
        if is_blackhole(self.conn.client_type) {
            return Ok(Vec::new());
        }
        let http = self.client()?;
        match self.conn.client_type {
            DownloadClientType::Qbittorrent => {
                qbittorrent::fetch_torrent_files(&http, &self.http_factory, &self.conn, external_id)
                    .await
            }
            DownloadClientType::Transmission => {
                transmission::fetch_torrent_files(
                    &http,
                    &self.http_factory,
                    &self.conn,
                    external_id,
                )
                .await
            }
            DownloadClientType::Deluge => {
                deluge::fetch_torrent_files(&http, &self.http_factory, &self.conn, external_id)
                    .await
            }
            DownloadClientType::Rtorrent => {
                rtorrent::fetch_torrent_files(&http, &self.conn, external_id).await
            }
            DownloadClientType::Sabnzbd
            | DownloadClientType::Nzbget
            | DownloadClientType::TorrentBlackhole
            | DownloadClientType::UsenetBlackhole => Ok(Vec::new()),
        }
    }

    async fn relocate(&self, external_id: &str, target_path: &str) -> Result<()> {
        if is_blackhole(self.conn.client_type) {
            bail!("Relocate is not supported for Blackhole clients");
        }
        let http = self.client()?;
        match self.conn.client_type {
            DownloadClientType::Qbittorrent => {
                qbittorrent::relocate_download(
                    &http,
                    &self.http_factory,
                    &self.conn,
                    external_id,
                    target_path,
                )
                .await
            }
            DownloadClientType::Transmission => {
                transmission::relocate_download(
                    &http,
                    &self.http_factory,
                    &self.conn,
                    external_id,
                    target_path,
                )
                .await
            }
            DownloadClientType::Deluge => {
                deluge::relocate_download(
                    &http,
                    &self.http_factory,
                    &self.conn,
                    external_id,
                    target_path,
                )
                .await
            }
            DownloadClientType::Rtorrent => {
                rtorrent::relocate_download(&http, &self.conn, external_id, target_path).await
            }
            DownloadClientType::Sabnzbd | DownloadClientType::Nzbget => {
                bail!(
                    "Relocate is not supported for {} clients",
                    self.conn.client_type
                )
            }
            DownloadClientType::TorrentBlackhole | DownloadClientType::UsenetBlackhole => {
                unreachable!()
            }
        }
    }

    async fn set_seed_limits(
        &self,
        external_id: &str,
        ratio: Option<f64>,
        mins: Option<i32>,
    ) -> Result<()> {
        let ratio = ratio.filter(|r| r.is_finite() && *r >= 0.0);
        let mins = mins.filter(|&m| m >= 0);
        if ratio.is_none() && mins.is_none() {
            return Ok(());
        }
        if is_blackhole(self.conn.client_type) {
            return Ok(());
        }
        let http = self.client()?;
        match self.conn.client_type {
            DownloadClientType::Qbittorrent => {
                qbittorrent::set_seed_limits(
                    &http,
                    &self.http_factory,
                    &self.conn,
                    external_id,
                    ratio,
                    mins,
                )
                .await
            }
            DownloadClientType::Transmission => {
                transmission::set_seed_limits(
                    &http,
                    &self.http_factory,
                    &self.conn,
                    external_id,
                    ratio,
                    mins,
                )
                .await
            }
            DownloadClientType::Deluge => {
                deluge::set_seed_limits(
                    &http,
                    &self.http_factory,
                    &self.conn,
                    external_id,
                    ratio,
                    mins,
                )
                .await
            }
            DownloadClientType::Rtorrent
            | DownloadClientType::Sabnzbd
            | DownloadClientType::Nzbget
            | DownloadClientType::TorrentBlackhole
            | DownloadClientType::UsenetBlackhole => Ok(()),
        }
    }

    async fn lookup_missing_ids(&self, external_ids: &[String]) -> Result<Vec<QueueItem>> {
        if external_ids.is_empty() {
            return Ok(Vec::new());
        }
        match self.conn.client_type {
            DownloadClientType::Sabnzbd => {
                let http = self.client()?;
                sabnzbd::fetch_history_by_ids(
                    &http,
                    &self.conn,
                    &self.client_id,
                    &self.client_name,
                    external_ids,
                )
                .await
            }
            DownloadClientType::Nzbget => {
                let http = self.client()?;
                nzbget::fetch_history_by_ids(
                    &http,
                    &self.conn,
                    &self.client_id,
                    &self.client_name,
                    external_ids,
                )
                .await
            }
            _ => Ok(Vec::new()),
        }
    }

    async fn tracker_error(&self, external_id: &str) -> Result<Option<String>> {
        match self.conn.client_type {
            DownloadClientType::Qbittorrent => {
                let http = self.client()?;
                qbittorrent::fetch_fatal_tracker_error(
                    &http,
                    &self.http_factory,
                    &self.conn,
                    external_id,
                )
                .await
            }
            _ => Ok(None),
        }
    }
}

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
    let trimmed = bytes
        .strip_prefix(&[0xEF, 0xBB, 0xBF])
        .unwrap_or(bytes);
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

/// Proxy-aware variant of [`resolve_torrent_payload`], routing through `proxy_url` (with explicit
/// pre-dial SSRF validation on every hop) when the originating indexer has `use_proxy = true`.
pub async fn resolve_torrent_payload_with_proxy(
    http_factory: &HttpClientFactory,
    download_url: &str,
    allow_insecure_tls: bool,
    proxy_url: Option<&str>,
) -> Result<ResolvedTorrentPayload> {
    let trimmed = validate_download_url(download_url, true)?;
    if starts_with_ascii_ci(trimmed, b"magnet:") {
        return Ok(ResolvedTorrentPayload::Url(trimmed.to_string()));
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
            .header("User-Agent", format!("Marquee/{}", env!("CARGO_PKG_VERSION")))
            .timeout(PREFETCH_TIMEOUT)
            .send()
            .await
        {
            Ok(r) => r,
            Err(err) => {
                if is_ssrf_blocked_error(&err) {
                    bail!(
                        "Blocked torrent URL targeting restricted cloud metadata/link-local address"
                    );
                }
                let err_detail = format!("{:#}", anyhow::Error::from(err.without_url()));
                tracing::warn!(
                    url = %redact_url_secrets(&current_url),
                    error = %err_detail,
                    "failed to pre-fetch torrent payload from indexer; falling back to passing URL to client"
                );
                return Ok(ResolvedTorrentPayload::Url(trimmed.to_string()));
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
                bail!("Torrent download redirect response omitted Location header");
            };
            let loc = loc_raw.trim();
            if loc.chars().any(char::is_control) {
                bail!("Torrent redirect Location contains disallowed control characters");
            }
            if starts_with_ascii_ci(loc, b"magnet:") {
                validate_download_url(loc, true)?;
                return Ok(ResolvedTorrentPayload::Url(loc.to_string()));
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
                "indexer torrent download URL returned non-success status; falling back to passing URL to client"
            );
            return Ok(ResolvedTorrentPayload::Url(trimmed.to_string()));
        }

        if let Some(len) = res.content_length()
            && len > MAX_TORRENT_BYTES as u64
        {
            tracing::warn!(
                url = %redact_url_secrets(&current_url),
                len,
                "pre-fetched torrent payload exceeds 16 MiB limit; falling back to passing URL to client"
            );
            return Ok(ResolvedTorrentPayload::Url(trimmed.to_string()));
        }

        let mut buf: Vec<u8> = Vec::new();
        loop {
            match res.chunk().await {
                Ok(Some(chunk)) => {
                    if buf.len().saturating_add(chunk.len()) > MAX_TORRENT_BYTES {
                        tracing::warn!(
                            url = %redact_url_secrets(&current_url),
                            "pre-fetched torrent payload exceeded 16 MiB streaming limit; falling back to passing URL to client"
                        );
                        return Ok(ResolvedTorrentPayload::Url(trimmed.to_string()));
                    }
                    buf.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                Err(err) => {
                    tracing::warn!(
                        url = %redact_url_secrets(&current_url),
                        error = %err.without_url(),
                        "failed reading torrent payload bytes; falling back to passing URL to client"
                    );
                    return Ok(ResolvedTorrentPayload::Url(trimmed.to_string()));
                }
            }
        }

        if extract_torrent_infohash(&buf).is_some() {
            return Ok(ResolvedTorrentPayload::TorrentBytes(buf));
        }
        tracing::warn!(
            url = %redact_url_secrets(&current_url),
            len = buf.len(),
            "pre-fetched payload was not a valid bencoded .torrent file; falling back to passing URL to client"
        );
        return Ok(ResolvedTorrentPayload::Url(trimmed.to_string()));
    }

    bail!("Torrent download URL exceeded {MAX_REDIRECT_HOPS} redirect hops without resolving")
}

/// Pre-fetches an HTTP/HTTPS `.nzb` download URL on the Marquee server (optionally via `proxy_url`)
/// so SABnzbd/NZBGet behind VPNs or separate networks do not need direct access to Prowlarr or the
/// indexer. Falls back to [`ResolvedNzbPayload::Url`] on transient network or non-NZB responses,
/// while failing closed on SSRF blocks, disallowed schemes, or redirect exhaustion.
pub async fn resolve_nzb_payload_with_proxy(
    http_factory: &HttpClientFactory,
    download_url: &str,
    allow_insecure_tls: bool,
    proxy_url: Option<&str>,
) -> Result<ResolvedNzbPayload> {
    let trimmed = validate_download_url(download_url, false)?;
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
            .header("User-Agent", format!("Marquee/{}", env!("CARGO_PKG_VERSION")))
            .timeout(PREFETCH_TIMEOUT)
            .send()
            .await
        {
            Ok(r) => r,
            Err(err) => {
                if is_ssrf_blocked_error(&err) {
                    bail!(
                        "Blocked NZB URL targeting restricted cloud metadata/link-local address"
                    );
                }
                let err_detail = format!("{:#}", anyhow::Error::from(err.without_url()));
                tracing::warn!(
                    url = %redact_url_secrets(&current_url),
                    error = %err_detail,
                    "failed to pre-fetch NZB payload from indexer; falling back to passing URL to client"
                );
                return Ok(ResolvedNzbPayload::Url(trimmed.to_string()));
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
                bail!("NZB download redirect response omitted Location header");
            };
            let loc = loc_raw.trim();
            if loc.chars().any(char::is_control) {
                bail!("NZB redirect Location contains disallowed control characters");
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
                "indexer NZB download URL returned non-success status; falling back to passing URL to client"
            );
            return Ok(ResolvedNzbPayload::Url(trimmed.to_string()));
        }

        if let Some(len) = res.content_length()
            && len > MAX_NZB_BYTES as u64
        {
            tracing::warn!(
                url = %redact_url_secrets(&current_url),
                len,
                "pre-fetched NZB payload exceeds 32 MiB limit; falling back to passing URL to client"
            );
            return Ok(ResolvedNzbPayload::Url(trimmed.to_string()));
        }

        let mut buf: Vec<u8> = Vec::new();
        loop {
            match res.chunk().await {
                Ok(Some(chunk)) => {
                    if buf.len().saturating_add(chunk.len()) > MAX_NZB_BYTES {
                        tracing::warn!(
                            url = %redact_url_secrets(&current_url),
                            "pre-fetched NZB payload exceeded 32 MiB streaming limit; falling back to passing URL to client"
                        );
                        return Ok(ResolvedNzbPayload::Url(trimmed.to_string()));
                    }
                    buf.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                Err(err) => {
                    tracing::warn!(
                        url = %redact_url_secrets(&current_url),
                        error = %err.without_url(),
                        "failed reading NZB payload bytes; falling back to passing URL to client"
                    );
                    return Ok(ResolvedNzbPayload::Url(trimmed.to_string()));
                }
            }
        }

        if looks_like_nzb_xml(&buf) {
            return Ok(ResolvedNzbPayload::NzbBytes(buf));
        }
        tracing::warn!(
            url = %redact_url_secrets(&current_url),
            len = buf.len(),
            "pre-fetched payload was not valid NZB XML; falling back to passing URL to client"
        );
        return Ok(ResolvedNzbPayload::Url(trimmed.to_string()));
    }

    bail!("NZB download URL exceeded {MAX_REDIRECT_HOPS} redirect hops without resolving")
}

/// Extract lowercase hex BitTorrent infohash from raw bencoded `.torrent` bytes (`info` dict).
/// Returns v1 SHA-1 hex (40 chars) for standard/hybrid torrents, or v2 SHA-256 hex (64 chars)
/// for v2-only torrents without `pieces`. Returns `None` if the bencode structure is invalid.
pub fn extract_torrent_infohash(bytes: &[u8]) -> Option<String> {
    let info_slice = find_top_level_info_slice(bytes)?;
    // If the `info` dict contains `6:pieces`, compute v1 SHA-1; otherwise check for v2 `file tree`.
    let has_v1_pieces = info_dict_has_key(info_slice, b"pieces");
    if has_v1_pieces || !info_dict_has_key(info_slice, b"file tree") {
        let mut h = Sha1::new();
        h.update(info_slice);
        Some(hex::encode(h.finalize()))
    } else {
        let mut h = Sha256::new();
        h.update(info_slice);
        Some(hex::encode(h.finalize()))
    }
}

fn find_top_level_info_slice(bytes: &[u8]) -> Option<&[u8]> {
    if bytes.first() != Some(&b'd') || bytes.len() < 4 {
        return None;
    }
    let mut pos = 1usize;
    let mut found: Option<&[u8]> = None;
    while pos < bytes.len() {
        if bytes[pos] == b'e' {
            return found;
        }
        let key = parse_bencode_byte_string(bytes, &mut pos)?;
        let val_start = pos;
        skip_bencode_value(bytes, &mut pos, 0)?;
        if key == b"info" && bytes.get(val_start) == Some(&b'd') {
            found = Some(&bytes[val_start..pos]);
        }
    }
    None
}

fn info_dict_has_key(dict_bytes: &[u8], target: &[u8]) -> bool {
    if dict_bytes.first() != Some(&b'd') {
        return false;
    }
    let mut pos = 1usize;
    while pos < dict_bytes.len() {
        if dict_bytes[pos] == b'e' {
            return false;
        }
        let Some(key) = parse_bencode_byte_string(dict_bytes, &mut pos) else {
            return false;
        };
        if key == target {
            return true;
        }
        if skip_bencode_value(dict_bytes, &mut pos, 0).is_none() {
            return false;
        }
    }
    false
}

fn parse_bencode_byte_string<'a>(bytes: &'a [u8], pos: &mut usize) -> Option<&'a [u8]> {
    let colon_rel = bytes[*pos..].iter().position(|&b| b == b':')?;
    let len_str = std::str::from_utf8(&bytes[*pos..*pos + colon_rel]).ok()?;
    if len_str.is_empty() || !len_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let len: usize = len_str.parse().ok()?;
    let start = (*pos).checked_add(colon_rel + 1)?;
    let end = start.checked_add(len)?;
    if end > bytes.len() {
        return None;
    }
    *pos = end;
    Some(&bytes[start..end])
}

fn skip_bencode_value(bytes: &[u8], pos: &mut usize, depth: usize) -> Option<()> {
    if depth >= 32 || *pos >= bytes.len() {
        return None;
    }
    match bytes[*pos] {
        b'i' => {
            *pos += 1;
            let end_rel = bytes[*pos..].iter().position(|&b| b == b'e')?;
            if end_rel == 0 {
                return None;
            }
            let num = &bytes[*pos..*pos + end_rel];
            let digits = if num[0] == b'-' {
                if num.len() < 2 || num[1] == b'0' {
                    return None;
                }
                &num[1..]
            } else {
                if num.len() > 1 && num[0] == b'0' {
                    return None;
                }
                num
            };
            if !digits.iter().all(|b| b.is_ascii_digit()) {
                return None;
            }
            *pos += end_rel + 1;
            Some(())
        }
        b'l' => {
            *pos += 1;
            while *pos < bytes.len() {
                if bytes[*pos] == b'e' {
                    *pos += 1;
                    return Some(());
                }
                skip_bencode_value(bytes, pos, depth + 1)?;
            }
            None
        }
        b'd' => {
            *pos += 1;
            while *pos < bytes.len() {
                if bytes[*pos] == b'e' {
                    *pos += 1;
                    return Some(());
                }
                parse_bencode_byte_string(bytes, pos)?;
                skip_bencode_value(bytes, pos, depth + 1)?;
            }
            None
        }
        b'0'..=b'9' => {
            parse_bencode_byte_string(bytes, pos)?;
            Some(())
        }
        _ => None,
    }
}

/// Extract a lowercase hex BitTorrent infohash from a `magnet:` URI when present.
/// Supports 40-char SHA1 hex, 32-char SHA1 base32 (`xt=urn:btih:...`), and 64-char SHA256 hex (`xt=urn:btmh:1220...`).
/// Prefers `urn:btih:` over `urn:btmh:` on hybrid v1/v2 magnets so 40-char client hashes match.
pub fn extract_magnet_infohash(raw_url: &str) -> Option<String> {
    let trimmed = raw_url.trim();
    if !starts_with_ascii_ci(trimmed, b"magnet:") {
        return None;
    }
    let query = trimmed.split_once('?')?.1;
    let mut v2_fallback: Option<String> = None;
    for pair in query.split('&') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        if !k.eq_ignore_ascii_case("xt") {
            continue;
        }
        let decoded = url::form_urlencoded::parse(format!("v={v}").as_bytes())
            .next()
            .map(|(_, val)| val.into_owned())
            .unwrap_or_else(|| v.to_string());
        let lower = decoded.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("urn:btih:") {
            let hash = rest.trim();
            if hash.len() == 40 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Some(hash.to_string());
            }
            if hash.len() == 32
                && let Some(bytes) = decode_base32(hash)
                && bytes.len() == 20
            {
                return Some(bytes.iter().map(|b| format!("{b:02x}")).collect());
            }
        } else if let Some(rest) = lower.strip_prefix("urn:btmh:1220") {
            let hash = rest.trim();
            if hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) && v2_fallback.is_none() {
                v2_fallback = Some(hash.to_string());
            }
        }
    }
    v2_fallback
}

/// Normalize a standalone torrent infohash (`40`-char hex SHA1, `64`-char hex SHA256,
/// or `32`-char RFC 4648 base32 SHA1 decoded to lowercase 40-char hex).
pub(crate) fn normalize_infohash(raw: &str) -> Option<String> {
    let hash = raw.trim();
    if (hash.len() == 40 || hash.len() == 64) && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(hash.to_ascii_lowercase());
    }
    if hash.len() == 32
        && let Some(bytes) = decode_base32(hash)
        && bytes.len() == 20
    {
        return Some(bytes.iter().map(|b| format!("{b:02x}")).collect());
    }
    None
}

fn decode_base32(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity((input.len() * 5) / 8);
    let mut buffer: u32 = 0;
    let mut bits: u8 = 0;
    for b in input.bytes() {
        let val = match b {
            b'a'..=b'z' => b - b'a',
            b'A'..=b'Z' => b - b'A',
            b'2'..=b'7' => b - b'2' + 26,
            _ => return None,
        };
        buffer = (buffer << 5) | u32::from(val);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// Returns `true` when a Remote Path Mapping `host` rule matches the given download client.
/// Supports wildcard `"*"`, hostname (case-insensitive), `host:port`, numeric/string `client_id`,
/// and full `client_base_url` matches.
pub fn remote_path_mapping_matches_client(
    mapping_host: &str,
    client_base_url: &str,
    client_id: &str,
) -> bool {
    let host_rule = mapping_host.trim();
    if host_rule.is_empty() {
        return false;
    }
    if host_rule == "*"
        || host_rule == client_id
        || host_rule.eq_ignore_ascii_case(client_base_url.trim())
    {
        return true;
    }
    let Some(parsed_url) = Url::parse(client_base_url.trim()).ok() else {
        return false;
    };
    let Some(client_host) = parsed_url.host_str() else {
        return false;
    };
    if host_rule.eq_ignore_ascii_case(client_host) {
        return true;
    }
    parsed_url
        .port()
        .is_some_and(|p| host_rule.eq_ignore_ascii_case(&format!("{client_host}:{p}")))
}

/// Apply the most specific matching Remote Path Mapping for a client URL/host.
pub fn apply_remote_path_mappings(
    client_base_url: &str,
    client_id: &str,
    remote_path: &str,
    mappings: &[RemotePathMappingRule],
) -> String {
    let norm_remote = normalize_slashes(remote_path);
    let is_windows_remote = is_windows_drive_path(&norm_remote);

    let mut best: Option<(&RemotePathMappingRule, usize, bool)> = None;
    for m in mappings {
        if !remote_path_mapping_matches_client(&m.host, client_base_url, client_id) {
            continue;
        }

        let prefix = normalize_slashes(&m.remote_path);
        if prefix.is_empty() {
            continue;
        }
        let prefix_trimmed = if prefix == "/" {
            "/"
        } else {
            prefix.trim_end_matches('/')
        };

        let matches_prefix = if prefix_trimmed == "/" {
            norm_remote.starts_with('/')
        } else if is_windows_remote && is_windows_drive_path(prefix_trimmed) {
            norm_remote.eq_ignore_ascii_case(prefix_trimmed)
                || (norm_remote.len() > prefix_trimmed.len()
                    && norm_remote.is_char_boundary(prefix_trimmed.len())
                    && norm_remote[..prefix_trimmed.len()].eq_ignore_ascii_case(prefix_trimmed)
                    && norm_remote[prefix_trimmed.len()..].starts_with('/'))
        } else {
            norm_remote == prefix_trimmed
                || norm_remote
                    .strip_prefix(prefix_trimmed)
                    .is_some_and(|rest| rest.starts_with('/'))
        };

        if matches_prefix {
            let len = prefix_trimmed.len();
            let is_specific = m.host != "*";
            if best.is_none_or(|(_, best_len, best_specific)| {
                len > best_len || (len == best_len && is_specific && !best_specific)
            }) {
                best = Some((m, len, is_specific));
            }
        }
    }

    if let Some((mapping, prefix_len, _)) = best {
        let local_prefix = normalize_slashes(&mapping.local_path);
        let local_trimmed = local_prefix.trim_end_matches('/');
        let remainder = if prefix_len == 1 && normalize_slashes(&mapping.remote_path) == "/" {
            norm_remote.as_str()
        } else {
            &norm_remote[prefix_len..]
        };
        if local_trimmed.is_empty() && remainder.is_empty() {
            return "/".to_string();
        }
        return format!("{local_trimmed}{remainder}");
    }

    remote_path.to_string()
}

fn is_windows_drive_path(p: &str) -> bool {
    let bytes = p.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn normalize_slashes(p: &str) -> String {
    p.trim().replace('\\', "/")
}

/// Trim, drop empty entries, and deduplicate download client tags case-insensitively.
pub fn normalize_client_tags(tags: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in tags {
        let trimmed = raw.trim();
        if !trimmed.is_empty()
            && !out.iter().any(|existing| existing.eq_ignore_ascii_case(trimmed))
        {
            out.push(trimmed.to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_hex_and_base32_magnet_infohash() {
        let hex_magnet = "magnet:?xt=urn:btih:0123456789ABCDEF0123456789ABCDEF01234567&dn=Movie";
        assert_eq!(
            extract_magnet_infohash(hex_magnet).as_deref(),
            Some("0123456789abcdef0123456789abcdef01234567")
        );

        let b32_magnet = "magnet:?xt=urn:btih:AEBAGBAFAYDQQCIKBMGA2DQPCA======&dn=Movie";
        assert!(extract_magnet_infohash(b32_magnet).is_none());

        let b32_exact = "magnet:?xt=urn:btih:AEBAGBAFAYDQQCIKBMGA2DQPCAIREEYU";
        let decoded = extract_magnet_infohash(b32_exact).expect("valid 32-char base32 hash");
        assert_eq!(decoded.len(), 40);

        assert!(validate_download_url(hex_magnet, true).is_ok());
        assert!(validate_download_url("magnet:?xt=urn:btih:", true).is_err());
        assert!(validate_download_url("magnet:?dn=NoHash", true).is_err());
    }

    #[test]
    fn bencode_parser_rejects_malformed_integers() {
        let valid = b"d4:infod6:lengthi1234e4:name4:test6:pieces20:01234567890123456789ee";
        assert!(extract_torrent_infohash(valid).is_some());

        let bad_int = b"d4:infod6:lengthiNOTANUMe4:name4:test6:pieces20:01234567890123456789ee";
        assert!(extract_torrent_infohash(bad_int).is_none());

        let neg_zero = b"d4:infod6:lengthi-0e4:name4:test6:pieces20:01234567890123456789ee";
        assert!(extract_torrent_infohash(neg_zero).is_none());
    }

    #[test]
    fn applies_specific_and_wildcard_remote_path_mappings() {
        let mappings = vec![
            RemotePathMappingRule {
                host: "*".to_string(),
                remote_path: "/downloads".to_string(),
                local_path: "/mnt/dl".to_string(),
            },
            RemotePathMappingRule {
                host: "qbit.local".to_string(),
                remote_path: "/downloads".to_string(),
                local_path: "/mnt/qbit".to_string(),
            },
        ];

        assert_eq!(
            apply_remote_path_mappings(
                "http://qbit.local:8080",
                "1",
                "/downloads/Movie/file.mkv",
                &mappings
            ),
            "/mnt/qbit/Movie/file.mkv"
        );
        assert_eq!(
            apply_remote_path_mappings(
                "http://other.local:8080",
                "2",
                "/downloads/Movie/file.mkv",
                &mappings
            ),
            "/mnt/dl/Movie/file.mkv"
        );
    }

    #[test]
    fn remote_path_mapping_matches_client_supports_wildcard_host_hostport_id_and_url() {
        assert!(remote_path_mapping_matches_client("*", "http://qbit.local:8080", "1"));
        assert!(remote_path_mapping_matches_client("QBIT.LOCAL", "http://qbit.local:8080", "1"));
        assert!(remote_path_mapping_matches_client("qbit.local:8080", "http://qbit.local:8080", "1"));
        assert!(remote_path_mapping_matches_client("1", "http://qbit.local:8080", "1"));
        assert!(remote_path_mapping_matches_client(
            "http://qbit.local:8080",
            "http://qbit.local:8080",
            "1"
        ));
        assert!(!remote_path_mapping_matches_client(
            "other.local",
            "http://qbit.local:8080",
            "1"
        ));
        assert!(!remote_path_mapping_matches_client(
            "qbit.local:9091",
            "http://qbit.local:8080",
            "1"
        ));
    }
}
