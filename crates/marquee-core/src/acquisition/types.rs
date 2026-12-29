//! Data transfer views and input structs for download clients, indexers, Prowlarr, blocklist, and history.
//!
//! Owns `AcquisitionService` DTOs (`DownloadClientView`, `IndexerView`, `BlocklistEntryView`,
//! `ActivityHistoryView`, `QueueStatusView`, `ProwlarrConfigView`, and corresponding inputs).
//! Does *not* own grab DTOs (`acquisition::grab::types`) or search/CDH result types (`search/`, `cdh/`).
//! Invariant: view structs expose boolean `has_secret` / `has_api_key` flags rather than raw secrets.

use chrono::{DateTime, Utc};
use marquee_domain::{
    ActivityEventType, ActivityHistoryId, BlocklistId, DownloadClientId, DownloadClientOptions,
    DownloadClientType, DownloadProtocol, EpisodeId, FreeleechMode, IndexerId, IndexerProtocol,
    LibraryId, MediaItemId, MediaType, RemotePathMappingId, TagId, TrackedDownloadId,
    VersionTargetId,
};
use marquee_integrations::http::{redact_additional_params, redact_url_secrets};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone)]
pub struct SaveDownloadClientInput {
    pub name: String,
    pub client_type: DownloadClientType,
    pub base_url: String,
    pub username: Option<String>,
    pub secret: Option<String>,
    pub category_movies: Option<String>,
    pub category_tv: Option<String>,
    pub category_anime: Option<String>,
    pub priority: i32,
    pub enabled: bool,
    pub remove_completed: bool,
    pub remove_failed: bool,
    pub add_paused: bool,
    pub ignore_tls_errors: bool,
    pub seed_relocate_path: Option<String>,
    pub options: DownloadClientOptions,
    pub tag_ids: Vec<TagId>,
}

impl Drop for SaveDownloadClientInput {
    fn drop(&mut self) {
        if let Some(ref mut s) = self.secret {
            zeroize::Zeroize::zeroize(s);
        }
    }
}

impl std::fmt::Debug for SaveDownloadClientInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SaveDownloadClientInput")
            .field("name", &self.name)
            .field("client_type", &self.client_type)
            .field("base_url", &self.base_url)
            .field("username", &self.username)
            .field("secret", &self.secret.as_ref().map(|_| "[REDACTED]"))
            .field("category_movies", &self.category_movies)
            .field("category_tv", &self.category_tv)
            .field("category_anime", &self.category_anime)
            .field("priority", &self.priority)
            .field("enabled", &self.enabled)
            .field("remove_completed", &self.remove_completed)
            .field("remove_failed", &self.remove_failed)
            .field("add_paused", &self.add_paused)
            .field("ignore_tls_errors", &self.ignore_tls_errors)
            .field("seed_relocate_path", &self.seed_relocate_path)
            .field("options", &self.options)
            .field("tag_ids", &self.tag_ids)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DownloadClientView {
    pub id: DownloadClientId,
    pub name: String,
    pub client_type: DownloadClientType,
    pub protocol: DownloadProtocol,
    pub base_url: String,
    pub username: Option<String>,
    pub has_secret: bool,
    pub category_movies: String,
    pub category_tv: String,
    pub category_anime: String,
    pub priority: i32,
    pub enabled: bool,
    pub remove_completed: bool,
    pub remove_failed: bool,
    pub add_paused: bool,
    pub ignore_tls_errors: bool,
    pub seed_relocate_path: Option<String>,
    pub options: DownloadClientOptions,
    pub tag_ids: Vec<TagId>,
    pub source: String,
    pub last_error: Option<String>,
    pub last_checked_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct SaveRemotePathMappingInput {
    pub host: String,
    pub remote_path: String,
    pub local_path: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RemotePathMappingView {
    pub id: RemotePathMappingId,
    pub host: String,
    pub remote_path: String,
    pub local_path: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone)]
pub struct SaveIndexerInput {
    pub name: String,
    pub protocol: IndexerProtocol,
    pub base_url: String,
    pub api_key: Option<SecretString>,
    pub categories: Vec<i32>,
    pub enabled: bool,
    pub enable_rss: bool,
    pub enable_interactive_search: bool,
    pub enable_automatic_search: bool,
    pub priority: i32,
    pub rate_limit_per_min: i32,
    pub minimum_seeders: i32,
    pub use_proxy: bool,
    pub download_client_id: Option<DownloadClientId>,
    pub api_path: Option<String>,
    pub additional_params: Option<String>,
    pub retention_days: Option<i32>,
    pub allow_insecure_tls: bool,
    pub seed_ratio_limit: Option<f64>,
    pub seed_time_limit_mins: Option<i32>,
    pub season_pack_seed_time_mins: Option<i32>,
    pub freeleech_mode: FreeleechMode,
    pub skip_stalled_strikes: bool,
    pub tag_ids: Vec<TagId>,
}

impl std::fmt::Debug for SaveIndexerInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SaveIndexerInput")
            .field("name", &self.name)
            .field("protocol", &self.protocol)
            .field("base_url", &redact_url_secrets(&self.base_url))
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("categories", &self.categories)
            .field("enabled", &self.enabled)
            .field("enable_rss", &self.enable_rss)
            .field("enable_interactive_search", &self.enable_interactive_search)
            .field("enable_automatic_search", &self.enable_automatic_search)
            .field("priority", &self.priority)
            .field("rate_limit_per_min", &self.rate_limit_per_min)
            .field("minimum_seeders", &self.minimum_seeders)
            .field("use_proxy", &self.use_proxy)
            .field("download_client_id", &self.download_client_id)
            .field("api_path", &self.api_path)
            .field(
                "additional_params",
                &self
                    .additional_params
                    .as_deref()
                    .map(redact_additional_params),
            )
            .field("retention_days", &self.retention_days)
            .field("allow_insecure_tls", &self.allow_insecure_tls)
            .field("seed_ratio_limit", &self.seed_ratio_limit)
            .field("seed_time_limit_mins", &self.seed_time_limit_mins)
            .field("season_pack_seed_time_mins", &self.season_pack_seed_time_mins)
            .field("freeleech_mode", &self.freeleech_mode)
            .field("skip_stalled_strikes", &self.skip_stalled_strikes)
            .field("tag_ids", &self.tag_ids)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct IndexerView {
    pub id: IndexerId,
    pub name: String,
    pub protocol: IndexerProtocol,
    pub base_url: String,
    pub has_api_key: bool,
    pub categories: Vec<i32>,
    pub enabled: bool,
    pub enable_rss: bool,
    pub enable_interactive_search: bool,
    pub enable_automatic_search: bool,
    pub priority: i32,
    pub rate_limit_per_min: i32,
    pub minimum_seeders: i32,
    pub use_proxy: bool,
    pub download_client_id: Option<DownloadClientId>,
    pub api_path: String,
    pub additional_params: Option<String>,
    pub retention_days: Option<i32>,
    pub allow_insecure_tls: bool,
    pub total_queries: i64,
    pub total_failures: i64,
    pub consecutive_failures: i32,
    pub avg_response_ms: i32,
    pub last_error: Option<String>,
    pub backoff_until: Option<DateTime<Utc>>,
    pub last_checked_at: Option<DateTime<Utc>>,
    pub seed_ratio_limit: Option<f64>,
    pub seed_time_limit_mins: Option<i32>,
    pub season_pack_seed_time_mins: Option<i32>,
    pub freeleech_mode: FreeleechMode,
    pub skip_stalled_strikes: bool,
    pub tag_ids: Vec<TagId>,
    pub last_rss_guid: Option<String>,
    pub last_rss_pub_date: Option<DateTime<Utc>>,
    pub source: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BlocklistEntryView {
    pub id: BlocklistId,
    pub media_item_id: Option<MediaItemId>,
    pub episode_ids: Vec<EpisodeId>,
    pub indexer_name: Option<String>,
    pub protocol: DownloadProtocol,
    pub release_title: String,
    pub download_id: Option<String>,
    pub reason: String,
    pub created_at: DateTime<Utc>,
}

use crate::read_models::SortDirection;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityHistorySortKey {
    #[default]
    Date,
    SourceTitle,
    EventType,
    DownloadId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlocklistSortKey {
    #[default]
    Date,
    SourceTitle,
    Indexer,
    Protocol,
}

#[derive(Debug, Clone)]
pub struct BlocklistFilter {
    pub media_item_id: Option<MediaItemId>,
    pub library_id: Option<LibraryId>,
    pub media_types: Option<Vec<MediaType>>,
    pub protocols: Option<Vec<DownloadProtocol>>,
    pub sort_key: BlocklistSortKey,
    pub sort_direction: SortDirection,
}

impl Default for BlocklistFilter {
    fn default() -> Self {
        Self {
            media_item_id: None,
            library_id: None,
            media_types: None,
            protocols: None,
            sort_key: BlocklistSortKey::Date,
            sort_direction: SortDirection::Desc,
        }
    }
}

#[derive(Debug, Clone)]
pub struct AddBlocklistInput {
    pub media_item_id: Option<MediaItemId>,
    pub episode_ids: Vec<EpisodeId>,
    pub indexer_name: Option<String>,
    pub protocol: DownloadProtocol,
    pub release_title: String,
    pub download_id: Option<String>,
    pub reason: String,
}

fn default_sort_desc() -> SortDirection {
    SortDirection::Desc
}

#[derive(Debug, Clone, Deserialize)]
pub struct ActivityHistoryFilter {
    pub media_item_id: Option<MediaItemId>,
    pub version_target_id: Option<VersionTargetId>,
    pub episode_id: Option<EpisodeId>,
    #[serde(default)]
    pub episode_ids: Option<Vec<EpisodeId>>,
    pub event_type: Option<ActivityEventType>,
    #[serde(default)]
    pub event_types: Option<Vec<ActivityEventType>>,
    pub download_id: Option<String>,
    pub since: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
    #[serde(default)]
    pub library_id: Option<LibraryId>,
    #[serde(default)]
    pub media_types: Option<Vec<MediaType>>,
    #[serde(default)]
    pub sort_key: ActivityHistorySortKey,
    #[serde(default = "default_sort_desc")]
    pub sort_direction: SortDirection,
}

impl Default for ActivityHistoryFilter {
    fn default() -> Self {
        Self {
            media_item_id: None,
            version_target_id: None,
            episode_id: None,
            episode_ids: None,
            event_type: None,
            event_types: None,
            download_id: None,
            since: None,
            until: None,
            library_id: None,
            media_types: None,
            sort_key: ActivityHistorySortKey::Date,
            sort_direction: SortDirection::Desc,
        }
    }
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct QueueStatusView {
    pub total_count: usize,
    pub count: usize,
    pub unknown_count: usize,
    pub errors: bool,
    pub warnings: bool,
    pub unknown_errors: bool,
    pub unknown_warnings: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct MarkFailedResult {
    pub blocklisted: bool,
    pub blocklist_entry_id: Option<BlocklistId>,
    pub version_target_id: Option<VersionTargetId>,
    pub media_item_id: Option<MediaItemId>,
    pub release_title: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub episode_ids: Vec<EpisodeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season_number: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode_number: Option<i32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ActivityHistoryView {
    pub id: ActivityHistoryId,
    pub event_type: ActivityEventType,
    pub media_item_id: Option<MediaItemId>,
    pub version_target_id: Option<VersionTargetId>,
    pub episode_id: Option<EpisodeId>,
    pub episode_ids: Vec<EpisodeId>,
    pub tracked_download_id: Option<TrackedDownloadId>,
    pub source_title: String,
    pub quality: Option<String>,
    pub custom_format_score: Option<i32>,
    pub protocol: Option<DownloadProtocol>,
    pub indexer_name: Option<String>,
    pub download_client_name: Option<String>,
    pub details: Value,
    pub created_at: DateTime<Utc>,
}

pub(crate) const KEY_PROWLARR_CONFIG: &str = "prowlarr.config";
pub(crate) const KEY_PROWLARR_API_KEY: &str = "prowlarr.api_key";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub(crate) struct ProwlarrConfigStored {
    pub base_url: String,
    #[serde(default = "default_true_flag")]
    pub sync_indexers: bool,
    #[serde(default)]
    pub sync_download_clients: bool,
    #[serde(default)]
    pub tag_filter: String,
    #[serde(default)]
    pub last_synced_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub synced_indexer_ids: Vec<i64>,
    #[serde(default)]
    pub synced_download_client_ids: Vec<i64>,
}

fn default_true_flag() -> bool {
    true
}

#[derive(Debug, Clone, Serialize)]
pub struct ProwlarrConfigView {
    pub base_url: String,
    pub has_api_key: bool,
    pub sync_indexers: bool,
    pub sync_download_clients: bool,
    pub tag_filter: String,
    pub last_synced_at: Option<DateTime<Utc>>,
}

#[derive(Clone)]
pub struct SaveProwlarrConfigInput {
    pub base_url: String,
    pub api_key: Option<SecretString>,
    pub sync_indexers: bool,
    pub sync_download_clients: bool,
    pub tag_filter: String,
}

impl std::fmt::Debug for SaveProwlarrConfigInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SaveProwlarrConfigInput")
            .field("base_url", &redact_url_secrets(&self.base_url))
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("sync_indexers", &self.sync_indexers)
            .field("sync_download_clients", &self.sync_download_clients)
            .field("tag_filter", &self.tag_filter)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ProwlarrTestResult {
    pub ok: bool,
    pub app_name: Option<String>,
    pub version: Option<String>,
    pub indexer_count: usize,
    pub download_client_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProwlarrSyncSummary {
    pub indexers_created: usize,
    pub indexers_updated: usize,
    pub download_clients_created: usize,
    pub download_clients_updated: usize,
    pub warnings: Vec<String>,
}
