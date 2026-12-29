//! Declarative download client capability flags, trait contract, and public DTOs.
//!
//! Owns `DownloadClient`, `ClientCapabilities`, `client_capabilities`, `client_protocol`,
//! `is_blackhole`, `supports_relocate`, `client_external_ids_match`, `is_fatal_tracker_error`,
//! and request/response DTOs. Does *not* perform HTTP or filesystem I/O (`downloads::mod`).
//! Invariants: `ClientConnection` zeroizes its `secret` on drop and redacts it in `Debug`;
//! 64↔40 hex truncation in `client_external_ids_match` applies exclusively to Torrent clients.

use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use zeroize::Zeroize;

use marquee_domain::{DownloadClientOptions, DownloadClientType, DownloadProtocol};

use crate::http::redact_url_secrets;

use super::blackhole;
use super::payload::starts_with_ascii_ci;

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
    /// True when `remove(_, true)` actually deletes downloaded payload files on disk/client.
    /// `false` for rTorrent (`d.erase` removes metadata only).
    pub supports_delete_files: bool,
    /// True when `remove(_, true)` removes completed payload files from disk directly via the
    /// client API. `false` for SABnzbd, NZBGet, and rTorrent where completed payloads remain on
    /// disk unless cleaned up locally by Marquee.
    pub remove_deletes_completed_files: bool,
    /// True when the client supports per-download seed ratio limits.
    pub supports_seed_ratio_limit: bool,
    /// True when the client supports per-download seed time limits.
    pub supports_seed_time_limit: bool,
    /// True when the client accepts tags/labels on `add`.
    pub supports_tags: bool,
    /// True when `list_files` returns individual file entries.
    pub supports_list_files: bool,
    /// True when `tracker_error` inspects tracker statuses for fatal rejections.
    pub supports_tracker_error: bool,
    /// True when `lookup_missing_ids` can query aged history records directly.
    pub supports_lookup_missing_ids: bool,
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
        supports_relocate: matches!(
            client_type,
            DownloadClientType::Qbittorrent
                | DownloadClientType::Transmission
                | DownloadClientType::Deluge
        ),
        supports_post_import_category: matches!(client_type, DownloadClientType::Qbittorrent),
        supports_delete_files: !matches!(client_type, DownloadClientType::Rtorrent),
        remove_deletes_completed_files: !matches!(
            client_type,
            DownloadClientType::Sabnzbd
                | DownloadClientType::Nzbget
                | DownloadClientType::Rtorrent
        ),
        supports_seed_ratio_limit: matches!(
            client_type,
            DownloadClientType::Qbittorrent
                | DownloadClientType::Transmission
                | DownloadClientType::Deluge
        ),
        supports_seed_time_limit: matches!(client_type, DownloadClientType::Qbittorrent),
        supports_tags: matches!(
            client_type,
            DownloadClientType::Qbittorrent | DownloadClientType::Transmission
        ),
        supports_list_files: matches!(
            client_type,
            DownloadClientType::Qbittorrent
                | DownloadClientType::Transmission
                | DownloadClientType::Deluge
                | DownloadClientType::Rtorrent
        ),
        supports_tracker_error: matches!(
            client_type,
            DownloadClientType::Qbittorrent
                | DownloadClientType::Transmission
                | DownloadClientType::Deluge
                | DownloadClientType::Rtorrent
        ),
        supports_lookup_missing_ids: matches!(
            client_type,
            DownloadClientType::Sabnzbd | DownloadClientType::Nzbget
        ),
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
/// <-> 40-char truncated infohash matching strictly for Torrent API clients.
pub fn client_external_ids_match(client_type: DownloadClientType, a: &str, b: &str) -> bool {
    let a = a.trim();
    let b = b.trim();
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a.eq_ignore_ascii_case(b) {
        return true;
    }
    let caps = client_capabilities(client_type);
    if caps.uses_fuzzy_external_id {
        return blackhole::matches_external_id(a, b);
    }
    if caps.protocol == DownloadProtocol::Torrent {
        return (is_hex_of_len(a, 64) && is_hex_of_len(b, 40) && a[..40].eq_ignore_ascii_case(b))
            || (is_hex_of_len(a, 40) && is_hex_of_len(b, 64) && b[..40].eq_ignore_ascii_case(a));
    }
    false
}

/// Returns true if the download client supports pre-import torrent relocation
/// (`seed_relocate_path`) via its remote API.
pub fn supports_relocate(client_type: DownloadClientType) -> bool {
    client_capabilities(client_type).supports_relocate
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
        "torrent has been trumped",
        "torrent is trumped",
        "trumped by",
        "release trumped",
        "torrent nuked",
        "torrent has been nuked",
        "torrent is nuked",
        "torrent does not exist",
        "torrent doesn't exist",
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

impl Drop for ClientConnection {
    fn drop(&mut self) {
        if let Some(ref mut s) = self.secret {
            s.zeroize();
        }
    }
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
            .field("options", &self.options)
            .field("is_recent", &self.is_recent)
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
    /// True when the client reports a shared root directory (e.g. qBittorrent `NoSubfolder` or
    /// `metaDL` where `content_path == save_path`) rather than an isolated torrent leaf path.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub output_path_is_shared_root: bool,
    /// Permanent fatal tracker rejection reported by all active trackers (e.g. unregistered,
    /// deleted, or trumped), independent of `status` so completed/seeding items keep `seeding`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fatal_tracker_error: Option<String>,
    /// True when the client reports active upload throughput (used internally to throttle
    /// per-torrent tracker RPC checks on busy private-tracker seeds).
    #[serde(default, skip_serializing)]
    #[schema(ignore)]
    pub is_actively_uploading: bool,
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
