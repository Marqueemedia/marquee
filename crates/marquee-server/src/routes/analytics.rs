//! Read-only Library Codec, HDR, Resolution, Audio, Bitrate, and Health Analytics endpoint.
//!
//! Owns `GET /api/v1/analytics/library` delegating strictly to `ReadModelService::get_library_analytics`.
//! Does *not* perform DB writes, filesystem probing, or mutation actions.
//! Invariants: requires `library.view` (`RequireLibraryView`); `outlier_limit` is clamped `1..=50`.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Query, State};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use marquee_core::{
    AnalyticsBucket, AnalyticsOutlierRow, LibraryAnalyticsView, LibraryStorageSummary,
};
use marquee_domain::{LibraryId, MediaFileId, MediaItemId, VersionTargetId};

use crate::error::ApiError;
use crate::middleware::{RequireLibraryView, ServerState};

#[derive(Debug, Deserialize, IntoParams)]
pub struct LibraryAnalyticsQuery {
    pub library_id: Option<LibraryId>,
    pub limit: Option<usize>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AnalyticsBucketResponse {
    pub label: String,
    pub file_count: u64,
    pub size_bytes: u64,
}

impl From<AnalyticsBucket> for AnalyticsBucketResponse {
    fn from(v: AnalyticsBucket) -> Self {
        Self {
            label: v.label,
            file_count: v.file_count,
            size_bytes: v.size_bytes,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct LibraryStorageSummaryResponse {
    pub library_id: LibraryId,
    pub library_name: String,
    pub media_type: String,
    pub file_count: u64,
    pub size_bytes: u64,
}

impl From<LibraryStorageSummary> for LibraryStorageSummaryResponse {
    fn from(v: LibraryStorageSummary) -> Self {
        Self {
            library_id: v.library_id,
            library_name: v.library_name,
            media_type: v.media_type,
            file_count: v.file_count,
            size_bytes: v.size_bytes,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AnalyticsOutlierResponse {
    pub media_file_id: MediaFileId,
    pub media_item_id: MediaItemId,
    pub version_target_id: VersionTargetId,
    pub library_id: LibraryId,
    pub library_name: String,
    pub media_type: String,
    pub title: String,
    pub year: Option<i32>,
    pub relative_path: String,
    pub size_bytes: u64,
    pub resolution: Option<String>,
    pub video_codec: Option<String>,
    pub hdr_format: Option<String>,
    pub audio_codec: Option<String>,
    pub duration_secs: Option<u64>,
    pub mb_per_minute: Option<f64>,
    pub is_legacy_codec: bool,
}

impl From<AnalyticsOutlierRow> for AnalyticsOutlierResponse {
    fn from(v: AnalyticsOutlierRow) -> Self {
        Self {
            media_file_id: v.media_file_id,
            media_item_id: v.media_item_id,
            version_target_id: v.version_target_id,
            library_id: v.library_id,
            library_name: v.library_name,
            media_type: v.media_type,
            title: v.title,
            year: v.year,
            relative_path: v.relative_path,
            size_bytes: v.size_bytes,
            resolution: v.resolution,
            video_codec: v.video_codec,
            hdr_format: v.hdr_format,
            audio_codec: v.audio_codec,
            duration_secs: v.duration_secs,
            mb_per_minute: v.mb_per_minute,
            is_legacy_codec: v.is_legacy_codec,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct LibraryAnalyticsResponse {
    pub library_id: Option<LibraryId>,
    pub total_files: u64,
    pub total_size_bytes: u64,
    pub total_targets_with_files: u64,
    pub legacy_codec_files: u64,
    pub legacy_codec_bytes: u64,
    pub missing_subtitle_files: u64,
    pub missing_audio_lang_files: u64,
    pub unprobed_files: u64,
    pub video_codecs: Vec<AnalyticsBucketResponse>,
    pub hdr_formats: Vec<AnalyticsBucketResponse>,
    pub resolutions: Vec<AnalyticsBucketResponse>,
    pub audio_codecs: Vec<AnalyticsBucketResponse>,
    pub libraries: Vec<LibraryStorageSummaryResponse>,
    pub largest_files: Vec<AnalyticsOutlierResponse>,
    pub highest_bitrate_files: Vec<AnalyticsOutlierResponse>,
    pub unprobed_sample: Vec<AnalyticsOutlierResponse>,
}

impl From<LibraryAnalyticsView> for LibraryAnalyticsResponse {
    fn from(v: LibraryAnalyticsView) -> Self {
        Self {
            library_id: v.library_id,
            total_files: v.total_files,
            total_size_bytes: v.total_size_bytes,
            total_targets_with_files: v.total_targets_with_files,
            legacy_codec_files: v.legacy_codec_files,
            legacy_codec_bytes: v.legacy_codec_bytes,
            missing_subtitle_files: v.missing_subtitle_files,
            missing_audio_lang_files: v.missing_audio_lang_files,
            unprobed_files: v.unprobed_files,
            video_codecs: v.video_codecs.into_iter().map(Into::into).collect(),
            hdr_formats: v.hdr_formats.into_iter().map(Into::into).collect(),
            resolutions: v.resolutions.into_iter().map(Into::into).collect(),
            audio_codecs: v.audio_codecs.into_iter().map(Into::into).collect(),
            libraries: v.libraries.into_iter().map(Into::into).collect(),
            largest_files: v.largest_files.into_iter().map(Into::into).collect(),
            highest_bitrate_files: v.highest_bitrate_files.into_iter().map(Into::into).collect(),
            unprobed_sample: v.unprobed_sample.into_iter().map(Into::into).collect(),
        }
    }
}

#[utoipa::path(
    get,
    path = "/analytics/library",
    tag = "Analytics",
    params(LibraryAnalyticsQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Library codec, HDR, audio, bitrate, and health analytics", body = LibraryAnalyticsResponse))
)]
async fn get_library_analytics(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(_principal): RequireLibraryView,
    Query(q): Query<LibraryAnalyticsQuery>,
) -> Result<Json<LibraryAnalyticsResponse>, ApiError> {
    let view = state
        .runtime
        .read_models
        .get_library_analytics(q.library_id, q.limit.unwrap_or(20))
        .await?;
    Ok(Json(view.into()))
}

pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new().routes(routes!(get_library_analytics))
}
