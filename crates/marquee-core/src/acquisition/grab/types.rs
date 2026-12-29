//! Data transfer structs and entity-to-view mappers for grabs and delayed holds.
//!
//! Owns `GrabReleaseRequest`, `TrackedDownloadView`, `PendingDelayedGrabView`, `GrabOutcome`,
//! `DelayedProcessSummary`, and `model_to_*_view` helpers. Does *not* own grab orchestration
//! (`acquisition::grab`) or validation (`acquisition::grab::validation`).
//! Invariant: view structs never expose encrypted or plaintext delayed `download_url` credentials.

use chrono::{DateTime, Utc};
use marquee_db::entities::{pending_delayed_grabs, tracked_downloads};
use marquee_domain::{
    DelayedGrabState, DownloadClientId, DownloadProtocol, DownloadState, EpisodeId, IndexerId,
    MediaItemId, PendingDelayedGrabId, TrackedDownloadId, VersionTargetId,
};
use serde::{Deserialize, Serialize};

use marquee_integrations::http::redact_url_secrets;

#[derive(Clone, Deserialize)]
pub struct GrabReleaseRequest {
    pub version_target_id: VersionTargetId,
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
    pub is_season_pack: bool,
    pub bypass_delay: bool,
    #[serde(default)]
    pub fallback_triggered: bool,
}

impl std::fmt::Debug for GrabReleaseRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GrabReleaseRequest")
            .field("version_target_id", &self.version_target_id)
            .field("episode_ids", &self.episode_ids)
            .field("release_title", &self.release_title)
            .field("download_url", &redact_url_secrets(&self.download_url))
            .field("protocol", &self.protocol)
            .field("indexer_id", &self.indexer_id)
            .field("indexer_name", &self.indexer_name)
            .field("download_client_id", &self.download_client_id)
            .field("quality", &self.quality)
            .field("custom_format_score", &self.custom_format_score)
            .field("size_bytes", &self.size_bytes)
            .field("info_hash", &self.info_hash)
            .field("is_season_pack", &self.is_season_pack)
            .field("bypass_delay", &self.bypass_delay)
            .field("fallback_triggered", &self.fallback_triggered)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct TrackedDownloadView {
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

#[derive(Debug, Clone, Serialize)]
pub struct PendingDelayedGrabView {
    pub id: PendingDelayedGrabId,
    pub delay_profile_id: Option<i64>,
    pub media_item_id: MediaItemId,
    pub version_target_id: VersionTargetId,
    pub indexer_id: Option<IndexerId>,
    pub indexer_name: Option<String>,
    pub download_client_id: Option<DownloadClientId>,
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

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum GrabOutcome {
    Grabbed(TrackedDownloadView),
    Delayed(PendingDelayedGrabView),
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct DelayedProcessSummary {
    pub checked: usize,
    pub grabbed: usize,
    pub failed: usize,
    pub skipped: usize,
}

pub(crate) fn model_to_tracked_view(
    r: tracked_downloads::Model,
    episode_ids: Vec<EpisodeId>,
) -> TrackedDownloadView {
    TrackedDownloadView {
        id: TrackedDownloadId::new(r.id),
        client_id: DownloadClientId::new(r.client_id.unwrap_or_default()),
        external_id: r.external_id,
        protocol: r
            .protocol
            .parse::<DownloadProtocol>()
            .unwrap_or(DownloadProtocol::Torrent),
        category: r.category,
        release_title: r.release_title,
        indexer_id: r.indexer_id.map(IndexerId::new),
        indexer_name: r.indexer_name,
        media_item_id: r.media_item_id.map(MediaItemId::new),
        version_target_id: r.version_target_id.map(VersionTargetId::new),
        quality: r.quality,
        custom_format_score: r.custom_format_score,
        size_bytes: r.size_bytes,
        state: r
            .state
            .parse::<DownloadState>()
            .unwrap_or(DownloadState::Queued),
        status_message: r.status_message,
        retry_count: r.retry_count,
        fallback_triggered: r.fallback_triggered,
        files_checked: r.files_checked,
        episode_ids,
        stalled_since: r.stalled_since.map(|dt| dt.with_timezone(&Utc)),
        fatal_tracker_error_since: r.fatal_tracker_error_since.map(|dt| dt.with_timezone(&Utc)),
        grabbed_at: r.grabbed_at.with_timezone(&Utc),
        imported_at: r.imported_at.map(|dt| dt.with_timezone(&Utc)),
        updated_at: r.updated_at.with_timezone(&Utc),
    }
}

pub(crate) fn model_to_delayed_view(
    r: pending_delayed_grabs::Model,
    episode_ids: Vec<EpisodeId>,
) -> PendingDelayedGrabView {
    PendingDelayedGrabView {
        id: PendingDelayedGrabId::new(r.id),
        delay_profile_id: r.delay_profile_id,
        media_item_id: MediaItemId::new(r.media_item_id),
        version_target_id: VersionTargetId::new(r.version_target_id),
        indexer_id: r.indexer_id.map(IndexerId::new),
        indexer_name: r.indexer_name,
        download_client_id: r.download_client_id.map(DownloadClientId::new),
        protocol: r
            .protocol
            .parse::<DownloadProtocol>()
            .unwrap_or(DownloadProtocol::Torrent),
        release_title: r.release_title,
        quality: r.quality,
        custom_format_score: r.custom_format_score,
        size_bytes: r.size_bytes,
        reason: r.reason,
        state: r
            .state
            .parse::<DelayedGrabState>()
            .unwrap_or(DelayedGrabState::Pending),
        episode_ids,
        published_at: r.published_at.with_timezone(&Utc),
        grab_after_at: r.grab_after_at.with_timezone(&Utc),
        created_at: r.created_at.with_timezone(&Utc),
        updated_at: r.updated_at.with_timezone(&Utc),
    }
}
