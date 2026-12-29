//! Download client adapter dispatcher (`HttpDownloadClient`), factory, and shared re-exports.
//!
//! Owns `HttpDownloadClient`, `build_download_client`, base-URL/payload/relocate boundary checks,
//! and instance-owned read-only `HttpResilience`. Does *not* own DTOs or capability declarations
//! (`downloads::types`), payload prefetching (`downloads::payload`), infohash parsing
//! (`downloads::infohash`), remote path mapping (`downloads::path_mapping`), or per-client quirks.
//! Invariants: validates download URLs, credentials, and SSRF pre-flights on HTTP clients; applies
//! bounded retry + circuit breaker exclusively to read-only RPCs (never add/remove/relocate).

pub mod blackhole;
pub mod deluge;
mod infohash;
pub mod nzbget;
mod path_mapping;
mod payload;
pub mod qbittorrent;
pub mod rtorrent;
pub mod sabnzbd;
pub mod transmission;
mod types;

use std::time::Duration;

use anyhow::{Result, bail};
use async_trait::async_trait;
use url::Url;

use marquee_domain::{DownloadClientType, DownloadProtocol};

use crate::http::{HttpClientFactory, reject_cloud_metadata_url, reject_url_credentials};
use crate::resilience::HttpResilience;

pub use self::infohash::{
    extract_magnet_infohash, extract_torrent_infohash, extract_torrent_name, normalize_infohash,
    validate_torrent_hash,
};
pub(crate) use self::path_mapping::join_safe_output_path;
pub use self::path_mapping::{
    RemotePathMappingRule, apply_remote_path_mappings, normalize_client_tags,
    remote_path_mapping_matches_client,
};
pub use self::payload::{
    ResolvedNzbPayload, ResolvedTorrentPayload, is_permanent_download_url_error,
    looks_like_nzb_xml, resolve_nzb_payload_with_proxy, resolve_torrent_payload,
    resolve_torrent_payload_with_proxy,
};
pub(crate) use self::payload::{
    sanitize_nzb_filename, sanitize_torrent_filename, starts_with_ascii_ci, validate_download_url,
};
pub use self::types::{
    AddDownloadRequest, AddDownloadResult, ClientCapabilities, ClientConnection, ClientTestResult,
    DownloadClient, QueueItem, TorrentFileEntry, client_capabilities, client_external_ids_match,
    client_protocol, is_blackhole, is_fatal_tracker_error, supports_relocate,
};

const MAX_SEED_RATIO_LIMIT: f64 = 10_000.0;
const MAX_SEED_TIME_LIMIT_MINS: i32 = 525_600;

fn default_read_resilience() -> HttpResilience {
    HttpResilience::with_retry_delays(Duration::from_millis(150), Duration::from_secs(1), 1)
        .with_circuit_breaker(5, Duration::from_secs(30))
}

#[derive(Clone)]
pub struct HttpDownloadClient {
    http_factory: HttpClientFactory,
    client_id: String,
    client_name: String,
    conn: ClientConnection,
    resilience: HttpResilience,
    blackhole_categories: Vec<String>,
}

impl std::fmt::Debug for HttpDownloadClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpDownloadClient")
            .field("client_id", &self.client_id)
            .field("client_name", &self.client_name)
            .field("conn", &self.conn)
            .finish_non_exhaustive()
    }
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
            resilience: default_read_resilience(),
            blackhole_categories: Vec::new(),
        }
    }

    pub fn with_categories(mut self, categories: Vec<String>) -> Self {
        self.blackhole_categories = categories;
        self
    }

    async fn client(&self) -> Result<reqwest::Client> {
        if !client_capabilities(self.conn.client_type).uses_local_filesystem {
            let trimmed = self.conn.base_url.trim();
            reject_cloud_metadata_url(trimmed)?;
            let parsed =
                Url::parse(trimmed).map_err(|_| anyhow::anyhow!("Invalid download client URL"))?;
            reject_url_credentials(&parsed)?;
            if parsed.query().is_some() || parsed.fragment().is_some() {
                bail!("Download client base URL must not contain query strings or fragments");
            }
        }
        self.http_factory
            .get_or_build_no_redirects(self.conn.ignore_tls_errors, None)
            .await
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
        let http = self.client().await?;
        match self.conn.client_type {
            DownloadClientType::Qbittorrent => {
                qbittorrent::test(&http, &self.http_factory, &self.conn, &self.resilience).await
            }
            DownloadClientType::Transmission => {
                transmission::test(&http, &self.http_factory, &self.conn, &self.resilience).await
            }
            DownloadClientType::Deluge => {
                deluge::test(&http, &self.http_factory, &self.conn, &self.resilience).await
            }
            DownloadClientType::Rtorrent => {
                rtorrent::test(&http, &self.conn, &self.resilience).await
            }
            DownloadClientType::Sabnzbd => {
                sabnzbd::test(&http, &self.conn, &self.resilience).await
            }
            DownloadClientType::Nzbget => nzbget::test(&http, &self.conn, &self.resilience).await,
            DownloadClientType::TorrentBlackhole | DownloadClientType::UsenetBlackhole => {
                blackhole::test(&self.conn).await
            }
        }
    }

    async fn list_queue(&self) -> Result<Vec<QueueItem>> {
        if is_blackhole(self.conn.client_type) {
            return blackhole::fetch_queue_with_categories(
                &self.conn,
                &self.client_id,
                &self.client_name,
                &self.blackhole_categories,
            )
            .await;
        }
        let http = self.client().await?;
        match self.conn.client_type {
            DownloadClientType::Qbittorrent => {
                qbittorrent::fetch_queue(
                    &http,
                    &self.http_factory,
                    &self.conn,
                    &self.resilience,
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
                    &self.resilience,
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
                    &self.resilience,
                    &self.client_id,
                    &self.client_name,
                )
                .await
            }
            DownloadClientType::Rtorrent => {
                rtorrent::fetch_queue(
                    &http,
                    &self.conn,
                    &self.resilience,
                    &self.client_id,
                    &self.client_name,
                )
                .await
            }
            DownloadClientType::Sabnzbd => {
                sabnzbd::fetch_queue(
                    &http,
                    &self.conn,
                    &self.resilience,
                    &self.client_id,
                    &self.client_name,
                )
                .await
            }
            DownloadClientType::Nzbget => {
                nzbget::fetch_queue(
                    &http,
                    &self.conn,
                    &self.resilience,
                    &self.client_id,
                    &self.client_name,
                )
                .await
            }
            DownloadClientType::TorrentBlackhole | DownloadClientType::UsenetBlackhole => {
                blackhole::fetch_queue_with_categories(
                    &self.conn,
                    &self.client_id,
                    &self.client_name,
                    &self.blackhole_categories,
                )
                .await
            }
        }
    }

    async fn add(&self, req: &AddDownloadRequest) -> Result<AddDownloadResult> {
        let protocol = client_protocol(self.conn.client_type);
        let has_matching_bytes = match protocol {
            DownloadProtocol::Torrent => req.torrent_bytes.is_some(),
            DownloadProtocol::Usenet => req.nzb_bytes.is_some(),
        };
        if !has_matching_bytes {
            let allow_magnet = protocol == DownloadProtocol::Torrent;
            validate_download_url(&req.download_url, allow_magnet)?;
        }
        let http = if is_blackhole(self.conn.client_type) {
            self.http_factory
                .get_or_build_no_redirects(self.conn.ignore_tls_errors, None)
                .await?
        } else {
            self.client().await?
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
                blackhole::add_download(&self.http_factory, &self.conn, req).await?
            }
        };
        Ok(AddDownloadResult { external_id })
    }

    async fn remove(&self, external_id: &str, delete_files: bool) -> Result<()> {
        if is_blackhole(self.conn.client_type) {
            return blackhole::remove_download_with_categories(
                &self.conn,
                external_id,
                delete_files,
                &self.blackhole_categories,
            )
            .await;
        }
        let http = self.client().await?;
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
        let http = self.client().await?;
        match self.conn.client_type {
            DownloadClientType::Qbittorrent => {
                qbittorrent::fetch_torrent_files(
                    &http,
                    &self.http_factory,
                    &self.conn,
                    &self.resilience,
                    external_id,
                )
                .await
            }
            DownloadClientType::Transmission => {
                transmission::fetch_torrent_files(
                    &http,
                    &self.http_factory,
                    &self.conn,
                    &self.resilience,
                    external_id,
                )
                .await
            }
            DownloadClientType::Deluge => {
                deluge::fetch_torrent_files(
                    &http,
                    &self.http_factory,
                    &self.conn,
                    &self.resilience,
                    external_id,
                )
                .await
            }
            DownloadClientType::Rtorrent => {
                rtorrent::fetch_torrent_files(&http, &self.conn, &self.resilience, external_id)
                    .await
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
        let clean_target = target_path.trim();
        if clean_target.is_empty() || clean_target.chars().any(char::is_control) {
            bail!("Relocate target path must be non-empty and free of control characters");
        }
        let http = self.client().await?;
        match self.conn.client_type {
            DownloadClientType::Qbittorrent => {
                qbittorrent::relocate_download(
                    &http,
                    &self.http_factory,
                    &self.conn,
                    external_id,
                    clean_target,
                )
                .await
            }
            DownloadClientType::Transmission => {
                transmission::relocate_download(
                    &http,
                    &self.http_factory,
                    &self.conn,
                    external_id,
                    clean_target,
                )
                .await
            }
            DownloadClientType::Deluge => {
                deluge::relocate_download(
                    &http,
                    &self.http_factory,
                    &self.conn,
                    external_id,
                    clean_target,
                )
                .await
            }
            DownloadClientType::Rtorrent => {
                rtorrent::relocate_download(&http, &self.conn, external_id, clean_target).await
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
        let ratio = ratio
            .filter(|r| r.is_finite() && *r >= 0.0)
            .map(|r| r.min(MAX_SEED_RATIO_LIMIT));
        let mins = mins
            .filter(|&m| m >= 0)
            .map(|m| m.min(MAX_SEED_TIME_LIMIT_MINS));
        if ratio.is_none() && mins.is_none() {
            return Ok(());
        }
        if is_blackhole(self.conn.client_type) {
            return Ok(());
        }
        let http = self.client().await?;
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

    async fn set_category(&self, external_id: &str, category: &str) -> Result<()> {
        if category.trim().is_empty() {
            return Ok(());
        }
        match self.conn.client_type {
            DownloadClientType::Qbittorrent => {
                let http = self.client().await?;
                qbittorrent::set_category(
                    &http,
                    &self.http_factory,
                    &self.conn,
                    external_id,
                    category.trim(),
                )
                .await
            }
            _ => Ok(()),
        }
    }

    async fn lookup_missing_ids(&self, external_ids: &[String]) -> Result<Vec<QueueItem>> {
        if external_ids.is_empty() {
            return Ok(Vec::new());
        }
        match self.conn.client_type {
            DownloadClientType::Sabnzbd => {
                let http = self.client().await?;
                sabnzbd::fetch_history_by_ids(
                    &http,
                    &self.conn,
                    &self.resilience,
                    &self.client_id,
                    &self.client_name,
                    external_ids,
                )
                .await
            }
            DownloadClientType::Nzbget => {
                let http = self.client().await?;
                nzbget::fetch_history_by_ids(
                    &http,
                    &self.conn,
                    &self.resilience,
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
                let http = self.client().await?;
                qbittorrent::fetch_fatal_tracker_error(
                    &http,
                    &self.http_factory,
                    &self.conn,
                    &self.resilience,
                    external_id,
                )
                .await
            }
            DownloadClientType::Transmission => {
                let http = self.client().await?;
                transmission::fetch_fatal_tracker_error(
                    &http,
                    &self.http_factory,
                    &self.conn,
                    &self.resilience,
                    external_id,
                )
                .await
            }
            DownloadClientType::Deluge => {
                let http = self.client().await?;
                deluge::fetch_fatal_tracker_error(
                    &http,
                    &self.http_factory,
                    &self.conn,
                    &self.resilience,
                    external_id,
                )
                .await
            }
            DownloadClientType::Rtorrent => {
                let http = self.client().await?;
                rtorrent::fetch_fatal_tracker_error(
                    &http,
                    &self.conn,
                    &self.resilience,
                    external_id,
                )
                .await
            }
            _ => Ok(None),
        }
    }
}

/// Returns `true` when an error from `DownloadClient::add` indicates an ambiguous post-send
/// transport failure (read timeout, body reset, or pre-header socket close after dispatch)
/// rather than a deterministic rejection (connect/DNS/builder/redirect/HTTP status error).
pub fn is_ambiguous_download_add_error(err: &anyhow::Error) -> bool {
    for cause in err.chain() {
        if let Some(req_err) = cause.downcast_ref::<reqwest::Error>() {
            if req_err.is_connect()
                || req_err.is_builder()
                || req_err.is_redirect()
                || req_err.is_status()
            {
                return false;
            }
            if req_err.is_timeout() || req_err.is_body() || req_err.is_decode() {
                return true;
            }
            if req_err.is_request() {
                let lower = req_err.to_string().to_ascii_lowercase();
                if lower.contains("incomplete message")
                    || lower.contains("connection closed before message completed")
                    || lower.contains("connection reset")
                    || lower.contains("unexpected eof")
                {
                    return true;
                }
            }
        }
        if let Some(io_err) = cause.downcast_ref::<std::io::Error>()
            && matches!(
                io_err.kind(),
                std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::UnexpectedEof
                    | std::io::ErrorKind::TimedOut
            )
        {
            return true;
        }
    }
    let lower = format!("{err:#}").to_ascii_lowercase();
    lower.contains("incomplete message")
        || lower.contains("connection closed before message completed")
}
