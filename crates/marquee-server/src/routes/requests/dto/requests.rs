//! OpenAPI wire DTOs for `/api/v1/requests/*` (submissions, views, quotas, and options).
//!
//! Owns request query/body/response schemas and `From` conversions from `marquee-core` view types.
//! Does *not* own request policy DTOs (`policies`) or HTTP handlers (`super::handlers`).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use marquee_core::{
    BulkRequestAction, BulkRequestActionItemResult, BulkRequestActionResult, GrantedProfileOption,
    MediaRequestView, QuotaBucketUsage, RequestOptionsView, RequestSeasonView, RequestSummaryView,
    RequesterOptionView, SeasonProfileStatus, SeasonRequestOption, SeasonRequestOptionStatus,
    UserQuotaStatus,
};
use marquee_domain::{
    LibraryId, MediaItemId, MediaRequestId, MediaRequestSeasonId, MediaType, QualityProfileId,
    RequestSource, RequestStatus, TvQuotaMode, UserId, VersionTargetId,
};

#[derive(Debug, Serialize, ToSchema)]
pub struct RequestSeasonResponse {
    pub id: MediaRequestSeasonId,
    pub season_number: i32,
    pub status: RequestStatus,
}

impl From<RequestSeasonView> for RequestSeasonResponse {
    fn from(v: RequestSeasonView) -> Self {
        Self {
            id: v.id,
            season_number: v.season_number,
            status: v.status,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MediaRequestResponse {
    pub id: MediaRequestId,
    pub user_id: UserId,
    pub username: String,
    pub media_type: MediaType,
    pub tmdb_id: i32,
    pub tvdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub title: String,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
    pub quality_profile_id: QualityProfileId,
    pub quality_profile_name: String,
    pub target_library_id: Option<LibraryId>,
    pub media_item_id: Option<MediaItemId>,
    pub version_target_id: Option<VersionTargetId>,
    pub status: RequestStatus,
    pub source: RequestSource,
    pub monitor_future_seasons: bool,
    pub note: Option<String>,
    pub reviewed_by: Option<UserId>,
    pub reviewed_by_username: Option<String>,
    pub reviewed_at: Option<DateTime<Utc>>,
    pub decline_reason: Option<String>,
    pub failure_reason: Option<String>,
    pub seasons: Vec<RequestSeasonResponse>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<MediaRequestView> for MediaRequestResponse {
    fn from(v: MediaRequestView) -> Self {
        Self {
            id: v.id,
            user_id: v.user_id,
            username: v.username,
            media_type: v.media_type,
            tmdb_id: v.tmdb_id,
            tvdb_id: v.tvdb_id,
            imdb_id: v.imdb_id,
            title: v.title,
            year: v.year,
            poster_url: v.poster_url,
            quality_profile_id: v.quality_profile_id,
            quality_profile_name: v.quality_profile_name,
            target_library_id: v.target_library_id,
            media_item_id: v.media_item_id,
            version_target_id: v.version_target_id,
            status: v.status,
            source: v.source,
            monitor_future_seasons: v.monitor_future_seasons,
            note: v.note,
            reviewed_by: v.reviewed_by,
            reviewed_by_username: v.reviewed_by_username,
            reviewed_at: v.reviewed_at,
            decline_reason: v.decline_reason,
            failure_reason: v.failure_reason,
            seasons: v.seasons.into_iter().map(Into::into).collect(),
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RequestSummaryResponse {
    pub total: u64,
    pub pending: u64,
    pub approved: u64,
    pub processing: u64,
    pub partially_available: u64,
    pub available: u64,
    pub declined: u64,
    pub cancelled: u64,
    pub failed: u64,
    pub my_total: u64,
    pub my_pending: u64,
}

impl RequestSummaryResponse {
    pub(in crate::routes::requests) fn from_summaries(
        scope: RequestSummaryView,
        mine: RequestSummaryView,
    ) -> Self {
        Self {
            total: scope.total,
            pending: scope.pending,
            approved: scope.approved,
            processing: scope.processing,
            partially_available: scope.partially_available,
            available: scope.available,
            declined: scope.declined,
            cancelled: scope.cancelled,
            failed: scope.failed,
            my_total: mine.total,
            my_pending: mine.pending,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct QuotaBucketUsageResponse {
    pub limit: i32,
    pub window_days: i32,
    pub used: i32,
    pub remaining: Option<i32>,
    pub unlimited: bool,
    pub resets_at: Option<DateTime<Utc>>,
}

impl From<QuotaBucketUsage> for QuotaBucketUsageResponse {
    fn from(v: QuotaBucketUsage) -> Self {
        Self {
            limit: v.limit,
            window_days: v.window_days,
            used: v.used,
            remaining: v.remaining,
            unlimited: v.unlimited,
            resets_at: v.resets_at,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct UserQuotaStatusResponse {
    pub movie: QuotaBucketUsageResponse,
    pub tv: QuotaBucketUsageResponse,
    pub tv_quota_mode: TvQuotaMode,
}

impl From<UserQuotaStatus> for UserQuotaStatusResponse {
    fn from(v: UserQuotaStatus) -> Self {
        Self {
            movie: v.movie.into(),
            tv: v.tv.into(),
            tv_quota_mode: v.tv_quota_mode,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct GrantedProfileOptionResponse {
    pub quality_profile_id: QualityProfileId,
    pub name: String,
    pub auto_approve: bool,
    pub already_available: bool,
    pub already_requested: bool,
    pub existing_request_status: Option<RequestStatus>,
    pub existing_target_id: Option<VersionTargetId>,
    #[serde(default)]
    pub is_daily_preset: bool,
}

impl From<GrantedProfileOption> for GrantedProfileOptionResponse {
    fn from(v: GrantedProfileOption) -> Self {
        Self {
            quality_profile_id: v.quality_profile_id,
            name: v.name,
            auto_approve: v.auto_approve,
            already_available: v.already_available,
            already_requested: v.already_requested,
            existing_request_status: v.existing_request_status,
            existing_target_id: v.existing_target_id,
            is_daily_preset: v.is_daily_preset,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SeasonRequestOptionStatusDto {
    Available,
    PartiallyAvailable,
    Requested,
    Unrequested,
}

impl From<SeasonRequestOptionStatus> for SeasonRequestOptionStatusDto {
    fn from(v: SeasonRequestOptionStatus) -> Self {
        match v {
            SeasonRequestOptionStatus::Available => Self::Available,
            SeasonRequestOptionStatus::PartiallyAvailable => Self::PartiallyAvailable,
            SeasonRequestOptionStatus::Requested => Self::Requested,
            SeasonRequestOptionStatus::Unrequested => Self::Unrequested,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SeasonProfileStatusResponse {
    pub quality_profile_id: QualityProfileId,
    pub status: SeasonRequestOptionStatusDto,
    pub request_id: Option<MediaRequestId>,
}

impl From<SeasonProfileStatus> for SeasonProfileStatusResponse {
    fn from(v: SeasonProfileStatus) -> Self {
        Self {
            quality_profile_id: v.quality_profile_id,
            status: v.status.into(),
            request_id: v.request_id,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SeasonRequestOptionResponse {
    pub season_number: i32,
    pub name: Option<String>,
    pub episode_count: Option<i32>,
    pub air_date: Option<String>,
    pub profiles: Vec<SeasonProfileStatusResponse>,
}

impl From<SeasonRequestOption> for SeasonRequestOptionResponse {
    fn from(v: SeasonRequestOption) -> Self {
        Self {
            season_number: v.season_number,
            name: v.name,
            episode_count: v.episode_count,
            air_date: v.air_date,
            profiles: v.profiles.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MissingPrequelResponse {
    pub media_type: MediaType,
    pub tmdb_id: i32,
    pub title: String,
    pub year: Option<i32>,
    pub release_date: Option<String>,
    pub poster_url: Option<String>,
    pub collection_name: Option<String>,
}

impl From<marquee_core::MissingPrequelView> for MissingPrequelResponse {
    fn from(v: marquee_core::MissingPrequelView) -> Self {
        Self {
            media_type: v.media_type,
            tmdb_id: v.tmdb_id,
            title: v.title,
            year: v.year,
            release_date: v.release_date,
            poster_url: v.poster_url,
            collection_name: v.collection_name,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RequestOptionsResponse {
    pub requests_enabled: bool,
    pub allow_requester_note: bool,
    pub media_type: MediaType,
    pub tmdb_id: i32,
    pub in_library: bool,
    pub media_item_id: Option<MediaItemId>,
    #[serde(default)]
    pub is_daily_series: bool,
    #[serde(default)]
    pub missing_prequels: Vec<MissingPrequelResponse>,
    pub profiles: Vec<GrantedProfileOptionResponse>,
    pub seasons: Vec<SeasonRequestOptionResponse>,
    pub quota: UserQuotaStatusResponse,
}

impl From<RequestOptionsView> for RequestOptionsResponse {
    fn from(v: RequestOptionsView) -> Self {
        Self {
            requests_enabled: v.requests_enabled,
            allow_requester_note: v.allow_requester_note,
            media_type: v.media_type,
            tmdb_id: v.tmdb_id,
            in_library: v.in_library,
            media_item_id: v.media_item_id,
            is_daily_series: v.is_daily_series,
            missing_prequels: v.missing_prequels.into_iter().map(Into::into).collect(),
            profiles: v.profiles.into_iter().map(Into::into).collect(),
            seasons: v.seasons.into_iter().map(Into::into).collect(),
            quota: v.quota.into(),
        }
    }
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct ListRequestsQuery {
    pub status: Option<RequestStatus>,
    pub media_type: Option<MediaType>,
    pub user_id: Option<UserId>,
    #[serde(default)]
    pub mine: bool,
    pub tmdb_id: Option<i32>,
    pub q: Option<String>,
    pub page: Option<u64>,
    pub page_size: Option<u64>,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct RequestOptionsQuery {
    pub media_type: MediaType,
    pub tmdb_id: i32,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateRequestBody {
    pub media_type: MediaType,
    pub tmdb_id: i32,
    pub tvdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub title: Option<String>,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
    pub quality_profile_id: QualityProfileId,
    pub target_library_id: Option<LibraryId>,
    #[serde(default)]
    pub seasons: Vec<i32>,
    #[serde(default)]
    pub all_seasons: bool,
    #[serde(default)]
    pub monitor_future_seasons: bool,
    pub note: Option<String>,
    #[serde(default)]
    pub also_request_prequel_tmdb_ids: Vec<i32>,
    pub on_behalf_of_user_id: Option<UserId>,
}

#[derive(Debug, Default, Deserialize, ToSchema)]
pub struct UpdateRequestBody {
    pub quality_profile_id: Option<QualityProfileId>,
    pub target_library_id: Option<LibraryId>,
    #[serde(default)]
    pub clear_target_library: bool,
    pub seasons: Option<Vec<i32>>,
    pub monitor_future_seasons: Option<bool>,
    pub note: Option<String>,
    #[serde(default)]
    pub clear_note: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BulkRequestActionDto {
    Approve,
    Decline,
    Delete,
}

impl From<BulkRequestActionDto> for BulkRequestAction {
    fn from(v: BulkRequestActionDto) -> Self {
        match v {
            BulkRequestActionDto::Approve => Self::Approve,
            BulkRequestActionDto::Decline => Self::Decline,
            BulkRequestActionDto::Delete => Self::Delete,
        }
    }
}

impl From<BulkRequestAction> for BulkRequestActionDto {
    fn from(v: BulkRequestAction) -> Self {
        match v {
            BulkRequestAction::Approve => Self::Approve,
            BulkRequestAction::Decline => Self::Decline,
            BulkRequestAction::Delete => Self::Delete,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct BulkRequestActionBody {
    pub action: BulkRequestActionDto,
    pub request_ids: Vec<MediaRequestId>,
    pub decline_reason: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct BulkRequestActionItemResponse {
    pub request_id: MediaRequestId,
    pub ok: bool,
    pub status: Option<RequestStatus>,
    pub error: Option<String>,
}

impl From<BulkRequestActionItemResult> for BulkRequestActionItemResponse {
    fn from(v: BulkRequestActionItemResult) -> Self {
        Self {
            request_id: v.request_id,
            ok: v.ok,
            status: v.status,
            error: v.error,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct BulkRequestActionResponse {
    pub action: BulkRequestActionDto,
    pub succeeded: usize,
    pub failed: usize,
    pub results: Vec<BulkRequestActionItemResponse>,
}

impl From<BulkRequestActionResult> for BulkRequestActionResponse {
    fn from(v: BulkRequestActionResult) -> Self {
        Self {
            action: v.action.into(),
            succeeded: v.succeeded,
            failed: v.failed,
            results: v.results.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RequesterOptionResponse {
    pub user_id: UserId,
    pub username: String,
    pub disabled: bool,
}

impl From<RequesterOptionView> for RequesterOptionResponse {
    fn from(v: RequesterOptionView) -> Self {
        Self {
            user_id: v.user_id,
            username: v.username,
            disabled: v.disabled,
        }
    }
}

#[derive(Debug, Default, Deserialize, ToSchema)]
pub struct ApproveRequestBody {
    pub quality_profile_id: Option<QualityProfileId>,
    pub target_library_id: Option<LibraryId>,
    pub seasons: Option<Vec<i32>>,
    pub monitor_future_seasons: Option<bool>,
}

#[derive(Debug, Default, Deserialize, ToSchema)]
pub struct DeclineRequestBody {
    pub reason: Option<String>,
}
