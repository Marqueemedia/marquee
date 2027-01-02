//! Settings, quota, policy, request-option, and workflow DTOs for the `requests` sidecar.
//!
//! Owns `RequestSettings`, `UserQuotaStatus`, `RoleRequestPolicyView`, `UserRequestPolicyView`,
//! `RequestOptionsView`, `MediaRequestView`, and request create/approve/decline inputs. Does *not*
//! own policy evaluation (`requests::policy`) or persistence (`requests::service`).
//! Invariants: quota defaults align with `marquee_domain::DEFAULT_QUOTA_WINDOW_DAYS`.

use chrono::{DateTime, Utc};
use marquee_domain::{
    DEFAULT_QUOTA_WINDOW_DAYS, LibraryId, MediaItemId, MediaRequestId, MediaRequestSeasonId,
    MediaType, QualityProfileId, QuotaGlobalDefaults, QuotaOverrideSpec, RequestSource,
    RequestStatus, RoleId, RoleProfileGrantSpec, TvQuotaMode, UserId, UserProfileGrantOverrideSpec,
    VersionTargetId,
};
use serde::{Deserialize, Serialize};

fn default_true() -> bool {
    true
}

fn default_window_days() -> i32 {
    DEFAULT_QUOTA_WINDOW_DAYS
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestSettings {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Global default movie request cap per window (`0` = unlimited).
    #[serde(default)]
    pub movie_limit: i32,
    #[serde(default = "default_window_days")]
    pub movie_window_days: i32,
    /// Global default TV/Anime request cap per window (`0` = unlimited).
    #[serde(default)]
    pub tv_limit: i32,
    #[serde(default = "default_window_days")]
    pub tv_window_days: i32,
    #[serde(default)]
    pub tv_quota_mode: TvQuotaMode,
    #[serde(default = "default_true")]
    pub allow_requester_note: bool,
    #[serde(default = "default_true")]
    pub auto_search_on_approve: bool,
}

impl Default for RequestSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            movie_limit: 0,
            movie_window_days: DEFAULT_QUOTA_WINDOW_DAYS,
            tv_limit: 0,
            tv_window_days: DEFAULT_QUOTA_WINDOW_DAYS,
            tv_quota_mode: TvQuotaMode::Series,
            allow_requester_note: true,
            auto_search_on_approve: true,
        }
    }
}

impl RequestSettings {
    pub fn quota_defaults(&self) -> QuotaGlobalDefaults {
        QuotaGlobalDefaults {
            movie_limit: self.movie_limit,
            movie_window_days: self.movie_window_days,
            tv_limit: self.tv_limit,
            tv_window_days: self.tv_window_days,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct UpdateRequestSettingsInput {
    pub enabled: Option<bool>,
    pub movie_limit: Option<i32>,
    pub movie_window_days: Option<i32>,
    pub tv_limit: Option<i32>,
    pub tv_window_days: Option<i32>,
    pub tv_quota_mode: Option<TvQuotaMode>,
    pub allow_requester_note: Option<bool>,
    pub auto_search_on_approve: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotaBucketUsage {
    pub limit: i32,
    pub window_days: i32,
    pub used: i32,
    pub remaining: Option<i32>,
    pub unlimited: bool,
    pub resets_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserQuotaStatus {
    pub movie: QuotaBucketUsage,
    pub tv: QuotaBucketUsage,
    pub tv_quota_mode: TvQuotaMode,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoleRequestPolicyView {
    pub role_id: RoleId,
    pub role_name: String,
    pub is_system: bool,
    pub permissions: Vec<String>,
    pub profile_grants: Vec<RoleProfileGrantSpec>,
    pub quota: QuotaOverrideSpec,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpdateRoleRequestPolicyInput {
    pub profile_grants: Vec<RoleProfileGrantSpec>,
    pub quota: QuotaOverrideSpec,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserRequestPolicyView {
    pub user_id: UserId,
    pub username: String,
    pub email: Option<String>,
    pub disabled: bool,
    pub role_ids: Vec<RoleId>,
    pub roles: Vec<String>,
    pub auth_providers: Vec<String>,
    pub plex_watchlist_connected: bool,
    pub plex_token_stale: bool,
    pub profile_overrides: Vec<UserProfileGrantOverrideSpec>,
    pub quota_override: QuotaOverrideSpec,
    pub quota_usage: UserQuotaStatus,
    pub plex_auto_request_movies: bool,
    pub plex_auto_request_tv: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpdateUserRequestPolicyInput {
    pub profile_overrides: Vec<UserProfileGrantOverrideSpec>,
    pub quota_override: QuotaOverrideSpec,
    #[serde(default)]
    pub plex_auto_request_movies: Option<bool>,
    #[serde(default)]
    pub plex_auto_request_tv: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserRequestPreferencesView {
    pub plex_auto_request_movies: bool,
    pub plex_auto_request_tv: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct UpdateUserRequestPreferencesInput {
    pub plex_auto_request_movies: Option<bool>,
    pub plex_auto_request_tv: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GrantedProfileOption {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeasonRequestOptionStatus {
    Available,
    PartiallyAvailable,
    Requested,
    Unrequested,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeasonProfileStatus {
    pub quality_profile_id: QualityProfileId,
    pub status: SeasonRequestOptionStatus,
    pub request_id: Option<MediaRequestId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeasonRequestOption {
    pub season_number: i32,
    pub name: Option<String>,
    pub episode_count: Option<i32>,
    pub air_date: Option<String>,
    pub profiles: Vec<SeasonProfileStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissingPrequelView {
    pub media_type: MediaType,
    pub tmdb_id: i32,
    pub title: String,
    pub year: Option<i32>,
    pub release_date: Option<String>,
    pub poster_url: Option<String>,
    pub collection_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestOptionsView {
    pub requests_enabled: bool,
    pub allow_requester_note: bool,
    pub media_type: MediaType,
    pub tmdb_id: i32,
    pub in_library: bool,
    pub media_item_id: Option<MediaItemId>,
    #[serde(default)]
    pub is_daily_series: bool,
    #[serde(default)]
    pub missing_prequels: Vec<MissingPrequelView>,
    pub profiles: Vec<GrantedProfileOption>,
    pub seasons: Vec<SeasonRequestOption>,
    pub quota: UserQuotaStatus,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateRequestInput {
    pub media_type: MediaType,
    pub tmdb_id: i32,
    #[serde(default)]
    pub tvdb_id: Option<i32>,
    #[serde(default)]
    pub imdb_id: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub year: Option<i32>,
    #[serde(default)]
    pub poster_url: Option<String>,
    pub quality_profile_id: QualityProfileId,
    /// Only honored for principals holding `requests.manage`.
    #[serde(default)]
    pub target_library_id: Option<LibraryId>,
    /// Required for `series`/`anime` unless `all_seasons` is true. Ignored for `movie`.
    #[serde(default)]
    pub seasons: Vec<i32>,
    /// Convenience flag for `series`/`anime` to request all known non-special seasons (`> 0`).
    #[serde(default)]
    pub all_seasons: bool,
    #[serde(default)]
    pub monitor_future_seasons: bool,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub source: RequestSource,
    /// Optional earlier franchise/prequel TMDB IDs requested atomically with the primary item.
    #[serde(default)]
    pub also_request_prequel_tmdb_ids: Vec<i32>,
    /// Optional target user when a manager (`requests.manage`) submits on behalf of someone else.
    #[serde(default)]
    pub on_behalf_of_user_id: Option<UserId>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct UpdateRequestInput {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BulkRequestAction {
    Approve,
    Decline,
    Delete,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BulkRequestActionInput {
    pub action: BulkRequestAction,
    pub request_ids: Vec<MediaRequestId>,
    #[serde(default)]
    pub decline_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BulkRequestActionItemResult {
    pub request_id: MediaRequestId,
    pub ok: bool,
    pub status: Option<RequestStatus>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BulkRequestActionResult {
    pub action: BulkRequestAction,
    pub succeeded: usize,
    pub failed: usize,
    pub results: Vec<BulkRequestActionItemResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequesterOptionView {
    pub user_id: UserId,
    pub username: String,
    pub disabled: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ApproveRequestInput {
    pub quality_profile_id: Option<QualityProfileId>,
    pub target_library_id: Option<LibraryId>,
    pub seasons: Option<Vec<i32>>,
    pub monitor_future_seasons: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct DeclineRequestInput {
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RequestFilter {
    pub status: Option<RequestStatus>,
    pub media_type: Option<MediaType>,
    pub user_id: Option<UserId>,
    #[serde(default)]
    pub mine: bool,
    pub tmdb_id: Option<i32>,
    #[serde(default)]
    pub q: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestSeasonView {
    pub id: MediaRequestSeasonId,
    pub season_number: i32,
    pub status: RequestStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaRequestView {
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
    pub seasons: Vec<RequestSeasonView>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RequestSummaryView {
    pub total: u64,
    pub pending: u64,
    pub approved: u64,
    pub processing: u64,
    pub partially_available: u64,
    pub available: u64,
    pub declined: u64,
    pub cancelled: u64,
    pub failed: u64,
}
