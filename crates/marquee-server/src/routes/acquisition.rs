use std::path::PathBuf;
use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::{
    ActivityHistoryFilter, ActivityHistoryView, AddBlocklistInput, AutoSearchOutcome,
    BlocklistEntryView, DownloadClientView, EnqueueJobRequest, EvaluatedReleaseView, GrabOutcome,
    GrabReleaseRequest, IndexerView, JOB_COMPLETED_DOWNLOAD_HANDLING, JOB_MISSING_UPGRADE_SWEEP,
    JOB_RSS_SYNC, PendingDelayedGrabView, ProwlarrConfigView, ProwlarrTestResult, QueueEntryView,
    RemotePathMappingView, SaveDownloadClientInput, SaveIndexerInput, SaveProwlarrConfigInput,
    SaveRemotePathMappingInput, TargetSearchResult, TrackedDownloadView,
};
use marquee_db::{PageRequest, Paginated};
use marquee_domain::quality::MatchedFormat;
use marquee_domain::{
    ActivityEventType, ActivityHistoryId, BlocklistId, DelayedGrabState, DownloadClientId,
    DownloadClientType, DownloadProtocol, DownloadState, EpisodeId, FreeleechMode, IndexerId,
    IndexerProtocol, MediaItemId, PendingDelayedGrabId, QueueClass, RemotePathMappingId, TagId,
    TrackedDownloadId, VersionTargetId,
};
use marquee_integrations::{ClientTestResult, IndexerCapabilities, QueueItem};

use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{AuthUser, ServerState};
use crate::proxy::RequestContext;
use crate::routes::jobs::AsyncJobAcceptedResponse;
use crate::routes::media_management::ImportFileResultResponse;

fn default_true() -> bool {
    true
}
fn default_priority() -> i32 {
    25
}
fn default_rate_limit() -> i32 {
    60
}
fn default_freeleech() -> FreeleechMode {
    FreeleechMode::None
}

#[derive(Debug, Serialize, ToSchema)]
pub struct IndexerResponse {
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

impl From<IndexerView> for IndexerResponse {
    fn from(v: IndexerView) -> Self {
        Self {
            id: v.id,
            name: v.name,
            protocol: v.protocol,
            base_url: v.base_url,
            has_api_key: v.has_api_key,
            categories: v.categories,
            enabled: v.enabled,
            enable_rss: v.enable_rss,
            enable_interactive_search: v.enable_interactive_search,
            enable_automatic_search: v.enable_automatic_search,
            priority: v.priority,
            rate_limit_per_min: v.rate_limit_per_min,
            minimum_seeders: v.minimum_seeders,
            use_proxy: v.use_proxy,
            download_client_id: v.download_client_id,
            api_path: v.api_path,
            additional_params: v.additional_params,
            retention_days: v.retention_days,
            allow_insecure_tls: v.allow_insecure_tls,
            total_queries: v.total_queries,
            total_failures: v.total_failures,
            consecutive_failures: v.consecutive_failures,
            avg_response_ms: v.avg_response_ms,
            last_error: v.last_error,
            backoff_until: v.backoff_until,
            last_checked_at: v.last_checked_at,
            seed_ratio_limit: v.seed_ratio_limit,
            seed_time_limit_mins: v.seed_time_limit_mins,
            season_pack_seed_time_mins: v.season_pack_seed_time_mins,
            freeleech_mode: v.freeleech_mode,
            skip_stalled_strikes: v.skip_stalled_strikes,
            tag_ids: v.tag_ids,
            last_rss_guid: v.last_rss_guid,
            last_rss_pub_date: v.last_rss_pub_date,
            source: v.source,
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SaveIndexerBody {
    pub name: String,
    pub protocol: IndexerProtocol,
    pub base_url: String,
    pub api_key: Option<String>,
    #[serde(default)]
    pub categories: Vec<i32>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub enable_rss: bool,
    #[serde(default = "default_true")]
    pub enable_interactive_search: bool,
    #[serde(default = "default_true")]
    pub enable_automatic_search: bool,
    #[serde(default = "default_priority")]
    pub priority: i32,
    #[serde(default = "default_rate_limit")]
    pub rate_limit_per_min: i32,
    #[serde(default)]
    pub minimum_seeders: i32,
    #[serde(default)]
    pub use_proxy: bool,
    pub download_client_id: Option<DownloadClientId>,
    pub api_path: Option<String>,
    pub additional_params: Option<String>,
    pub retention_days: Option<i32>,
    #[serde(default)]
    pub allow_insecure_tls: bool,
    pub seed_ratio_limit: Option<f64>,
    pub seed_time_limit_mins: Option<i32>,
    pub season_pack_seed_time_mins: Option<i32>,
    #[serde(default = "default_freeleech")]
    pub freeleech_mode: FreeleechMode,
    #[serde(default)]
    pub skip_stalled_strikes: bool,
    #[serde(default)]
    pub tag_ids: Vec<TagId>,
}

impl From<SaveIndexerBody> for SaveIndexerInput {
    fn from(b: SaveIndexerBody) -> Self {
        Self {
            name: b.name,
            protocol: b.protocol,
            base_url: b.base_url,
            api_key: b.api_key,
            categories: b.categories,
            enabled: b.enabled,
            enable_rss: b.enable_rss,
            enable_interactive_search: b.enable_interactive_search,
            enable_automatic_search: b.enable_automatic_search,
            priority: b.priority,
            rate_limit_per_min: b.rate_limit_per_min,
            minimum_seeders: b.minimum_seeders,
            use_proxy: b.use_proxy,
            download_client_id: b.download_client_id,
            api_path: b.api_path,
            additional_params: b.additional_params,
            retention_days: b.retention_days,
            allow_insecure_tls: b.allow_insecure_tls,
            seed_ratio_limit: b.seed_ratio_limit,
            seed_time_limit_mins: b.seed_time_limit_mins,
            season_pack_seed_time_mins: b.season_pack_seed_time_mins,
            freeleech_mode: b.freeleech_mode,
            skip_stalled_strikes: b.skip_stalled_strikes,
            tag_ids: b.tag_ids,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DownloadClientResponse {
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
    pub tag_ids: Vec<TagId>,
    pub source: String,
    pub last_error: Option<String>,
    pub last_checked_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<DownloadClientView> for DownloadClientResponse {
    fn from(v: DownloadClientView) -> Self {
        Self {
            id: v.id,
            name: v.name,
            client_type: v.client_type,
            protocol: v.protocol,
            base_url: v.base_url,
            username: v.username,
            has_secret: v.has_secret,
            category_movies: v.category_movies,
            category_tv: v.category_tv,
            category_anime: v.category_anime,
            priority: v.priority,
            enabled: v.enabled,
            remove_completed: v.remove_completed,
            remove_failed: v.remove_failed,
            add_paused: v.add_paused,
            ignore_tls_errors: v.ignore_tls_errors,
            seed_relocate_path: v.seed_relocate_path,
            tag_ids: v.tag_ids,
            source: v.source,
            last_error: v.last_error,
            last_checked_at: v.last_checked_at,
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SaveDownloadClientBody {
    pub name: String,
    pub client_type: DownloadClientType,
    pub base_url: String,
    pub username: Option<String>,
    pub secret: Option<String>,
    pub category_movies: Option<String>,
    pub category_tv: Option<String>,
    pub category_anime: Option<String>,
    #[serde(default)]
    pub priority: i32,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub remove_completed: bool,
    #[serde(default = "default_true")]
    pub remove_failed: bool,
    #[serde(default)]
    pub add_paused: bool,
    #[serde(default)]
    pub ignore_tls_errors: bool,
    pub seed_relocate_path: Option<String>,
    #[serde(default)]
    pub tag_ids: Vec<TagId>,
}

impl From<SaveDownloadClientBody> for SaveDownloadClientInput {
    fn from(b: SaveDownloadClientBody) -> Self {
        Self {
            name: b.name,
            client_type: b.client_type,
            base_url: b.base_url,
            username: b.username,
            secret: b.secret,
            category_movies: b.category_movies,
            category_tv: b.category_tv,
            category_anime: b.category_anime,
            priority: b.priority,
            enabled: b.enabled,
            remove_completed: b.remove_completed,
            remove_failed: b.remove_failed,
            add_paused: b.add_paused,
            ignore_tls_errors: b.ignore_tls_errors,
            seed_relocate_path: b.seed_relocate_path,
            tag_ids: b.tag_ids,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RemotePathMappingResponse {
    pub id: RemotePathMappingId,
    pub host: String,
    pub remote_path: String,
    pub local_path: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<RemotePathMappingView> for RemotePathMappingResponse {
    fn from(v: RemotePathMappingView) -> Self {
        Self {
            id: v.id,
            host: v.host,
            remote_path: v.remote_path,
            local_path: v.local_path,
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SaveRemotePathMappingBody {
    pub host: String,
    pub remote_path: String,
    pub local_path: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SearchTargetBody {
    pub version_target_id: VersionTargetId,
    pub season: Option<i32>,
    pub episode: Option<i32>,
    #[serde(default = "default_true")]
    pub interactive: bool,
    pub query_override: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct EvaluatedReleaseResponse {
    pub indexer_id: IndexerId,
    pub indexer_name: String,
    pub guid: String,
    pub title: String,
    pub download_url_redacted: String,
    pub info_url: Option<String>,
    pub protocol: DownloadProtocol,
    pub size_bytes: Option<u64>,
    pub seeders: Option<i32>,
    pub leechers: Option<i32>,
    pub peers: Option<i32>,
    pub grabs: Option<i32>,
    pub info_hash: Option<String>,
    pub published_at: Option<DateTime<Utc>>,
    pub age_hours: Option<f64>,
    pub is_freeleech: bool,
    pub flags: Vec<String>,
    pub quality: String,
    pub quality_rank: Option<usize>,
    pub matched_formats: Vec<MatchedFormat>,
    pub custom_format_score: i32,
    pub accepted: bool,
    pub rejection_reasons: Vec<String>,
    pub is_blocklisted: bool,
    pub is_upgrade: bool,
    pub matched_episode_ids: Vec<EpisodeId>,
    pub is_season_pack: bool,
}

impl From<EvaluatedReleaseView> for EvaluatedReleaseResponse {
    fn from(v: EvaluatedReleaseView) -> Self {
        Self {
            indexer_id: v.indexer_id,
            indexer_name: v.indexer_name,
            guid: v.guid,
            title: v.title,
            download_url_redacted: v.download_url_redacted,
            info_url: v.info_url,
            protocol: v.protocol,
            size_bytes: v.size_bytes,
            seeders: v.seeders,
            leechers: v.leechers,
            peers: v.peers,
            grabs: v.grabs,
            info_hash: v.info_hash,
            published_at: v.published_at,
            age_hours: v.age_hours,
            is_freeleech: v.is_freeleech,
            flags: v.flags,
            quality: v.quality,
            quality_rank: v.quality_rank,
            matched_formats: v.matched_formats,
            custom_format_score: v.custom_format_score,
            accepted: v.accepted,
            rejection_reasons: v.rejection_reasons,
            is_blocklisted: v.is_blocklisted,
            is_upgrade: v.is_upgrade,
            matched_episode_ids: v.matched_episode_ids,
            is_season_pack: v.is_season_pack,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct IndexerSearchTelemetryResponse {
    pub indexer_id: IndexerId,
    pub indexer_name: String,
    pub status: String,
    pub result_count: usize,
    pub latency_ms: i32,
    pub error: Option<String>,
}

impl From<marquee_core::IndexerSearchTelemetry> for IndexerSearchTelemetryResponse {
    fn from(v: marquee_core::IndexerSearchTelemetry) -> Self {
        Self {
            indexer_id: v.indexer_id,
            indexer_name: v.indexer_name,
            status: v.status,
            result_count: v.result_count,
            latency_ms: v.latency_ms,
            error: v.error,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TargetSearchResponse {
    pub version_target_id: VersionTargetId,
    pub query_used: String,
    pub has_quality_profile: bool,
    pub indexers_queried: usize,
    pub indexer_errors: Vec<String>,
    pub indexer_telemetry: Vec<IndexerSearchTelemetryResponse>,
    pub releases: Vec<EvaluatedReleaseResponse>,
    pub grabbed: usize,
    pub delayed: usize,
    pub grab_errors: Vec<String>,
}

impl From<TargetSearchResult> for TargetSearchResponse {
    fn from(v: TargetSearchResult) -> Self {
        Self {
            version_target_id: v.version_target_id,
            query_used: v.query_used,
            has_quality_profile: v.has_quality_profile,
            indexers_queried: v.indexers_queried,
            indexer_errors: v.indexer_errors,
            indexer_telemetry: v.indexer_telemetry.into_iter().map(Into::into).collect(),
            releases: v.releases.into_iter().map(Into::into).collect(),
            grabbed: 0,
            delayed: 0,
            grab_errors: Vec::new(),
        }
    }
}

impl From<AutoSearchOutcome> for TargetSearchResponse {
    fn from(v: AutoSearchOutcome) -> Self {
        let mut resp: TargetSearchResponse = v.search.into();
        resp.grabbed = v.grabbed;
        resp.delayed = v.delayed;
        resp.grab_errors = v.grab_errors;
        resp
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TrackedDownloadResponse {
    pub id: TrackedDownloadId,
    pub client_id: DownloadClientId,
    pub external_id: Option<String>,
    pub protocol: DownloadProtocol,
    pub category: Option<String>,
    pub release_title: String,
    pub indexer_id: Option<IndexerId>,
    pub indexer_name: Option<String>,
    pub media_item_id: Option<MediaItemId>,
    pub version_target_id: Option<VersionTargetId>,
    pub quality: Option<String>,
    pub custom_format_score: Option<i32>,
    pub size_bytes: Option<i64>,
    pub state: DownloadState,
    pub status_message: Option<String>,
    pub retry_count: i32,
    pub fallback_triggered: bool,
    pub files_checked: bool,
    pub episode_ids: Vec<EpisodeId>,
    pub stalled_since: Option<DateTime<Utc>>,
    pub grabbed_at: DateTime<Utc>,
    pub imported_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
}

impl From<TrackedDownloadView> for TrackedDownloadResponse {
    fn from(v: TrackedDownloadView) -> Self {
        Self {
            id: v.id,
            client_id: v.client_id,
            external_id: v.external_id,
            protocol: v.protocol,
            category: v.category,
            release_title: v.release_title,
            indexer_id: v.indexer_id,
            indexer_name: v.indexer_name,
            media_item_id: v.media_item_id,
            version_target_id: v.version_target_id,
            quality: v.quality,
            custom_format_score: v.custom_format_score,
            size_bytes: v.size_bytes,
            state: v.state,
            status_message: v.status_message,
            retry_count: v.retry_count,
            fallback_triggered: v.fallback_triggered,
            files_checked: v.files_checked,
            episode_ids: v.episode_ids,
            stalled_since: v.stalled_since,
            grabbed_at: v.grabbed_at,
            imported_at: v.imported_at,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct QueueEntryResponse {
    pub item: QueueItem,
    pub tracked_download: Option<TrackedDownloadResponse>,
}

impl From<QueueEntryView> for QueueEntryResponse {
    fn from(v: QueueEntryView) -> Self {
        Self {
            item: v.item,
            tracked_download: v.tracked_download.map(Into::into),
        }
    }
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct RemoveQueueQuery {
    #[serde(default)]
    pub delete_files: bool,
    #[serde(default)]
    pub blocklist: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct GrabReleaseBody {
    pub version_target_id: VersionTargetId,
    #[serde(default)]
    pub episode_ids: Vec<EpisodeId>,
    pub release_title: String,
    pub download_url: String,
    pub protocol: DownloadProtocol,
    pub indexer_id: Option<IndexerId>,
    pub indexer_name: Option<String>,
    pub download_client_id: Option<DownloadClientId>,
    pub quality: Option<String>,
    pub custom_format_score: Option<i32>,
    pub size_bytes: Option<i64>,
    pub published_at: Option<DateTime<Utc>>,
    pub info_hash: Option<String>,
    #[serde(default)]
    pub is_season_pack: bool,
    #[serde(default)]
    pub bypass_delay: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PendingDelayedGrabResponse {
    pub id: PendingDelayedGrabId,
    pub delay_profile_id: Option<i64>,
    pub media_item_id: MediaItemId,
    pub version_target_id: VersionTargetId,
    pub indexer_id: Option<IndexerId>,
    pub indexer_name: Option<String>,
    pub protocol: DownloadProtocol,
    pub release_title: String,
    pub quality: Option<String>,
    pub custom_format_score: Option<i32>,
    pub size_bytes: Option<i64>,
    pub reason: String,
    pub state: DelayedGrabState,
    pub episode_ids: Vec<EpisodeId>,
    pub published_at: DateTime<Utc>,
    pub grab_after_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<PendingDelayedGrabView> for PendingDelayedGrabResponse {
    fn from(v: PendingDelayedGrabView) -> Self {
        Self {
            id: v.id,
            delay_profile_id: v.delay_profile_id,
            media_item_id: v.media_item_id,
            version_target_id: v.version_target_id,
            indexer_id: v.indexer_id,
            indexer_name: v.indexer_name,
            protocol: v.protocol,
            release_title: v.release_title,
            quality: v.quality,
            custom_format_score: v.custom_format_score,
            size_bytes: v.size_bytes,
            reason: v.reason,
            state: v.state,
            episode_ids: v.episode_ids,
            published_at: v.published_at,
            grab_after_at: v.grab_after_at,
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum GrabOutcomeResponse {
    Grabbed(TrackedDownloadResponse),
    Delayed(PendingDelayedGrabResponse),
}

impl From<GrabOutcome> for GrabOutcomeResponse {
    fn from(o: GrabOutcome) -> Self {
        match o {
            GrabOutcome::Grabbed(t) => Self::Grabbed(t.into()),
            GrabOutcome::Delayed(d) => Self::Delayed(d.into()),
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ManualImportBody {
    pub file_path: String,
    pub version_target_id: VersionTargetId,
    #[serde(default)]
    pub episode_ids: Vec<EpisodeId>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct BlocklistEntryResponse {
    pub id: BlocklistId,
    pub media_item_id: Option<MediaItemId>,
    pub indexer_name: Option<String>,
    pub protocol: DownloadProtocol,
    pub release_title: String,
    pub download_id: Option<String>,
    pub reason: String,
    pub created_at: DateTime<Utc>,
}

impl From<BlocklistEntryView> for BlocklistEntryResponse {
    fn from(v: BlocklistEntryView) -> Self {
        Self {
            id: v.id,
            media_item_id: v.media_item_id,
            indexer_name: v.indexer_name,
            protocol: v.protocol,
            release_title: v.release_title,
            download_id: v.download_id,
            reason: v.reason,
            created_at: v.created_at,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct AddBlocklistBody {
    pub media_item_id: Option<MediaItemId>,
    pub indexer_name: Option<String>,
    pub protocol: DownloadProtocol,
    pub release_title: String,
    pub download_id: Option<String>,
    pub reason: String,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct DelayedQueryParams {
    pub state: Option<DelayedGrabState>,
    pub page: Option<u64>,
    pub page_size: Option<u64>,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct BlocklistQueryParams {
    pub media_item_id: Option<i64>,
    pub page: Option<u64>,
    pub page_size: Option<u64>,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct HistoryQueryParams {
    pub media_item_id: Option<i64>,
    pub version_target_id: Option<i64>,
    pub event_type: Option<ActivityEventType>,
    pub page: Option<u64>,
    pub page_size: Option<u64>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ActivityHistoryResponse {
    pub id: ActivityHistoryId,
    pub event_type: ActivityEventType,
    pub media_item_id: Option<MediaItemId>,
    pub version_target_id: Option<VersionTargetId>,
    pub episode_id: Option<EpisodeId>,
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

impl From<ActivityHistoryView> for ActivityHistoryResponse {
    fn from(v: ActivityHistoryView) -> Self {
        Self {
            id: v.id,
            event_type: v.event_type,
            media_item_id: v.media_item_id,
            version_target_id: v.version_target_id,
            episode_id: v.episode_id,
            tracked_download_id: v.tracked_download_id,
            source_title: v.source_title,
            quality: v.quality,
            custom_format_score: v.custom_format_score,
            protocol: v.protocol,
            indexer_name: v.indexer_name,
            download_client_name: v.download_client_name,
            details: v.details,
            created_at: v.created_at,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DeletedCountResponse {
    pub deleted: u64,
}

// ---------------------------------------------------------------------------
// Indexers
// ---------------------------------------------------------------------------

#[utoipa::path(
    get,
    path = "/indexers",
    tag = "Indexers",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "List indexers", body = [IndexerResponse]))
)]
async fn list_indexers(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<Vec<IndexerResponse>>, ApiError> {
    principal.require_permission("system.settings")?;
    let rows = state.runtime.acquisition.list_indexers().await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/indexers",
    tag = "Indexers",
    request_body = SaveIndexerBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 201, description = "Indexer created", body = IndexerResponse))
)]
async fn create_indexer(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Json(body): Json<SaveIndexerBody>,
) -> Result<(StatusCode, Json<IndexerResponse>), ApiError> {
    principal.require_permission("system.settings")?;
    let saved = state.runtime.acquisition.create_indexer(body.into()).await?;
    state
        .record_audit(
            Some(principal.user_id),
            "integration.indexer_created",
            None,
            &ctx,
            json!({
                "id": saved.id.as_i64(),
                "name": saved.name,
                "protocol": saved.protocol,
                "base_url": saved.base_url,
            }),
        )
        .await;
    Ok((StatusCode::CREATED, Json(saved.into())))
}

#[utoipa::path(
    get,
    path = "/indexers/{id}",
    tag = "Indexers",
    params(("id" = IndexerId, Path, description = "Indexer ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Indexer detail", body = IndexerResponse),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn get_indexer(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<IndexerResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let row = state
        .runtime
        .acquisition
        .get_indexer(IndexerId::new(id))
        .await?;
    Ok(Json(row.into()))
}

#[utoipa::path(
    patch,
    path = "/indexers/{id}",
    tag = "Indexers",
    params(("id" = IndexerId, Path, description = "Indexer ID")),
    request_body = SaveIndexerBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Indexer updated", body = IndexerResponse))
)]
async fn update_indexer(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
    Json(body): Json<SaveIndexerBody>,
) -> Result<Json<IndexerResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let updated = state
        .runtime
        .acquisition
        .update_indexer(IndexerId::new(id), body.into())
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "integration.indexer_updated",
            None,
            &ctx,
            json!({
                "id": updated.id.as_i64(),
                "name": updated.name,
                "protocol": updated.protocol,
                "base_url": updated.base_url,
                "enabled": updated.enabled,
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    delete,
    path = "/indexers/{id}",
    tag = "Indexers",
    params(("id" = IndexerId, Path, description = "Indexer ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 204, description = "Indexer deleted"))
)]
async fn delete_indexer(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("system.settings")?;
    state
        .runtime
        .acquisition
        .delete_indexer(IndexerId::new(id))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "integration.indexer_deleted",
            None,
            &ctx,
            json!({ "id": id }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/indexers/{id}/test",
    tag = "Indexers",
    params(("id" = IndexerId, Path, description = "Indexer ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Indexer capabilities probe result", body = IndexerCapabilities))
)]
async fn test_indexer(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<IndexerCapabilities>, ApiError> {
    principal.require_permission("system.settings")?;
    let caps = state
        .runtime
        .acquisition
        .test_indexer(IndexerId::new(id))
        .await?;
    Ok(Json(caps))
}

#[utoipa::path(
    post,
    path = "/indexers/search",
    tag = "Indexers",
    request_body = SearchTargetBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Evaluated search results across enabled indexers", body = TargetSearchResponse))
)]
async fn search_indexers(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Json(body): Json<SearchTargetBody>,
) -> Result<Json<TargetSearchResponse>, ApiError> {
    principal.require_permission("library.manage")?;
    let resp: TargetSearchResponse = if body.interactive {
        state
            .runtime
            .acquisition
            .search_target_with_query(
                body.version_target_id,
                body.season,
                body.episode,
                true,
                body.query_override.as_deref(),
            )
            .await?
            .into()
    } else {
        principal.require_permission("queue.manage")?;
        state
            .runtime
            .acquisition
            .auto_search_and_grab_detailed(body.version_target_id, body.season, body.episode)
            .await?
            .into()
    };
    Ok(Json(resp))
}

#[utoipa::path(
    post,
    path = "/indexers/rss-sync",
    tag = "Indexers",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 202, description = "RSS sync job queued", body = AsyncJobAcceptedResponse))
)]
async fn trigger_rss_sync(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    principal.require_permission("queue.manage")?;
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_RSS_SYNC.to_string(),
            queue_class: QueueClass::ExternalApi,
            dedup_key: Some("rss_sync".to_string()),
            priority: 5,
            payload: json!({}),
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

#[utoipa::path(
    post,
    path = "/indexers/sweep",
    tag = "Indexers",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 202, description = "Missing/upgrade sweep job queued", body = AsyncJobAcceptedResponse))
)]
async fn trigger_missing_sweep(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    principal.require_permission("queue.manage")?;
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_MISSING_UPGRADE_SWEEP.to_string(),
            queue_class: QueueClass::ExternalApi,
            dedup_key: Some("missing_upgrade_sweep".to_string()),
            priority: 5,
            payload: json!({}),
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

// ---------------------------------------------------------------------------
// Downloads: Clients, Mappings, Queue, Grab, Delayed, History, Blocklist
// ---------------------------------------------------------------------------

#[utoipa::path(
    get,
    path = "/downloads/clients",
    tag = "Downloads",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "List download clients", body = [DownloadClientResponse]))
)]
async fn list_download_clients(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<Vec<DownloadClientResponse>>, ApiError> {
    principal.require_permission("system.settings")?;
    let rows = state.runtime.acquisition.list_download_clients().await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/downloads/clients",
    tag = "Downloads",
    request_body = SaveDownloadClientBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 201, description = "Download client created", body = DownloadClientResponse))
)]
async fn create_download_client(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Json(body): Json<SaveDownloadClientBody>,
) -> Result<(StatusCode, Json<DownloadClientResponse>), ApiError> {
    principal.require_permission("system.settings")?;
    let saved = state
        .runtime
        .acquisition
        .create_download_client(body.into())
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "integration.download_client_created",
            None,
            &ctx,
            json!({
                "id": saved.id.as_i64(),
                "name": saved.name,
                "client_type": saved.client_type,
                "base_url": saved.base_url,
            }),
        )
        .await;
    Ok((StatusCode::CREATED, Json(saved.into())))
}

#[utoipa::path(
    get,
    path = "/downloads/clients/{id}",
    tag = "Downloads",
    params(("id" = DownloadClientId, Path, description = "Download client ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Download client detail", body = DownloadClientResponse))
)]
async fn get_download_client(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<DownloadClientResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let row = state
        .runtime
        .acquisition
        .get_download_client(DownloadClientId::new(id))
        .await?;
    Ok(Json(row.into()))
}

#[utoipa::path(
    patch,
    path = "/downloads/clients/{id}",
    tag = "Downloads",
    params(("id" = DownloadClientId, Path, description = "Download client ID")),
    request_body = SaveDownloadClientBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Download client updated", body = DownloadClientResponse))
)]
async fn update_download_client(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
    Json(body): Json<SaveDownloadClientBody>,
) -> Result<Json<DownloadClientResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let updated = state
        .runtime
        .acquisition
        .update_download_client(DownloadClientId::new(id), body.into())
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "integration.download_client_updated",
            None,
            &ctx,
            json!({
                "id": updated.id.as_i64(),
                "name": updated.name,
                "client_type": updated.client_type,
                "base_url": updated.base_url,
                "enabled": updated.enabled,
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    delete,
    path = "/downloads/clients/{id}",
    tag = "Downloads",
    params(("id" = DownloadClientId, Path, description = "Download client ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 204, description = "Download client deleted"))
)]
async fn delete_download_client(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("system.settings")?;
    state
        .runtime
        .acquisition
        .delete_download_client(DownloadClientId::new(id))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "integration.download_client_deleted",
            None,
            &ctx,
            json!({ "id": id }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/downloads/clients/{id}/test",
    tag = "Downloads",
    params(("id" = DownloadClientId, Path, description = "Download client ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Download client test result", body = ClientTestResult))
)]
async fn test_download_client(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<ClientTestResult>, ApiError> {
    principal.require_permission("system.settings")?;
    let res = state
        .runtime
        .acquisition
        .test_download_client(DownloadClientId::new(id))
        .await?;
    Ok(Json(res))
}

#[utoipa::path(
    get,
    path = "/downloads/mappings",
    tag = "Downloads",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "List remote path mappings", body = [RemotePathMappingResponse]))
)]
async fn list_mappings(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<Vec<RemotePathMappingResponse>>, ApiError> {
    principal.require_permission("system.settings")?;
    let rows = state.runtime.acquisition.list_remote_path_mappings().await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/downloads/mappings",
    tag = "Downloads",
    request_body = SaveRemotePathMappingBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 201, description = "Remote path mapping created", body = RemotePathMappingResponse))
)]
async fn create_mapping(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Json(body): Json<SaveRemotePathMappingBody>,
) -> Result<(StatusCode, Json<RemotePathMappingResponse>), ApiError> {
    principal.require_permission("system.settings")?;
    let saved = state
        .runtime
        .acquisition
        .create_remote_path_mapping(SaveRemotePathMappingInput {
            host: body.host,
            remote_path: body.remote_path,
            local_path: body.local_path,
        })
        .await?;
    Ok((StatusCode::CREATED, Json(saved.into())))
}

#[utoipa::path(
    patch,
    path = "/downloads/mappings/{id}",
    tag = "Downloads",
    params(("id" = RemotePathMappingId, Path, description = "Remote path mapping ID")),
    request_body = SaveRemotePathMappingBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Remote path mapping updated", body = RemotePathMappingResponse))
)]
async fn update_mapping(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
    Json(body): Json<SaveRemotePathMappingBody>,
) -> Result<Json<RemotePathMappingResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let updated = state
        .runtime
        .acquisition
        .update_remote_path_mapping(
            RemotePathMappingId::new(id),
            SaveRemotePathMappingInput {
                host: body.host,
                remote_path: body.remote_path,
                local_path: body.local_path,
            },
        )
        .await?;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    delete,
    path = "/downloads/mappings/{id}",
    tag = "Downloads",
    params(("id" = RemotePathMappingId, Path, description = "Remote path mapping ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 204, description = "Remote path mapping deleted"))
)]
async fn delete_mapping(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("system.settings")?;
    state
        .runtime
        .acquisition
        .delete_remote_path_mapping(RemotePathMappingId::new(id))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    get,
    path = "/downloads/queue",
    tag = "Downloads",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Live download queue merged with tracked downloads", body = [QueueEntryResponse]))
)]
async fn list_queue(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<Vec<QueueEntryResponse>>, ApiError> {
    principal.require_permission("queue.view")?;
    let rows = state.runtime.acquisition.list_queue().await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    delete,
    path = "/downloads/queue/{client_id}/{external_id}",
    tag = "Downloads",
    params(
        ("client_id" = DownloadClientId, Path, description = "Download client ID"),
        ("external_id" = String, Path, description = "External download ID / hash"),
        RemoveQueueQuery
    ),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 204, description = "Queue item removed"))
)]
async fn remove_queue_item(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path((client_id, external_id)): Path<(i64, String)>,
    Query(q): Query<RemoveQueueQuery>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("queue.manage")?;
    state
        .runtime
        .acquisition
        .remove_queue_item(
            DownloadClientId::new(client_id),
            &external_id,
            q.delete_files,
            q.blocklist,
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/downloads/grab",
    tag = "Downloads",
    request_body = GrabReleaseBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Release grabbed or held by delay profile", body = GrabOutcomeResponse))
)]
async fn grab_release(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Json(body): Json<GrabReleaseBody>,
) -> Result<Json<GrabOutcomeResponse>, ApiError> {
    principal.require_permission("queue.manage")?;
    if body.episode_ids.len() > 500 {
        return Err(ApiError::BadRequest(
            "episode_ids cannot exceed 500 entries".to_string(),
        ));
    }
    let outcome = state
        .runtime
        .acquisition
        .hold_or_grab_release(GrabReleaseRequest {
            version_target_id: body.version_target_id,
            episode_ids: body.episode_ids,
            release_title: body.release_title,
            download_url: body.download_url,
            protocol: body.protocol,
            indexer_id: body.indexer_id,
            indexer_name: body.indexer_name,
            download_client_id: body.download_client_id,
            quality: body.quality,
            custom_format_score: body.custom_format_score,
            size_bytes: body.size_bytes,
            published_at: body.published_at,
            info_hash: body.info_hash,
            is_season_pack: body.is_season_pack,
            bypass_delay: body.bypass_delay,
        })
        .await?;
    Ok(Json(outcome.into()))
}

#[utoipa::path(
    post,
    path = "/downloads/tracked/{id}/manual-import",
    tag = "Downloads",
    params(("id" = TrackedDownloadId, Path, description = "Tracked download ID")),
    request_body = ManualImportBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Manually imported download file", body = ImportFileResultResponse))
)]
async fn manual_import_download(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
    Json(body): Json<ManualImportBody>,
) -> Result<Json<ImportFileResultResponse>, ApiError> {
    principal.require_permission("queue.manage")?;
    if body.episode_ids.len() > 500 {
        return Err(ApiError::BadRequest(
            "episode_ids cannot exceed 500 entries".to_string(),
        ));
    }
    let res = state
        .runtime
        .acquisition
        .manual_import_tracked_download(
            TrackedDownloadId::new(id),
            PathBuf::from(body.file_path),
            body.version_target_id,
            body.episode_ids,
        )
        .await?;
    Ok(Json(res.into()))
}

#[utoipa::path(
    post,
    path = "/downloads/cdh/run",
    tag = "Downloads",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 202, description = "Completed download handling job queued", body = AsyncJobAcceptedResponse))
)]
async fn trigger_cdh(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    principal.require_permission("queue.manage")?;
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_COMPLETED_DOWNLOAD_HANDLING.to_string(),
            queue_class: QueueClass::DiskIo,
            dedup_key: Some("completed_download_handling".to_string()),
            priority: 5,
            payload: json!({}),
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

#[utoipa::path(
    get,
    path = "/downloads/delayed",
    tag = "Downloads",
    params(DelayedQueryParams),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Paginated pending delayed grabs", body = Paginated<PendingDelayedGrabResponse>))
)]
async fn list_delayed_grabs(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(q): Query<DelayedQueryParams>,
) -> Result<Json<Paginated<PendingDelayedGrabResponse>>, ApiError> {
    principal.require_permission("queue.view")?;
    let page = PageRequest {
        page: q.page,
        page_size: q.page_size,
    };
    let res = state
        .runtime
        .acquisition
        .list_pending_delayed_grabs(q.state, page)
        .await?;
    Ok(Json(Paginated {
        items: res.items.into_iter().map(Into::into).collect(),
        page: res.page,
        page_size: res.page_size,
        total: res.total,
        has_more: res.has_more,
        next_cursor: res.next_cursor,
    }))
}

#[utoipa::path(
    post,
    path = "/downloads/delayed/{id}/grab-now",
    tag = "Downloads",
    params(("id" = PendingDelayedGrabId, Path, description = "Delayed grab ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Delayed release grabbed immediately", body = TrackedDownloadResponse))
)]
async fn grab_delayed_now(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<TrackedDownloadResponse>, ApiError> {
    principal.require_permission("queue.manage")?;
    let td = state
        .runtime
        .acquisition
        .grab_delayed_now(PendingDelayedGrabId::new(id))
        .await?;
    Ok(Json(td.into()))
}

#[utoipa::path(
    delete,
    path = "/downloads/delayed/{id}",
    tag = "Downloads",
    params(("id" = PendingDelayedGrabId, Path, description = "Delayed grab ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 204, description = "Delayed grab cancelled"))
)]
async fn cancel_delayed_grab(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("queue.manage")?;
    state
        .runtime
        .acquisition
        .cancel_delayed_grab(PendingDelayedGrabId::new(id))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    get,
    path = "/downloads/history",
    tag = "Downloads",
    params(HistoryQueryParams),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Paginated download & import activity history", body = Paginated<ActivityHistoryResponse>))
)]
async fn list_history(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(q): Query<HistoryQueryParams>,
) -> Result<Json<Paginated<ActivityHistoryResponse>>, ApiError> {
    principal.require_permission("queue.view")?;
    let page = PageRequest {
        page: q.page,
        page_size: q.page_size,
    };
    let res = state
        .runtime
        .acquisition
        .list_activity_history(
            ActivityHistoryFilter {
                media_item_id: q.media_item_id.map(MediaItemId::new),
                version_target_id: q.version_target_id.map(VersionTargetId::new),
                event_type: q.event_type,
                ..Default::default()
            },
            page,
        )
        .await?;
    Ok(Json(Paginated {
        items: res.items.into_iter().map(Into::into).collect(),
        page: res.page,
        page_size: res.page_size,
        total: res.total,
        has_more: res.has_more,
        next_cursor: res.next_cursor,
    }))
}

#[utoipa::path(
    get,
    path = "/downloads/blocklist",
    tag = "Downloads",
    params(BlocklistQueryParams),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Paginated blocklist entries", body = Paginated<BlocklistEntryResponse>))
)]
async fn list_blocklist(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(q): Query<BlocklistQueryParams>,
) -> Result<Json<Paginated<BlocklistEntryResponse>>, ApiError> {
    principal.require_permission("queue.view")?;
    let page = PageRequest {
        page: q.page,
        page_size: q.page_size,
    };
    let res = state
        .runtime
        .acquisition
        .list_blocklist(q.media_item_id.map(MediaItemId::new), page)
        .await?;
    Ok(Json(Paginated {
        items: res.items.into_iter().map(Into::into).collect(),
        page: res.page,
        page_size: res.page_size,
        total: res.total,
        has_more: res.has_more,
        next_cursor: res.next_cursor,
    }))
}

#[utoipa::path(
    post,
    path = "/downloads/blocklist",
    tag = "Downloads",
    request_body = AddBlocklistBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 201, description = "Blocklist entry added", body = BlocklistEntryResponse))
)]
async fn add_blocklist(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Json(body): Json<AddBlocklistBody>,
) -> Result<(StatusCode, Json<BlocklistEntryResponse>), ApiError> {
    principal.require_permission("queue.manage")?;
    let saved = state
        .runtime
        .acquisition
        .add_blocklist_entry(AddBlocklistInput {
            media_item_id: body.media_item_id,
            indexer_name: body.indexer_name,
            protocol: body.protocol,
            release_title: body.release_title,
            download_id: body.download_id,
            reason: body.reason,
        })
        .await?;
    Ok((StatusCode::CREATED, Json(saved.into())))
}

#[utoipa::path(
    delete,
    path = "/downloads/blocklist/{id}",
    tag = "Downloads",
    params(("id" = BlocklistId, Path, description = "Blocklist entry ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 204, description = "Blocklist entry deleted"))
)]
async fn delete_blocklist_entry(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("queue.manage")?;
    state
        .runtime
        .acquisition
        .delete_blocklist_entry(BlocklistId::new(id))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    delete,
    path = "/downloads/blocklist",
    tag = "Downloads",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Blocklist cleared", body = DeletedCountResponse))
)]
async fn clear_blocklist(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<DeletedCountResponse>, ApiError> {
    principal.require_permission("queue.manage")?;
    let deleted = state.runtime.acquisition.clear_blocklist().await?;
    Ok(Json(DeletedCountResponse { deleted }))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct TestDownloadClientConfigBody {
    pub id: Option<DownloadClientId>,
    pub client_type: DownloadClientType,
    pub base_url: String,
    pub username: Option<String>,
    pub secret: Option<String>,
    #[serde(default)]
    pub ignore_tls_errors: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct TestIndexerConfigBody {
    pub id: Option<IndexerId>,
    pub protocol: IndexerProtocol,
    pub base_url: String,
    pub api_path: Option<String>,
    pub api_key: Option<String>,
    #[serde(default)]
    pub allow_insecure_tls: bool,
    pub additional_params: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ProwlarrConfigResponse {
    pub base_url: String,
    pub has_api_key: bool,
    pub sync_indexers: bool,
    pub sync_download_clients: bool,
    pub tag_filter: String,
    pub last_synced_at: Option<DateTime<Utc>>,
}

impl From<ProwlarrConfigView> for ProwlarrConfigResponse {
    fn from(v: ProwlarrConfigView) -> Self {
        Self {
            base_url: v.base_url,
            has_api_key: v.has_api_key,
            sync_indexers: v.sync_indexers,
            sync_download_clients: v.sync_download_clients,
            tag_filter: v.tag_filter,
            last_synced_at: v.last_synced_at,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SaveProwlarrConfigBody {
    pub base_url: String,
    pub api_key: Option<String>,
    #[serde(default = "default_true")]
    pub sync_indexers: bool,
    #[serde(default)]
    pub sync_download_clients: bool,
    #[serde(default)]
    pub tag_filter: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ProwlarrActionBody {
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub sync_indexers: Option<bool>,
    pub sync_download_clients: Option<bool>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ProwlarrTestResponse {
    pub ok: bool,
    pub app_name: Option<String>,
    pub version: Option<String>,
    pub indexer_count: usize,
    pub download_client_count: usize,
}

impl From<ProwlarrTestResult> for ProwlarrTestResponse {
    fn from(v: ProwlarrTestResult) -> Self {
        Self {
            ok: v.ok,
            app_name: v.app_name,
            version: v.version,
            indexer_count: v.indexer_count,
            download_client_count: v.download_client_count,
        }
    }
}

#[utoipa::path(
    post,
    path = "/downloads/clients/test",
    tag = "Downloads",
    request_body = TestDownloadClientConfigBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Unsaved download client test result", body = ClientTestResult))
)]
async fn test_download_client_config(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Json(body): Json<TestDownloadClientConfigBody>,
) -> Result<Json<ClientTestResult>, ApiError> {
    principal.require_permission("system.settings")?;
    let res = state
        .runtime
        .acquisition
        .test_download_client_config(
            body.id,
            body.client_type,
            &body.base_url,
            body.username,
            body.secret,
            body.ignore_tls_errors,
        )
        .await?;
    Ok(Json(res))
}

#[utoipa::path(
    post,
    path = "/indexers/test",
    tag = "Indexers",
    request_body = TestIndexerConfigBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Unsaved indexer capability test result", body = IndexerCapabilities))
)]
async fn test_indexer_config(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Json(body): Json<TestIndexerConfigBody>,
) -> Result<Json<IndexerCapabilities>, ApiError> {
    principal.require_permission("system.settings")?;
    let caps = state
        .runtime
        .acquisition
        .test_indexer_config(
            body.id,
            body.protocol,
            &body.base_url,
            body.api_path,
            body.api_key,
            body.allow_insecure_tls,
            body.additional_params,
        )
        .await?;
    Ok(Json(caps))
}

#[utoipa::path(
    post,
    path = "/indexers/{id}/reset-health",
    tag = "Indexers",
    params(("id" = IndexerId, Path, description = "Indexer ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Indexer health reset", body = IndexerResponse))
)]
async fn reset_indexer_health(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<IndexerResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let updated = state
        .runtime
        .acquisition
        .reset_indexer_health(IndexerId::new(id))
        .await?;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    get,
    path = "/indexers/prowlarr",
    tag = "Indexers",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Prowlarr sync configuration", body = ProwlarrConfigResponse))
)]
async fn get_prowlarr_config(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<ProwlarrConfigResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let cfg = state.runtime.acquisition.get_prowlarr_config().await?;
    Ok(Json(cfg.into()))
}

#[utoipa::path(
    put,
    path = "/indexers/prowlarr",
    tag = "Indexers",
    request_body = SaveProwlarrConfigBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Updated Prowlarr sync configuration", body = ProwlarrConfigResponse))
)]
async fn save_prowlarr_config(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Json(body): Json<SaveProwlarrConfigBody>,
) -> Result<Json<ProwlarrConfigResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let api_key_updated = body.api_key.is_some();
    let cfg = state
        .runtime
        .acquisition
        .save_prowlarr_config(SaveProwlarrConfigInput {
            base_url: body.base_url,
            api_key: body.api_key,
            sync_indexers: body.sync_indexers,
            sync_download_clients: body.sync_download_clients,
            tag_filter: body.tag_filter,
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "integration.prowlarr_updated",
            None,
            &ctx,
            json!({
                "base_url": cfg.base_url,
                "api_key_updated": api_key_updated,
                "sync_indexers": cfg.sync_indexers,
                "sync_download_clients": cfg.sync_download_clients,
            }),
        )
        .await;
    Ok(Json(cfg.into()))
}

#[utoipa::path(
    post,
    path = "/indexers/prowlarr/test",
    tag = "Indexers",
    request_body = ProwlarrActionBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Prowlarr connection test result", body = ProwlarrTestResponse))
)]
async fn test_prowlarr(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Json(body): Json<ProwlarrActionBody>,
) -> Result<Json<ProwlarrTestResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let res = state
        .runtime
        .acquisition
        .test_prowlarr_connection(body.base_url.as_deref(), body.api_key.as_deref())
        .await?;
    Ok(Json(res.into()))
}

#[utoipa::path(
    post,
    path = "/indexers/prowlarr/sync",
    tag = "Indexers",
    request_body = ProwlarrActionBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 202, description = "Prowlarr sync job queued", body = AsyncJobAcceptedResponse))
)]
async fn sync_prowlarr(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Json(body): Json<ProwlarrActionBody>,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    principal.require_permission("system.settings")?;
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: marquee_core::JOB_PROWLARR_SYNC.to_string(),
            queue_class: QueueClass::ExternalApi,
            dedup_key: Some("prowlarr_sync".to_string()),
            priority: 10,
            payload: json!({
                "sync_indexers": body.sync_indexers,
                "sync_download_clients": body.sync_download_clients,
            }),
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(list_indexers, create_indexer))
        .routes(routes!(test_indexer_config))
        .routes(routes!(get_prowlarr_config, save_prowlarr_config))
        .routes(routes!(test_prowlarr))
        .routes(routes!(sync_prowlarr))
        .routes(routes!(search_indexers))
        .routes(routes!(trigger_rss_sync))
        .routes(routes!(trigger_missing_sweep))
        .routes(routes!(get_indexer, update_indexer, delete_indexer))
        .routes(routes!(test_indexer))
        .routes(routes!(reset_indexer_health))
        .routes(routes!(list_download_clients, create_download_client))
        .routes(routes!(test_download_client_config))
        .routes(routes!(
            get_download_client,
            update_download_client,
            delete_download_client
        ))
        .routes(routes!(test_download_client))
        .routes(routes!(list_mappings, create_mapping))
        .routes(routes!(update_mapping, delete_mapping))
        .routes(routes!(list_queue))
        .routes(routes!(remove_queue_item))
        .routes(routes!(grab_release))
        .routes(routes!(manual_import_download))
        .routes(routes!(trigger_cdh))
        .routes(routes!(list_delayed_grabs))
        .routes(routes!(grab_delayed_now))
        .routes(routes!(cancel_delayed_grab))
        .routes(routes!(list_history))
        .routes(routes!(list_blocklist, add_blocklist, clear_blocklist))
        .routes(routes!(delete_blocklist_entry))
}
