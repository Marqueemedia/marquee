//! Pluggable Media Server target framework (Plex, Jellyfin, Emby, Silo).
//!
//! Owns the [`MediaServerClient`] trait, declarative [`MediaServerCapabilities`] +
//! [`media_server_capabilities`], shared [`MediaServerContext`] / [`MediaServerSectionCache`],
//! path mapping translation ([`apply_path_mappings`]), and the [`build_media_server_client`]
//! factory. Each concrete server target lives in its own dedicated module (`plex/`, `jellyfin.rs`,
//! `silo.rs`).
//! Does *not* own DB persistence, outbox dispatch, or secret encryption (`marquee-core::media_servers`).

pub mod jellyfin;
pub mod plex;
pub mod silo;

pub use plex::cloud as plex_discovery;
pub use plex::watchlist as plex_watchlist;

use std::time::Duration;

use anyhow::Result;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use moka::future::Cache;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use marquee_domain::MediaServerType;

use crate::http::{HttpClientFactory, redact_url_secrets};

pub use jellyfin::{
    JellyfinAuthClient, JellyfinAuthError, JellyfinAuthenticatedUser, JellyfinDirectoryUser,
    JellyfinMediaServerClient, JellyfinPublicInfo, mediabrowser_auth_header,
};
pub use plex::PlexMediaServerClient;
pub use plex::cloud::{
    DEFAULT_PLEX_TV_BASE_URL, DiscoveredPlexConnection, DiscoveredPlexServer, DiscoveredPlexUser,
    PlexDiscoveryPinError, PlexDiscoveryPollResponse, PlexDiscoveryStore, PlexPinCreated,
    PlexPinResponse, PlexTvClient, PlexTvError, PlexUserProfile,
};
pub use plex::watchlist::{
    DEFAULT_PLEX_DISCOVER_BASE_URL, PlexWatchlistClient, PlexWatchlistEntry, PlexWatchlistError,
    PlexWatchlistFetchResult, PlexWatchlistGuids, parse_plex_guid_strings,
};
pub use silo::SiloMediaServerClient;

const DEFAULT_SECTIONS_TTL: Duration = Duration::from_secs(60);
const DEFAULT_FULL_SCAN_COOLDOWN: Duration = Duration::from_secs(300);
const FALLBACK_CLIENT_ID: &str = "marquee-media-server";

/// Declarative per-provider capabilities mirroring [`crate::downloads::ClientCapabilities`].
/// Core orchestrators and UI descriptors branch on these flags instead of provider variants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MediaServerCapabilities {
    pub targeted_path_refresh: bool,
    pub delete_event_aware: bool,
    pub async_refresh_jobs: bool,
    pub supports_pin_discovery: bool,
    pub supports_user_directory: bool,
    pub supports_credential_auth: bool,
    pub supports_watch_activity: bool,
    pub default_port: u16,
}

/// Returns the static declarative capabilities for a given [`MediaServerType`].
pub const fn media_server_capabilities(server_type: MediaServerType) -> MediaServerCapabilities {
    match server_type {
        MediaServerType::Plex => MediaServerCapabilities {
            targeted_path_refresh: true,
            delete_event_aware: true,
            async_refresh_jobs: false,
            supports_pin_discovery: true,
            supports_user_directory: true,
            supports_credential_auth: false,
            supports_watch_activity: true,
            default_port: 32400,
        },
        MediaServerType::Jellyfin | MediaServerType::Emby => MediaServerCapabilities {
            targeted_path_refresh: true,
            delete_event_aware: true,
            async_refresh_jobs: false,
            supports_pin_discovery: false,
            supports_user_directory: true,
            supports_credential_auth: true,
            supports_watch_activity: true,
            default_port: 8096,
        },
        MediaServerType::Silo => MediaServerCapabilities {
            targeted_path_refresh: true,
            delete_event_aware: false,
            async_refresh_jobs: true,
            supports_pin_discovery: false,
            supports_user_directory: false,
            supports_credential_auth: false,
            supports_watch_activity: true,
            default_port: 8090,
        },
    }
}

/// Instance-owned short-TTL cache for discovered remote library sections/roots (Plex `/library/sections`,
/// Silo `/api/v2/libraries/roots`) and full-scan fallback rate-limiting (zero process-global `OnceLock`).
#[derive(Clone)]
pub struct MediaServerSectionCache {
    sections: Cache<String, Vec<RemoteLibraryInfo>>,
    full_scan_cooldown: Cache<String, ()>,
}

/// Backwards-compatible alias for [`MediaServerSectionCache`].
pub type PlexSectionCache = MediaServerSectionCache;

impl Default for MediaServerSectionCache {
    fn default() -> Self {
        Self::new()
    }
}

impl MediaServerSectionCache {
    pub fn new() -> Self {
        Self::with_ttls(DEFAULT_SECTIONS_TTL, DEFAULT_FULL_SCAN_COOLDOWN)
    }

    pub fn with_ttls(sections_ttl: Duration, full_scan_cooldown_ttl: Duration) -> Self {
        Self {
            sections: Cache::builder()
                .max_capacity(256)
                .time_to_live(sections_ttl)
                .build(),
            full_scan_cooldown: Cache::builder()
                .max_capacity(256)
                .time_to_live(full_scan_cooldown_ttl)
                .build(),
        }
    }

    fn normalize_key(base_url: &str) -> String {
        base_url.trim().trim_end_matches('/').to_ascii_lowercase()
    }

    pub async fn invalidate(&self, base_url: &str) {
        let key = Self::normalize_key(base_url);
        self.sections.invalidate(&key).await;
        self.full_scan_cooldown.invalidate(&key).await;
    }

    pub async fn get_sections(&self, base_url: &str) -> Option<Vec<RemoteLibraryInfo>> {
        self.sections.get(&Self::normalize_key(base_url)).await
    }

    pub async fn put_sections(&self, base_url: &str, sections: Vec<RemoteLibraryInfo>) {
        self.sections
            .insert(Self::normalize_key(base_url), sections)
            .await;
    }

    /// Atomically returns `true` if a full-scan fallback is permitted (and records the cooldown
    /// window), or `false` if one already ran within the cooldown window.
    pub async fn try_acquire_full_scan_fallback(&self, base_url: &str) -> bool {
        use moka::ops::compute::Op;
        let key = Self::normalize_key(base_url);
        let result = self
            .full_scan_cooldown
            .entry(key)
            .and_compute_with(|maybe_entry| async move {
                if maybe_entry.is_some() {
                    Op::Nop
                } else {
                    Op::Put(())
                }
            })
            .await;
        // `and_compute_with` returns `Put` when freshly inserted, `Unchanged` when already present.
        matches!(result, moka::ops::compute::CompResult::Inserted(_))
    }

    /// Clears the full-scan fallback cooldown window after a failed HTTP refresh attempt so the
    /// next delivery can retry promptly.
    pub async fn clear_full_scan_fallback(&self, base_url: &str) {
        self.full_scan_cooldown
            .invalidate(&Self::normalize_key(base_url))
            .await;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum MediaServerEvent {
    Import,
    Upgrade,
    Rename,
    Delete,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct PathMapping {
    pub local_prefix: String,
    pub remote_prefix: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct RemoteLibraryInfo {
    pub id: String,
    pub name: String,
    pub media_type: String,
    pub locations: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct MediaServerTestResult {
    pub server_name: String,
    pub server_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
    pub libraries: Vec<RemoteLibraryInfo>,
}

/// Normalized watch-activity observation returned by [`MediaServerClient::fetch_watch_activity`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchActivityItem {
    pub external_account_key: String,
    /// `"movie"` or `"episode"`.
    pub media_type: String,
    pub tmdb_id: Option<i32>,
    pub tvdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    pub play_count: i32,
    pub in_progress: bool,
    pub last_watched_at: Option<DateTime<Utc>>,
}

/// Bounded page of watch-activity records plus cursor metadata for incremental sync.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchActivityPage {
    pub items: Vec<WatchActivityItem>,
    pub max_history_epoch: Option<i64>,
    pub did_full_reconcile: bool,
    pub truncated: bool,
}

/// Active playback stream reported by [`MediaServerClient::fetch_active_sessions`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveSessionItem {
    pub external_account_key: Option<String>,
    /// `"movie"` or `"episode"`.
    pub media_type: String,
    pub tmdb_id: Option<i32>,
    pub tvdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
}

/// Shared instance-owned runtime context passed into [`build_media_server_client`].
#[derive(Clone)]
pub struct MediaServerContext {
    pub http: HttpClientFactory,
    pub instance_client_id: String,
    pub section_cache: Option<MediaServerSectionCache>,
}

impl MediaServerContext {
    pub fn new(http: HttpClientFactory, instance_client_id: impl Into<String>) -> Self {
        let id = instance_client_id.into();
        let effective = if id.trim().is_empty() {
            FALLBACK_CLIENT_ID.to_string()
        } else {
            id
        };
        Self {
            http,
            instance_client_id: effective,
            section_cache: None,
        }
    }

    pub fn with_section_cache(mut self, cache: MediaServerSectionCache) -> Self {
        self.section_cache = Some(cache);
        self
    }
}

/// Per-server connection configuration passed into [`build_media_server_client`].
#[derive(Clone)]
pub struct MediaServerConfig {
    pub server_type: MediaServerType,
    pub base_url: String,
    pub api_token: SecretString,
    pub allow_insecure_tls: bool,
    pub path_mappings: Vec<PathMapping>,
}

impl std::fmt::Debug for MediaServerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MediaServerConfig")
            .field("server_type", &self.server_type)
            .field("base_url", &redact_url_secrets(&self.base_url))
            .field("api_token", &"[REDACTED]")
            .field("allow_insecure_tls", &self.allow_insecure_tls)
            .field("path_mappings", &self.path_mappings)
            .finish()
    }
}

#[async_trait]
pub trait MediaServerClient: Send + Sync {
    async fn test(&self) -> Result<MediaServerTestResult>;
    async fn refresh_path(&self, path: &str, event: MediaServerEvent) -> Result<String>;
    async fn refresh_all(&self) -> Result<String>;
    async fn fetch_watch_activity(
        &self,
        _watermark_epoch: Option<i64>,
        _include_full_reconcile: bool,
    ) -> Result<WatchActivityPage> {
        Ok(WatchActivityPage::default())
    }
    async fn fetch_active_sessions(&self) -> Result<Vec<ActiveSessionItem>> {
        Ok(Vec::new())
    }
}

/// Single factory instantiating the target [`MediaServerClient`] for `config.server_type`.
pub fn build_media_server_client(
    config: MediaServerConfig,
    ctx: MediaServerContext,
) -> Box<dyn MediaServerClient> {
    match config.server_type {
        MediaServerType::Plex => Box::new(PlexMediaServerClient::new(config, ctx)),
        MediaServerType::Jellyfin | MediaServerType::Emby => {
            Box::new(JellyfinMediaServerClient::new(config, ctx))
        }
        MediaServerType::Silo => Box::new(SiloMediaServerClient::new(config, ctx)),
    }
}

/// Convenience struct wrapper delegating to [`build_media_server_client`].
#[derive(Clone)]
pub struct HttpMediaServerClient {
    pub http: HttpClientFactory,
    pub server_type: MediaServerType,
    pub base_url: String,
    pub api_token: SecretString,
    pub allow_insecure_tls: bool,
    pub path_mappings: Vec<PathMapping>,
}

impl std::fmt::Debug for HttpMediaServerClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpMediaServerClient")
            .field("server_type", &self.server_type)
            .field("base_url", &redact_url_secrets(&self.base_url))
            .field("api_token", &"[REDACTED]")
            .field("allow_insecure_tls", &self.allow_insecure_tls)
            .field("path_mappings", &self.path_mappings)
            .finish()
    }
}

impl HttpMediaServerClient {
    fn to_client(&self) -> Box<dyn MediaServerClient> {
        build_media_server_client(
            MediaServerConfig {
                server_type: self.server_type,
                base_url: self.base_url.clone(),
                api_token: self.api_token.clone(),
                allow_insecure_tls: self.allow_insecure_tls,
                path_mappings: self.path_mappings.clone(),
            },
            MediaServerContext::new(self.http.clone(), FALLBACK_CLIENT_ID),
        )
    }
}

#[async_trait]
impl MediaServerClient for HttpMediaServerClient {
    async fn test(&self) -> Result<MediaServerTestResult> {
        self.to_client().test().await
    }

    async fn refresh_path(&self, path: &str, event: MediaServerEvent) -> Result<String> {
        self.to_client().refresh_path(path, event).await
    }

    async fn refresh_all(&self) -> Result<String> {
        self.to_client().refresh_all().await
    }

    async fn fetch_watch_activity(
        &self,
        watermark_epoch: Option<i64>,
        include_full_reconcile: bool,
    ) -> Result<WatchActivityPage> {
        self.to_client()
            .fetch_watch_activity(watermark_epoch, include_full_reconcile)
            .await
    }

    async fn fetch_active_sessions(&self) -> Result<Vec<ActiveSessionItem>> {
        self.to_client().fetch_active_sessions().await
    }
}

/// Translate a local Marquee filesystem path to the media server's remote mount path
/// using longest-prefix matching (with case-insensitive Windows drive letters).
pub fn apply_path_mappings(local_path: &str, mappings: &[PathMapping]) -> String {
    let normalized = local_path.replace('\\', "/");
    let is_windows_drive = |s: &str| {
        s.len() >= 2 && s.as_bytes()[0].is_ascii_alphabetic() && s.as_bytes()[1] == b':'
    };
    let norm_cmp = if is_windows_drive(&normalized) {
        let mut s = normalized.clone();
        s[..1].make_ascii_lowercase();
        s
    } else {
        normalized.clone()
    };
    let mut best: Option<(&PathMapping, usize, usize)> = None;

    for mapping in mappings {
        let lp = mapping.local_prefix.trim().replace('\\', "/");
        if lp.is_empty() {
            continue;
        }
        let lp_cmp = if is_windows_drive(&lp) {
            let mut s = lp.clone();
            s[..1].make_ascii_lowercase();
            s
        } else {
            lp.clone()
        };
        let (matched, score_len, strip_len) = if lp_cmp == "/" {
            (norm_cmp.starts_with('/'), 1usize, 0usize)
        } else {
            let lp_trimmed = lp_cmp.trim_end_matches('/');
            if lp_trimmed.is_empty() {
                (false, 0, 0)
            } else {
                let is_match =
                    norm_cmp == lp_trimmed || norm_cmp.starts_with(&format!("{lp_trimmed}/"));
                (is_match, lp_trimmed.len(), lp_trimmed.len())
            }
        };
        if matched && best.is_none_or(|(_, len, _)| score_len > len) {
            best = Some((mapping, score_len, strip_len));
        }
    }

    if let Some((mapping, _, strip_len)) = best {
        let raw_rp = mapping.remote_prefix.trim();
        let use_backslash = raw_rp.contains('\\');
        let rp = raw_rp
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_string();
        let rest = &normalized[strip_len..];
        let joined = if rp.is_empty() && rest.is_empty() {
            "/".to_string()
        } else if rest.is_empty() || rest.starts_with('/') {
            format!("{rp}{rest}")
        } else {
            format!("{rp}/{rest}")
        };
        if use_backslash {
            joined.replace('/', "\\")
        } else {
            joined
        }
    } else {
        normalized
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn longest_prefix_path_mapping_wins() {
        let mappings = vec![
            PathMapping {
                local_prefix: "/data".to_string(),
                remote_prefix: "/media".to_string(),
            },
            PathMapping {
                local_prefix: "/data/movies/4k".to_string(),
                remote_prefix: "/mnt/uhd".to_string(),
            },
        ];

        assert_eq!(
            apply_path_mappings("/data/movies/4k/Dune/Dune.mkv", &mappings),
            "/mnt/uhd/Dune/Dune.mkv"
        );
        assert_eq!(
            apply_path_mappings("/data/tv/Breaking Bad/ep.mkv", &mappings),
            "/media/tv/Breaking Bad/ep.mkv"
        );
        assert_eq!(
            apply_path_mappings("/other/path/file.mkv", &mappings),
            "/other/path/file.mkv"
        );
        assert_eq!(
            apply_path_mappings(
                "/data",
                &[PathMapping {
                    local_prefix: "/data".to_string(),
                    remote_prefix: "/".to_string(),
                }]
            ),
            "/"
        );
    }

    #[test]
    fn capabilities_reflect_each_target_accurately() {
        let plex = media_server_capabilities(MediaServerType::Plex);
        assert!(plex.supports_pin_discovery);
        assert_eq!(plex.default_port, 32400);

        let jf = media_server_capabilities(MediaServerType::Jellyfin);
        assert!(jf.supports_credential_auth);
        assert_eq!(jf.default_port, 8096);

        let silo = media_server_capabilities(MediaServerType::Silo);
        assert!(silo.async_refresh_jobs);
        assert!(silo.targeted_path_refresh);
        assert!(!silo.supports_pin_discovery);
        assert_eq!(silo.default_port, 8090);
    }

    #[tokio::test]
    async fn section_cache_caches_sections_and_rate_limits_full_scan_fallback() {
        let cache =
            MediaServerSectionCache::with_ttls(Duration::from_secs(60), Duration::from_millis(80));
        let base = "http://plex.local:32400/";

        assert!(cache.get_sections(base).await.is_none());
        cache
            .put_sections(
                base,
                vec![RemoteLibraryInfo {
                    id: "1".to_string(),
                    name: "Movies".to_string(),
                    media_type: "movie".to_string(),
                    locations: vec!["/media/movies".to_string()],
                }],
            )
            .await;
        assert_eq!(cache.get_sections("http://plex.local:32400").await.unwrap().len(), 1);
        assert!(cache.try_acquire_full_scan_fallback(base).await);
        assert!(!cache.try_acquire_full_scan_fallback(base).await);
        cache.invalidate(base).await;
        assert!(cache.get_sections(base).await.is_none());
        assert!(cache.try_acquire_full_scan_fallback(base).await);
    }
}
