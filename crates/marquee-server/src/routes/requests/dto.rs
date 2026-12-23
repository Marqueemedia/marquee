//! OpenAPI (`utoipa::ToSchema`) request/response DTOs for `/api/v1/requests`, invites, and watchlists.
//!
//! Owns HTTP wire types and `From` conversions from `marquee-core` view structs.
//! Does *not* contain route handlers (`handlers`, `policies`, `invites`, `watchlist`, `account_links`)
//! or business validation logic (`marquee-core`).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use marquee_core::{
    GrantedProfileOption, InviteStatus, MdbListAccountLinkStatus, MediaRequestView,
    PlexAccountLinkPollResponse, PlexAccountLinkStatus, PlexLoginPinResponse, QuotaBucketUsage,
    RequestOptionsView, RequestSeasonView, RequestSettings, RequestSummaryView,
    RoleRequestPolicyView, SeasonProfileStatus, SeasonRequestOption, SeasonRequestOptionStatus,
    TraktAccountLinkStatus, TraktDeviceLinkPollOutcome, TraktDeviceLinkStart, UserInviteView,
    UserQuotaStatus, UserRequestPolicyView, UserRequestPreferencesView, WatchlistItemView,
    WatchlistSettings,
};
use marquee_domain::{
    LibraryId, MediaItemId, MediaRequestId, MediaRequestSeasonId, MediaType, QualityProfileId,
    QuotaOverrideSpec, RequestSource, RequestStatus, RoleId, RoleProfileGrantSpec, TvQuotaMode,
    UserId, UserInviteId, UserProfileGrantOverrideSpec, VersionTargetId, WatchlistSource,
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
    pub(super) fn from_summaries(scope: RequestSummaryView, mine: RequestSummaryView) -> Self {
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
pub struct RequestOptionsResponse {
    pub requests_enabled: bool,
    pub allow_requester_note: bool,
    pub media_type: MediaType,
    pub tmdb_id: i32,
    pub in_library: bool,
    pub media_item_id: Option<MediaItemId>,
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
            profiles: v.profiles.into_iter().map(Into::into).collect(),
            seasons: v.seasons.into_iter().map(Into::into).collect(),
            quota: v.quota.into(),
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct WatchlistItemResponse {
    pub media_type: MediaType,
    pub tmdb_id: i32,
    pub tvdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub title: String,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
    pub sources: Vec<WatchlistSource>,
    pub added_at: DateTime<Utc>,
    pub in_library: bool,
    pub media_item_id: Option<MediaItemId>,
    pub available_profile_ids: Vec<QualityProfileId>,
    pub request_status: Option<RequestStatus>,
    pub request_id: Option<MediaRequestId>,
}

impl From<WatchlistItemView> for WatchlistItemResponse {
    fn from(v: WatchlistItemView) -> Self {
        Self {
            media_type: v.media_type,
            tmdb_id: v.tmdb_id,
            tvdb_id: v.tvdb_id,
            imdb_id: v.imdb_id,
            title: v.title,
            year: v.year,
            poster_url: v.poster_url,
            sources: v.sources,
            added_at: v.added_at,
            in_library: v.in_library,
            media_item_id: v.media_item_id,
            available_profile_ids: v.available_profile_ids,
            request_status: v.request_status,
            request_id: v.request_id,
        }
    }
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct RequestSettingsResponse {
    pub enabled: bool,
    pub movie_limit: i32,
    pub movie_window_days: i32,
    pub tv_limit: i32,
    pub tv_window_days: i32,
    pub tv_quota_mode: TvQuotaMode,
    pub allow_requester_note: bool,
    pub auto_search_on_approve: bool,
    pub plex_watchlist_sync_enabled: bool,
    pub plex_watchlist_sync_interval_secs: i64,
}

impl RequestSettingsResponse {
    pub fn from_parts(req: RequestSettings, wl: WatchlistSettings) -> Self {
        Self {
            enabled: req.enabled,
            movie_limit: req.movie_limit,
            movie_window_days: req.movie_window_days,
            tv_limit: req.tv_limit,
            tv_window_days: req.tv_window_days,
            tv_quota_mode: req.tv_quota_mode,
            allow_requester_note: req.allow_requester_note,
            auto_search_on_approve: req.auto_search_on_approve,
            plex_watchlist_sync_enabled: wl.plex_watchlist_sync_enabled,
            plex_watchlist_sync_interval_secs: i64::from(wl.plex_watchlist_sync_interval_secs),
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateRequestSettingsBody {
    pub enabled: Option<bool>,
    pub movie_limit: Option<i32>,
    pub movie_window_days: Option<i32>,
    pub tv_limit: Option<i32>,
    pub tv_window_days: Option<i32>,
    pub tv_quota_mode: Option<TvQuotaMode>,
    pub allow_requester_note: Option<bool>,
    pub auto_search_on_approve: Option<bool>,
    pub plex_watchlist_sync_enabled: Option<bool>,
    pub plex_watchlist_sync_interval_secs: Option<i64>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RoleRequestPolicyResponse {
    pub role_id: RoleId,
    pub role_name: String,
    pub is_system: bool,
    pub permissions: Vec<String>,
    pub profile_grants: Vec<RoleProfileGrantSpec>,
    pub quota: QuotaOverrideSpec,
}

impl From<RoleRequestPolicyView> for RoleRequestPolicyResponse {
    fn from(v: RoleRequestPolicyView) -> Self {
        Self {
            role_id: v.role_id,
            role_name: v.role_name,
            is_system: v.is_system,
            permissions: v.permissions,
            profile_grants: v.profile_grants,
            quota: v.quota,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateRoleRequestPolicyBody {
    #[serde(default)]
    pub profile_grants: Vec<RoleProfileGrantSpec>,
    #[serde(default)]
    pub quota: QuotaOverrideSpec,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct UserRequestPolicyResponse {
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
    pub quota_usage: UserQuotaStatusResponse,
    pub plex_auto_request_movies: bool,
    pub plex_auto_request_tv: bool,
}

impl From<UserRequestPolicyView> for UserRequestPolicyResponse {
    fn from(v: UserRequestPolicyView) -> Self {
        Self {
            user_id: v.user_id,
            username: v.username,
            email: v.email,
            disabled: v.disabled,
            role_ids: v.role_ids,
            roles: v.roles,
            auth_providers: v.auth_providers,
            plex_watchlist_connected: v.plex_watchlist_connected,
            plex_token_stale: v.plex_token_stale,
            profile_overrides: v.profile_overrides,
            quota_override: v.quota_override,
            quota_usage: v.quota_usage.into(),
            plex_auto_request_movies: v.plex_auto_request_movies,
            plex_auto_request_tv: v.plex_auto_request_tv,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum InviteStatusDto {
    Active,
    UsedUp,
    Expired,
    Revoked,
}

impl From<InviteStatus> for InviteStatusDto {
    fn from(v: InviteStatus) -> Self {
        match v {
            InviteStatus::Active => Self::Active,
            InviteStatus::UsedUp => Self::UsedUp,
            InviteStatus::Expired => Self::Expired,
            InviteStatus::Revoked => Self::Revoked,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct InviteEmailStatusResponse {
    pub smtp_configured: bool,
    pub public_url_configured: bool,
}

#[derive(Serialize, ToSchema)]
pub struct UserInviteResponse {
    pub id: UserInviteId,
    pub code: Option<String>,
    pub label: Option<String>,
    pub role_id: RoleId,
    pub role_name: String,
    pub allow_local: bool,
    pub allow_plex: bool,
    pub profile_overrides: Vec<UserProfileGrantOverrideSpec>,
    pub quota_override: QuotaOverrideSpec,
    pub plex_auto_request_movies: bool,
    pub plex_auto_request_tv: bool,
    pub max_uses: Option<i32>,
    pub uses_count: i32,
    pub expires_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub status: InviteStatusDto,
    pub created_by_user_id: Option<UserId>,
    pub created_by_username: Option<String>,
    pub created_at: DateTime<Utc>,
    pub target_plex_id: Option<String>,
    pub target_plex_username: Option<String>,
    pub target_plex_email: Option<String>,
}

impl std::fmt::Debug for UserInviteResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UserInviteResponse")
            .field("id", &self.id)
            .field("code", &self.code.as_ref().map(|_| "[REDACTED]"))
            .field("label", &self.label)
            .field("role_id", &self.role_id)
            .field("role_name", &self.role_name)
            .field("allow_local", &self.allow_local)
            .field("allow_plex", &self.allow_plex)
            .field("profile_overrides", &self.profile_overrides)
            .field("quota_override", &self.quota_override)
            .field("plex_auto_request_movies", &self.plex_auto_request_movies)
            .field("plex_auto_request_tv", &self.plex_auto_request_tv)
            .field("max_uses", &self.max_uses)
            .field("uses_count", &self.uses_count)
            .field("expires_at", &self.expires_at)
            .field("revoked_at", &self.revoked_at)
            .field("status", &self.status)
            .field("created_by_user_id", &self.created_by_user_id)
            .field("created_by_username", &self.created_by_username)
            .field("created_at", &self.created_at)
            .field("target_plex_id", &self.target_plex_id)
            .field("target_plex_username", &self.target_plex_username)
            .field("target_plex_email", &self.target_plex_email)
            .finish()
    }
}

impl From<UserInviteView> for UserInviteResponse {
    fn from(v: UserInviteView) -> Self {
        Self {
            id: v.id,
            code: v.code,
            label: v.label,
            role_id: v.role_id,
            role_name: v.role_name,
            allow_local: v.allow_local,
            allow_plex: v.allow_plex,
            profile_overrides: v.profile_overrides,
            quota_override: v.quota_override,
            plex_auto_request_movies: v.plex_auto_request_movies,
            plex_auto_request_tv: v.plex_auto_request_tv,
            max_uses: v.max_uses,
            uses_count: v.uses_count,
            expires_at: v.expires_at,
            revoked_at: v.revoked_at,
            status: v.status.into(),
            created_by_user_id: v.created_by_user_id,
            created_by_username: v.created_by_username,
            created_at: v.created_at,
            target_plex_id: v.target_plex_id,
            target_plex_username: v.target_plex_username,
            target_plex_email: v.target_plex_email,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateInviteBody {
    pub label: Option<String>,
    pub role_id: Option<RoleId>,
    #[serde(default = "default_true_bool")]
    pub allow_local: bool,
    #[serde(default = "default_true_bool")]
    pub allow_plex: bool,
    #[serde(default)]
    pub profile_overrides: Vec<UserProfileGrantOverrideSpec>,
    #[serde(default)]
    pub quota_override: QuotaOverrideSpec,
    #[serde(default)]
    pub plex_auto_request_movies: bool,
    #[serde(default)]
    pub plex_auto_request_tv: bool,
    pub max_uses: Option<i32>,
    pub expires_in_hours: Option<i64>,
    #[serde(default)]
    pub target_plex_id: Option<String>,
    #[serde(default)]
    pub target_plex_username: Option<String>,
    #[serde(default)]
    pub target_plex_email: Option<String>,
    /// Optional recipient email address when `send_email` is enabled.
    #[serde(default)]
    pub email: Option<String>,
    /// Send an invitation email via the configured outbound SMTP relay.
    #[serde(default)]
    pub send_email: bool,
}

fn default_true_bool() -> bool {
    true
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateUserRequestPolicyBody {
    #[serde(default)]
    pub profile_overrides: Vec<UserProfileGrantOverrideSpec>,
    #[serde(default)]
    pub quota_override: QuotaOverrideSpec,
    pub plex_auto_request_movies: Option<bool>,
    pub plex_auto_request_tv: Option<bool>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct UserRequestPreferencesResponse {
    pub plex_auto_request_movies: bool,
    pub plex_auto_request_tv: bool,
}

impl From<UserRequestPreferencesView> for UserRequestPreferencesResponse {
    fn from(v: UserRequestPreferencesView) -> Self {
        Self {
            plex_auto_request_movies: v.plex_auto_request_movies,
            plex_auto_request_tv: v.plex_auto_request_tv,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateUserRequestPreferencesBody {
    pub plex_auto_request_movies: Option<bool>,
    pub plex_auto_request_tv: Option<bool>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PlexAccountLinkStatusResponse {
    pub linked: bool,
    pub has_token: bool,
    pub token_stale: bool,
    pub plex_username: Option<String>,
    pub plex_email: Option<String>,
    pub token_updated_at: Option<DateTime<Utc>>,
    pub last_synced_at: Option<DateTime<Utc>>,
    pub can_remove_identity: bool,
}

impl From<PlexAccountLinkStatus> for PlexAccountLinkStatusResponse {
    fn from(v: PlexAccountLinkStatus) -> Self {
        Self {
            linked: v.linked,
            has_token: v.has_token,
            token_stale: v.token_stale,
            plex_username: v.plex_username,
            plex_email: v.plex_email,
            token_updated_at: v.token_updated_at,
            last_synced_at: v.last_synced_at,
            can_remove_identity: v.can_remove_identity,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PlexLinkPinResponse {
    pub pin_id: i64,
    pub code: String,
    pub auth_url: String,
}

impl From<PlexLoginPinResponse> for PlexLinkPinResponse {
    fn from(v: PlexLoginPinResponse) -> Self {
        Self {
            pin_id: v.pin_id,
            code: v.code,
            auth_url: v.auth_url,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct PlexLinkPollBody {
    pub pin_id: i64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PlexAccountLinkPollResponseDto {
    pub authorized: bool,
    pub status: Option<PlexAccountLinkStatusResponse>,
}

impl From<PlexAccountLinkPollResponse> for PlexAccountLinkPollResponseDto {
    fn from(v: PlexAccountLinkPollResponse) -> Self {
        Self {
            authorized: v.authorized,
            status: v.status.map(Into::into),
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

#[derive(Debug, Deserialize, ToSchema)]
pub struct AddWatchlistItemBody {
    pub media_type: MediaType,
    pub tmdb_id: i32,
    pub tvdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub title: Option<String>,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MdbListAccountLinkStatusResponse {
    pub linked: bool,
    pub username: Option<String>,
    pub token_stale: bool,
    pub auto_request_enabled: bool,
    pub last_synced_at: Option<DateTime<Utc>>,
}

impl From<MdbListAccountLinkStatus> for MdbListAccountLinkStatusResponse {
    fn from(v: MdbListAccountLinkStatus) -> Self {
        Self {
            linked: v.linked,
            username: v.username,
            token_stale: v.token_stale,
            auto_request_enabled: v.auto_request_enabled,
            last_synced_at: v.last_synced_at,
        }
    }
}

#[derive(Deserialize, ToSchema)]
pub struct UpdateAccountMdbListBody {
    /// Optional personal MDBList API key. Provide to link/rotate; omit to update only `auto_request_enabled`.
    #[schema(value_type = Option<String>)]
    pub api_key: Option<secrecy::SecretString>,
    pub auto_request_enabled: Option<bool>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TraktAccountLinkStatusResponse {
    pub linked: bool,
    pub username: Option<String>,
    pub token_stale: bool,
    pub auto_request_enabled: bool,
    pub last_synced_at: Option<DateTime<Utc>>,
    pub app_configured: bool,
    pub oauth_configured: bool,
}

impl From<TraktAccountLinkStatus> for TraktAccountLinkStatusResponse {
    fn from(v: TraktAccountLinkStatus) -> Self {
        Self {
            linked: v.linked,
            username: v.username,
            token_stale: v.token_stale,
            auto_request_enabled: v.auto_request_enabled,
            last_synced_at: v.last_synced_at,
            app_configured: v.app_configured,
            oauth_configured: v.oauth_configured,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TraktDeviceLinkStartResponse {
    pub poll_id: String,
    pub user_code: String,
    pub verification_url: String,
    pub expires_in: u64,
    pub interval: u64,
}

impl From<TraktDeviceLinkStart> for TraktDeviceLinkStartResponse {
    fn from(v: TraktDeviceLinkStart) -> Self {
        Self {
            poll_id: v.poll_id,
            user_code: v.user_code,
            verification_url: v.verification_url,
            expires_in: v.expires_in,
            interval: v.interval,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct TraktDeviceLinkPollBody {
    pub poll_id: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TraktDeviceLinkPollResponse {
    pub status: String,
    pub link: Option<TraktAccountLinkStatusResponse>,
}

impl From<TraktDeviceLinkPollOutcome> for TraktDeviceLinkPollResponse {
    fn from(v: TraktDeviceLinkPollOutcome) -> Self {
        Self {
            status: v.status,
            link: v.link.map(Into::into),
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateAccountTraktBody {
    pub auto_request_enabled: bool,
}
