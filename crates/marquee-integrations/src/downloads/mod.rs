//! Download client contract (`DownloadClient`), `HttpDownloadClient` dispatcher, and capability policies.
//!
//! Owns the `DownloadClient` trait, `HttpDownloadClient` adapter dispatch, `ClientCapabilities`,
//! `client_external_ids_match`, and public DTOs (`ClientConnection`, `AddDownloadRequest`,
//! `QueueItem`). Does *not* own torrent/NZB payload prefetching (`downloads::payload`), bencode/
//! magnet infohash parsing (`downloads::infohash`), remote path mapping (`downloads::path_mapping`),
//! or per-client API quirks (see `qbittorrent`, `sabnzbd`, `nzbget`, `transmission`, `deluge`,
//! `rtorrent`, `blackhole`).
//! Invariants: validates download URLs and blocks cloud-metadata SSRF on HTTP clients; secrets
//! are redacted in `Debug` output.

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

use anyhow::{Result, bail};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use marquee_domain::{DownloadClientOptions, DownloadClientType, DownloadProtocol};

use crate::http::{HttpClientFactory, redact_url_secrets, reject_cloud_metadata_url};

pub use self::infohash::{extract_magnet_infohash, extract_torrent_infohash};
pub(crate) use self::infohash::normalize_infohash;
pub use self::path_mapping::{
    RemotePathMappingRule, apply_remote_path_mappings, normalize_client_tags,
    remote_path_mapping_matches_client,
};
pub use self::payload::{
    ResolvedNzbPayload, ResolvedTorrentPayload, looks_like_nzb_xml, resolve_nzb_payload_with_proxy,
    resolve_torrent_payload, resolve_torrent_payload_with_proxy,
};
pub(crate) use self::payload::{starts_with_ascii_ci, validate_download_url};

/// Declarative capability flags for a `DownloadClientType`, allowing `marquee-core` orchestrators
/// to check policy/behavior without branching on specific client variants (such as Blackhole).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientCapabilities {
    pub protocol: DownloadProtocol,
    /// True for filesystem-backed clients (Blackhole) whose `base_url` is a local watch directory
    /// rather than an HTTP endpoint.
    pub uses_local_filesystem: bool,
    /// True when `test()` performs a local filesystem write probe that must be blocked in
    /// Read-Only Safe Mode.
    pub test_writes_to_disk: bool,
    /// True when the client supports post-import torrent relocation (`seed_relocate_path`) via API.
    pub supports_relocate: bool,
    /// True when the client supports changing a torrent's category post-import via API.
    pub supports_post_import_category: bool,
    /// True when external IDs may match by stem/suffix across watch and completed directories.
    pub uses_fuzzy_external_id: bool,
    /// Grace period (in seconds) before a tracked download missing from the client's queue is
    /// considered removed. Filesystem-backed Blackhole clients use a longer window (7 days)
    /// because external tools may take time to pick up watch files and produce completed output.
    pub vanish_grace_seconds: i64,
}

/// Returns the declarative `ClientCapabilities` for `client_type`.
pub fn client_capabilities(client_type: DownloadClientType) -> ClientCapabilities {
    let uses_local_fs = is_blackhole(client_type);
    ClientCapabilities {
        protocol: client_protocol(client_type),
        uses_local_filesystem: uses_local_fs,
        test_writes_to_disk: uses_local_fs,
        supports_relocate: supports_relocate(client_type),
        supports_post_import_category: matches!(client_type, DownloadClientType::Qbittorrent),
        uses_fuzzy_external_id: uses_local_fs,
        vanish_grace_seconds: if uses_local_fs { 7 * 86_400 } else { 300 },
    }
}

/// Returns the `DownloadProtocol` (`Torrent` or `Usenet`) handled by `client_type`.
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

/// Returns `true` if `client_type` is a filesystem-backed Blackhole client.
pub fn is_blackhole(client_type: DownloadClientType) -> bool {
    matches!(
        client_type,
        DownloadClientType::TorrentBlackhole | DownloadClientType::UsenetBlackhole
    )
}

fn is_hex_of_len(s: &str, expected_len: usize) -> bool {
    s.len() == expected_len && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Returns `true` if `a` and `b` refer to the same download on `client_type`.
///
/// Uses case-insensitive exact matching for all clients, stem/video-extension fuzzy matching
/// when `uses_fuzzy_external_id` is enabled (Blackhole), and BitTorrent v2 SHA-256 (64-char hex)
/// <-> 40-char truncated infohash matching for API clients.
pub fn client_external_ids_match(client_type: DownloadClientType, a: &str, b: &str) -> bool {
    let a = a.trim();
    let b = b.trim();
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a.eq_ignore_ascii_case(b) {
        return true;
    }
    if client_capabilities(client_type).uses_fuzzy_external_id {
        return blackhole::matches_external_id(a, b);
    }
    // BitTorrent v2 SHA-256 (64-char hex) <-> 40-char truncated torrent ID matching.
    (is_hex_of_len(a, 64) && is_hex_of_len(b, 40) && a[..40].eq_ignore_ascii_case(b))
        || (is_hex_of_len(a, 40) && is_hex_of_len(b, 64) && b[..40].eq_ignore_ascii_case(a))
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
    /// Per-client advanced behavior options (sequential download, content layout, priorities, etc.).
    pub options: DownloadClientOptions,
    /// Whether the release is considered "recent" for Usenet age-based priority selection.
    pub is_recent: Option<bool>,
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

/// Async integration contract implemented by all download client adapters via `HttpDownloadClient`.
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
    /// Update a download's category post-import when supported by the client.
    async fn set_category(&self, _external_id: &str, _category: &str) -> Result<()> {
        Ok(())
    }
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
        if !client_capabilities(self.conn.client_type).uses_local_filesystem {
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
            let allow_magnet = client_protocol(self.conn.client_type) == DownloadProtocol::Torrent;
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

    async fn set_category(&self, external_id: &str, category: &str) -> Result<()> {
        if category.trim().is_empty() {
            return Ok(());
        }
        match self.conn.client_type {
            DownloadClientType::Qbittorrent => {
                let http = self.client()?;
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
        assert!(remote_path_mapping_matches_client(
            "*",
            "http://qbit.local:8080",
            "1"
        ));
        assert!(remote_path_mapping_matches_client(
            "QBIT.LOCAL",
            "http://qbit.local:8080",
            "1"
        ));
        assert!(remote_path_mapping_matches_client(
            "qbit.local:8080",
            "http://qbit.local:8080",
            "1"
        ));
        assert!(remote_path_mapping_matches_client(
            "1",
            "http://qbit.local:8080",
            "1"
        ));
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
