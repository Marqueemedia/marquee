//! Download queue route composition (`/downloads/queue/*`, `/downloads/grab`, `/downloads/delayed/*`, `/downloads/cdh/run`).
//!
//! Merges `live` (queue listing, status, removal, manual import, mark-failed, CDH) and `grabs`
//! (release grabbing and delayed grabs) routers and defines shared DTOs.
//! Invariants: download URLs are redacted in `Debug`.

use std::fmt;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::router::OpenApiRouter;

use marquee_core::{
    GrabOutcome, MarkFailedResult, PendingDelayedGrabView, QueueEntryView, QueueStatusView,
    TrackedDownloadView,
};
use marquee_domain::{
    BlocklistId, DelayedGrabState, DownloadClientId, DownloadProtocol, DownloadState, EpisodeId,
    IndexerId, JobId, MediaItemId, PendingDelayedGrabId, TrackedDownloadId, VersionTargetId,
};
use marquee_integrations::QueueItem;
use marquee_integrations::http::redact_url_secrets;

use super::default_true;
use crate::middleware::ServerState;

mod grabs;
mod live;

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
    pub fatal_tracker_error_since: Option<DateTime<Utc>>,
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
            fatal_tracker_error_since: v.fatal_tracker_error_since,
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

#[derive(Deserialize, ToSchema)]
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

impl fmt::Debug for GrabReleaseBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GrabReleaseBody")
            .field("version_target_id", &self.version_target_id)
            .field("release_title", &self.release_title)
            .field("download_url", &redact_url_secrets(&self.download_url))
            .field("protocol", &self.protocol)
            .finish_non_exhaustive()
    }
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
    #[serde(default)]
    pub keep_open: bool,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct DelayedQueryParams {
    pub state: Option<DelayedGrabState>,
    pub media_item_id: Option<MediaItemId>,
    pub page: Option<u64>,
    pub page_size: Option<u64>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct QueueStatusResponse {
    pub total_count: usize,
    pub count: usize,
    pub unknown_count: usize,
    pub errors: bool,
    pub warnings: bool,
    pub unknown_errors: bool,
    pub unknown_warnings: bool,
}

impl From<QueueStatusView> for QueueStatusResponse {
    fn from(v: QueueStatusView) -> Self {
        Self {
            total_count: v.total_count,
            count: v.count,
            unknown_count: v.unknown_count,
            errors: v.errors,
            warnings: v.warnings,
            unknown_errors: v.unknown_errors,
            unknown_warnings: v.unknown_warnings,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct BulkRemoveQueueItem {
    pub client_id: DownloadClientId,
    pub external_id: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct BulkRemoveQueueBody {
    pub items: Vec<BulkRemoveQueueItem>,
    #[serde(default)]
    pub delete_files: bool,
    #[serde(default)]
    pub blocklist: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct BulkRemoveQueueResponse {
    pub removed: usize,
    pub failed: Vec<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct MarkFailedBody {
    #[serde(default = "default_true")]
    pub blocklist: bool,
    #[serde(default)]
    pub trigger_search: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MarkFailedResponse {
    pub blocklisted: bool,
    pub blocklist_entry_id: Option<BlocklistId>,
    pub version_target_id: Option<VersionTargetId>,
    pub media_item_id: Option<MediaItemId>,
    pub release_title: String,
    pub search_job_id: Option<JobId>,
}

impl MarkFailedResponse {
    pub(crate) fn from_result(r: MarkFailedResult, search_job_id: Option<JobId>) -> Self {
        Self {
            blocklisted: r.blocklisted,
            blocklist_entry_id: r.blocklist_entry_id,
            version_target_id: r.version_target_id,
            media_item_id: r.media_item_id,
            release_title: r.release_title,
            search_job_id,
        }
    }
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .merge(live::router())
        .merge(grabs::router())
}
