use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::{
    AddWatchlistItemInput, ApproveRequestInput, AuthMethod, CreateInviteInput, CreateRequestInput,
    DeclineRequestInput, DomainEvent, EnqueueJobRequest, GrantedProfileOption, InviteStatus,
    JOB_PLEX_WATCHLIST_SYNC, MediaRequestView, PageRequest, Paginated, PlexAccountLinkPollResponse,
    PlexAccountLinkStatus, PlexLoginPinResponse, QuotaBucketUsage, RequestFilter,
    RequestOptionsView, RequestSeasonView, RequestSettings, RequestSummaryView,
    RoleRequestPolicyView, SeasonProfileStatus, SeasonRequestOption, SeasonRequestOptionStatus,
    UpdateRequestSettingsInput, UpdateRoleRequestPolicyInput, UpdateUserRequestPolicyInput,
    UpdateUserRequestPreferencesInput, UserInviteView, UserQuotaStatus, UserRequestPolicyView,
    UserRequestPreferencesView, WatchlistItemView,
};
use marquee_domain::{
    LibraryId, MediaItemId, MediaRequestId, MediaRequestSeasonId, MediaType, QualityProfileId,
    QueueClass, QuotaOverrideSpec, RequestSource, RequestStatus, RoleId, RoleProfileGrantSpec,
    TvQuotaMode, UserId, UserInviteId, UserProfileGrantOverrideSpec, VersionTargetId,
    WatchlistSource,
};

use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{AuthUser, ServerState};
use crate::proxy::RequestContext;
use crate::routes::jobs::AsyncJobAcceptedResponse;

const MAX_SEASONS_INPUT: usize = 200;
const MAX_POLICY_GRANTS_INPUT: usize = 200;

fn require_request_access(principal: &marquee_core::AuthPrincipal) -> Result<(), ApiError> {
    if principal.has_permission("requests.create") || principal.has_permission("requests.manage") {
        Ok(())
    } else {
        Err(ApiError::Forbidden(
            "Missing required permission 'requests.create'".to_string(),
        ))
    }
}

fn require_watchlist_access(principal: &marquee_core::AuthPrincipal) -> Result<(), ApiError> {
    if principal.has_permission("library.view")
        || principal.has_permission("requests.create")
        || principal.has_permission("requests.manage")
    {
        Ok(())
    } else {
        Err(ApiError::Forbidden(
            "Missing required permission 'library.view' or 'requests.create'".to_string(),
        ))
    }
}

fn require_request_settings_access(
    principal: &marquee_core::AuthPrincipal,
) -> Result<(), ApiError> {
    if principal.has_permission("system.settings") || principal.has_permission("requests.manage") {
        Ok(())
    } else {
        Err(ApiError::Forbidden(
            "Missing required permission 'system.settings' or 'requests.manage'".to_string(),
        ))
    }
}

fn require_request_policy_access(principal: &marquee_core::AuthPrincipal) -> Result<(), ApiError> {
    if principal.has_permission("system.users") || principal.has_permission("requests.manage") {
        Ok(())
    } else {
        Err(ApiError::Forbidden(
            "Missing required permission 'system.users' or 'requests.manage'".to_string(),
        ))
    }
}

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
    fn from_summaries(scope: RequestSummaryView, mine: RequestSummaryView) -> Self {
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

impl From<RequestSettings> for RequestSettingsResponse {
    fn from(v: RequestSettings) -> Self {
        Self {
            enabled: v.enabled,
            movie_limit: v.movie_limit,
            movie_window_days: v.movie_window_days,
            tv_limit: v.tv_limit,
            tv_window_days: v.tv_window_days,
            tv_quota_mode: v.tv_quota_mode,
            allow_requester_note: v.allow_requester_note,
            auto_search_on_approve: v.auto_search_on_approve,
            plex_watchlist_sync_enabled: v.plex_watchlist_sync_enabled,
            plex_watchlist_sync_interval_secs: v.plex_watchlist_sync_interval_secs,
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

// ---------------------------------------------------------------------------
// Requests handlers
// ---------------------------------------------------------------------------

#[utoipa::path(
    get,
    path = "/requests",
    tag = "Requests",
    params(ListRequestsQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Paginated media requests", body = Paginated<MediaRequestResponse>),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn list_requests(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(q): Query<ListRequestsQuery>,
) -> Result<Json<Paginated<MediaRequestResponse>>, ApiError> {
    require_request_access(&principal)?;
    let res = state
        .runtime
        .requests
        .list_requests(
            &principal,
            RequestFilter {
                status: q.status,
                media_type: q.media_type,
                user_id: q.user_id,
                mine: q.mine,
                tmdb_id: q.tmdb_id,
            },
            PageRequest {
                page: q.page,
                page_size: q.page_size,
            },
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
    path = "/requests/summary",
    tag = "Requests",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Request status counts for badges and dashboard", body = RequestSummaryResponse),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn get_requests_summary(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<RequestSummaryResponse>, ApiError> {
    require_request_access(&principal)?;
    let scope = state.runtime.requests.summary(&principal, false).await?;
    let mine = if principal.has_permission("requests.manage") {
        state.runtime.requests.summary(&principal, true).await?
    } else {
        scope.clone()
    };
    Ok(Json(RequestSummaryResponse::from_summaries(scope, mine)))
}

#[utoipa::path(
    get,
    path = "/requests/quota",
    tag = "Requests",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Current user's live rolling-window request quota", body = UserQuotaStatusResponse),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn get_my_quota(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<UserQuotaStatusResponse>, ApiError> {
    require_request_access(&principal)?;
    let quota = state.runtime.requests.get_user_quota(&principal).await?;
    Ok(Json(quota.into()))
}

#[utoipa::path(
    get,
    path = "/requests/options",
    tag = "Requests",
    params(RequestOptionsQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Requestable quality profiles, availability, seasons, and quota for a TMDB item", body = RequestOptionsResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn get_request_options(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(q): Query<RequestOptionsQuery>,
) -> Result<Json<RequestOptionsResponse>, ApiError> {
    require_request_access(&principal)?;
    let opts = state
        .runtime
        .requests
        .get_request_options(&principal, q.media_type, q.tmdb_id)
        .await?;
    Ok(Json(opts.into()))
}

#[utoipa::path(
    get,
    path = "/requests/{id}",
    tag = "Requests",
    params(("id" = MediaRequestId, Path, description = "Request ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Request details", body = MediaRequestResponse),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn get_request(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<MediaRequestResponse>, ApiError> {
    require_request_access(&principal)?;
    let view = state
        .runtime
        .requests
        .get_request(&principal, MediaRequestId::new(id))
        .await?;
    Ok(Json(view.into()))
}

#[utoipa::path(
    post,
    path = "/requests",
    tag = "Requests",
    request_body = CreateRequestBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Request created", body = MediaRequestResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 403, description = "Forbidden or profile not granted", body = ErrorEnvelope),
        (status = 409, description = "Already available or duplicate active request", body = ErrorEnvelope),
        (status = 429, description = "Rolling request quota exceeded", body = ErrorEnvelope)
    )
)]
async fn create_request(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Json(body): Json<CreateRequestBody>,
) -> Result<(StatusCode, Json<MediaRequestResponse>), ApiError> {
    require_request_access(&principal)?;
    if body.seasons.len() > MAX_SEASONS_INPUT {
        return Err(ApiError::validation(
            "seasons",
            format!("seasons cannot exceed {MAX_SEASONS_INPUT} items"),
        ));
    }
    let created = state
        .runtime
        .requests
        .create_request(
            &principal,
            CreateRequestInput {
                media_type: body.media_type,
                tmdb_id: body.tmdb_id,
                tvdb_id: body.tvdb_id,
                imdb_id: body.imdb_id,
                title: body.title,
                year: body.year,
                poster_url: body.poster_url,
                quality_profile_id: body.quality_profile_id,
                target_library_id: body.target_library_id,
                seasons: body.seasons,
                all_seasons: body.all_seasons,
                monitor_future_seasons: body.monitor_future_seasons,
                note: body.note,
                source: RequestSource::Manual,
            },
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "requests.created",
            Some(&created.id.as_i64().to_string()),
            &ctx,
            json!({
                "media_type": created.media_type.as_str(),
                "tmdb_id": created.tmdb_id,
                "quality_profile_id": created.quality_profile_id.as_i64(),
                "status": created.status.as_str(),
            }),
        )
        .await;
    Ok((StatusCode::CREATED, Json(created.into())))
}

#[utoipa::path(
    post,
    path = "/requests/{id}/approve",
    tag = "Requests",
    params(("id" = MediaRequestId, Path, description = "Request ID")),
    request_body = ApproveRequestBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Request approved and queued for fulfillment", body = MediaRequestResponse),
        (status = 403, description = "Missing requests.manage permission", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 409, description = "Invalid request state", body = ErrorEnvelope)
    )
)]
async fn approve_request(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
    body: Option<Json<ApproveRequestBody>>,
) -> Result<Json<MediaRequestResponse>, ApiError> {
    principal.require_permission("requests.manage")?;
    let body = body.map(|Json(b)| b).unwrap_or_default();
    if body
        .seasons
        .as_ref()
        .is_some_and(|s| s.len() > MAX_SEASONS_INPUT)
    {
        return Err(ApiError::validation(
            "seasons",
            format!("seasons cannot exceed {MAX_SEASONS_INPUT} items"),
        ));
    }
    let updated = state
        .runtime
        .requests
        .approve_request(
            &principal,
            MediaRequestId::new(id),
            ApproveRequestInput {
                quality_profile_id: body.quality_profile_id,
                target_library_id: body.target_library_id,
                seasons: body.seasons,
                monitor_future_seasons: body.monitor_future_seasons,
            },
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "requests.approved",
            Some(&id.to_string()),
            &ctx,
            json!({ "status": updated.status.as_str() }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    post,
    path = "/requests/{id}/decline",
    tag = "Requests",
    params(("id" = MediaRequestId, Path, description = "Request ID")),
    request_body = DeclineRequestBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Request declined", body = MediaRequestResponse),
        (status = 403, description = "Missing requests.manage permission", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 409, description = "Invalid request state", body = ErrorEnvelope)
    )
)]
async fn decline_request(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
    body: Option<Json<DeclineRequestBody>>,
) -> Result<Json<MediaRequestResponse>, ApiError> {
    principal.require_permission("requests.manage")?;
    let body = body.map(|Json(b)| b).unwrap_or_default();
    let updated = state
        .runtime
        .requests
        .decline_request(
            &principal,
            MediaRequestId::new(id),
            DeclineRequestInput {
                reason: body.reason,
            },
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "requests.declined",
            Some(&id.to_string()),
            &ctx,
            json!({ "reason": updated.decline_reason }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    post,
    path = "/requests/{id}/retry",
    tag = "Requests",
    params(("id" = MediaRequestId, Path, description = "Request ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Request fulfillment retried", body = MediaRequestResponse),
        (status = 403, description = "Missing requests.manage permission", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 409, description = "Invalid request state", body = ErrorEnvelope)
    )
)]
async fn retry_request(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<MediaRequestResponse>, ApiError> {
    principal.require_permission("requests.manage")?;
    let updated = state
        .runtime
        .requests
        .retry_request(&principal, MediaRequestId::new(id))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "requests.retried",
            Some(&id.to_string()),
            &ctx,
            json!({ "status": updated.status.as_str() }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    delete,
    path = "/requests/{id}",
    tag = "Requests",
    params(("id" = MediaRequestId, Path, description = "Request ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Request cancelled or deleted"),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 409, description = "Only pending requests can be cancelled by requester", body = ErrorEnvelope)
    )
)]
async fn delete_or_cancel_request(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    require_request_access(&principal)?;
    state
        .runtime
        .requests
        .cancel_or_delete_request(&principal, MediaRequestId::new(id))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            if principal.has_permission("requests.manage") {
                "requests.deleted"
            } else {
                "requests.cancelled"
            },
            Some(&id.to_string()),
            &ctx,
            json!({}),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// Watchlist handlers
// ---------------------------------------------------------------------------

#[utoipa::path(
    get,
    path = "/watchlist",
    tag = "Watchlist",
    params(PageRequest),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Paginated user watchlist hydrated with library and request status", body = Paginated<WatchlistItemResponse>),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn list_watchlist(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(page): Query<PageRequest>,
) -> Result<Json<Paginated<WatchlistItemResponse>>, ApiError> {
    require_watchlist_access(&principal)?;
    let res = state
        .runtime
        .watchlist
        .list_watchlist(principal.user_id, page)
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
    path = "/watchlist",
    tag = "Watchlist",
    request_body = AddWatchlistItemBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Item added to user watchlist", body = WatchlistItemResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn add_watchlist_item(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Json(body): Json<AddWatchlistItemBody>,
) -> Result<(StatusCode, Json<WatchlistItemResponse>), ApiError> {
    require_watchlist_access(&principal)?;
    let item = state
        .runtime
        .watchlist
        .add_local(
            principal.user_id,
            AddWatchlistItemInput {
                media_type: body.media_type,
                tmdb_id: body.tmdb_id,
                tvdb_id: body.tvdb_id,
                imdb_id: body.imdb_id,
                title: body.title,
                year: body.year,
                poster_url: body.poster_url,
            },
        )
        .await?;
    Ok((StatusCode::CREATED, Json(item.into())))
}

#[utoipa::path(
    delete,
    path = "/watchlist/{media_type}/{tmdb_id}",
    tag = "Watchlist",
    params(
        ("media_type" = MediaType, Path, description = "Media type (movie, series, anime)"),
        ("tmdb_id" = i32, Path, description = "TMDB identifier")
    ),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Local watchlist bookmark removed"),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn remove_watchlist_item(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path((media_type, tmdb_id)): Path<(MediaType, i32)>,
) -> Result<StatusCode, ApiError> {
    require_watchlist_access(&principal)?;
    state
        .runtime
        .watchlist
        .remove_local(principal.user_id, media_type, tmdb_id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/watchlist/sync",
    tag = "Watchlist",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 202, description = "Plex Watchlist sync job queued", body = AsyncJobAcceptedResponse),
        (status = 400, description = "Plex account not linked", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn trigger_watchlist_sync(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    require_watchlist_access(&principal)?;
    let link = state
        .runtime
        .external_auth
        .get_user_plex_link_status(principal.user_id)
        .await?;
    if !link.has_token {
        return Err(ApiError::BadRequest(
            "Link your Plex account in Profile before syncing your Plex Watchlist.".to_string(),
        ));
    }
    let queued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_PLEX_WATCHLIST_SYNC.to_string(),
            queue_class: QueueClass::ExternalApi,
            dedup_key: Some(format!("plex_watchlist_sync:user:{}", principal.user_id)),
            priority: 5,
            payload: json!({ "user_id": principal.user_id.to_string() }),
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    Ok((StatusCode::ACCEPTED, Json(queued.into())))
}

// ---------------------------------------------------------------------------
// Request Settings, Role/User Policies & Account Preferences
// ---------------------------------------------------------------------------

#[utoipa::path(
    get,
    path = "/settings/requests",
    tag = "Settings",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Global requests & watchlist settings", body = RequestSettingsResponse),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn get_request_settings(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<RequestSettingsResponse>, ApiError> {
    require_request_settings_access(&principal)?;
    let cfg = state.runtime.requests.get_settings().await?;
    Ok(Json(cfg.into()))
}

#[utoipa::path(
    put,
    path = "/settings/requests",
    tag = "Settings",
    request_body = UpdateRequestSettingsBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Updated global requests & watchlist settings", body = RequestSettingsResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn update_request_settings(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Json(body): Json<UpdateRequestSettingsBody>,
) -> Result<Json<RequestSettingsResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let updated = state
        .runtime
        .requests
        .update_settings(UpdateRequestSettingsInput {
            enabled: body.enabled,
            movie_limit: body.movie_limit,
            movie_window_days: body.movie_window_days,
            tv_limit: body.tv_limit,
            tv_window_days: body.tv_window_days,
            tv_quota_mode: body.tv_quota_mode,
            allow_requester_note: body.allow_requester_note,
            auto_search_on_approve: body.auto_search_on_approve,
            plex_watchlist_sync_enabled: body.plex_watchlist_sync_enabled,
            plex_watchlist_sync_interval_secs: body.plex_watchlist_sync_interval_secs,
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "settings.requests_updated",
            None,
            &ctx,
            json!({
                "enabled": updated.enabled,
                "movie_limit": updated.movie_limit,
                "tv_limit": updated.tv_limit,
                "tv_quota_mode": updated.tv_quota_mode.as_str(),
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    get,
    path = "/iam/roles/request-policies",
    tag = "IAM",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "All roles with their request profile grants and quota defaults", body = [RoleRequestPolicyResponse]),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn list_role_request_policies(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<Vec<RoleRequestPolicyResponse>>, ApiError> {
    require_request_policy_access(&principal)?;
    let policies = state.runtime.requests.list_role_policies().await?;
    Ok(Json(policies.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    get,
    path = "/iam/roles/{id}/request-policy",
    tag = "IAM",
    params(("id" = RoleId, Path, description = "Role ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Role request policy", body = RoleRequestPolicyResponse),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Role not found", body = ErrorEnvelope)
    )
)]
async fn get_role_request_policy(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<RoleRequestPolicyResponse>, ApiError> {
    require_request_policy_access(&principal)?;
    let policy = state
        .runtime
        .requests
        .get_role_policy(RoleId::new(id))
        .await?;
    Ok(Json(policy.into()))
}

#[utoipa::path(
    put,
    path = "/iam/roles/{id}/request-policy",
    tag = "IAM",
    params(("id" = RoleId, Path, description = "Role ID")),
    request_body = UpdateRoleRequestPolicyBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Updated role request policy", body = RoleRequestPolicyResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Role not found", body = ErrorEnvelope)
    )
)]
async fn put_role_request_policy(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
    Json(body): Json<UpdateRoleRequestPolicyBody>,
) -> Result<Json<RoleRequestPolicyResponse>, ApiError> {
    require_request_policy_access(&principal)?;
    if body.profile_grants.len() > MAX_POLICY_GRANTS_INPUT {
        return Err(ApiError::validation(
            "profile_grants",
            format!("profile_grants cannot exceed {MAX_POLICY_GRANTS_INPUT} items"),
        ));
    }
    let updated = state
        .runtime
        .requests
        .put_role_policy_for_actor(
            &principal,
            RoleId::new(id),
            UpdateRoleRequestPolicyInput {
                profile_grants: body.profile_grants,
                quota: body.quota,
            },
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "requests.role_policy_updated",
            Some(&id.to_string()),
            &ctx,
            json!({
                "role_name": updated.role_name,
                "grants_count": updated.profile_grants.len(),
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    get,
    path = "/iam/users/request-policies",
    tag = "IAM",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "All users with their per-user request overrides and quota settings", body = [UserRequestPolicyResponse]),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn list_user_request_policies(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<Vec<UserRequestPolicyResponse>>, ApiError> {
    require_request_policy_access(&principal)?;
    let include_email = principal.has_permission("system.users");
    let policies = state.runtime.requests.list_user_policies().await?;
    Ok(Json(
        policies
            .into_iter()
            .map(|mut p| {
                if !include_email {
                    p.email = None;
                }
                p.into()
            })
            .collect(),
    ))
}

#[utoipa::path(
    get,
    path = "/iam/users/{id}/request-policy",
    tag = "IAM",
    params(("id" = UserId, Path, description = "User UUID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "User request policy", body = UserRequestPolicyResponse),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "User not found", body = ErrorEnvelope)
    )
)]
async fn get_user_request_policy(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<UserId>,
) -> Result<Json<UserRequestPolicyResponse>, ApiError> {
    require_request_policy_access(&principal)?;
    let mut policy = state.runtime.requests.get_user_policy(id).await?;
    if !principal.has_permission("system.users") {
        policy.email = None;
    }
    Ok(Json(policy.into()))
}

#[utoipa::path(
    put,
    path = "/iam/users/{id}/request-policy",
    tag = "IAM",
    params(("id" = UserId, Path, description = "User UUID")),
    request_body = UpdateUserRequestPolicyBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Updated user request policy", body = UserRequestPolicyResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "User not found", body = ErrorEnvelope)
    )
)]
async fn put_user_request_policy(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Path(id): Path<UserId>,
    Json(body): Json<UpdateUserRequestPolicyBody>,
) -> Result<Json<UserRequestPolicyResponse>, ApiError> {
    require_request_policy_access(&principal)?;
    if body.profile_overrides.len() > MAX_POLICY_GRANTS_INPUT {
        return Err(ApiError::validation(
            "profile_overrides",
            format!("profile_overrides cannot exceed {MAX_POLICY_GRANTS_INPUT} items"),
        ));
    }
    let mut updated = state
        .runtime
        .requests
        .put_user_policy_for_actor(
            &principal,
            id,
            UpdateUserRequestPolicyInput {
                profile_overrides: body.profile_overrides,
                quota_override: body.quota_override,
                plex_auto_request_movies: body.plex_auto_request_movies,
                plex_auto_request_tv: body.plex_auto_request_tv,
            },
        )
        .await?;
    if !principal.has_permission("system.users") {
        updated.email = None;
    }
    state
        .record_audit(
            Some(principal.user_id),
            "requests.user_policy_updated",
            Some(&id.to_string()),
            &ctx,
            json!({
                "username": updated.username,
                "overrides_count": updated.profile_overrides.len(),
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    get,
    path = "/account/request-preferences",
    tag = "Requests",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Current user's request & Plex Watchlist auto-request preferences", body = UserRequestPreferencesResponse),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn get_account_request_preferences(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<UserRequestPreferencesResponse>, ApiError> {
    require_request_access(&principal)?;
    let prefs = state
        .runtime
        .requests
        .get_user_preferences(principal.user_id)
        .await?;
    Ok(Json(prefs.into()))
}

#[utoipa::path(
    put,
    path = "/account/request-preferences",
    tag = "Requests",
    request_body = UpdateUserRequestPreferencesBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Updated request preferences", body = UserRequestPreferencesResponse),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn put_account_request_preferences(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Json(body): Json<UpdateUserRequestPreferencesBody>,
) -> Result<Json<UserRequestPreferencesResponse>, ApiError> {
    require_request_access(&principal)?;
    let prefs = state
        .runtime
        .requests
        .put_user_preferences(
            principal.user_id,
            UpdateUserRequestPreferencesInput {
                plex_auto_request_movies: body.plex_auto_request_movies,
                plex_auto_request_tv: body.plex_auto_request_tv,
            },
        )
        .await?;
    Ok(Json(prefs.into()))
}

#[utoipa::path(
    get,
    path = "/account/plex",
    tag = "Account",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Current user's Plex account and watchlist link status", body = PlexAccountLinkStatusResponse)
    )
)]
async fn get_account_plex_status(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<PlexAccountLinkStatusResponse>, ApiError> {
    let status = state
        .runtime
        .external_auth
        .get_user_plex_link_status(principal.user_id)
        .await?;
    Ok(Json(status.into()))
}

#[utoipa::path(
    post,
    path = "/account/plex/start",
    tag = "Account",
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Plex PIN created for account linking", body = PlexLinkPinResponse),
        (status = 403, description = "Interactive session required", body = ErrorEnvelope),
        (status = 502, description = "Plex API error", body = ErrorEnvelope)
    )
)]
async fn start_account_plex_link(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<PlexLinkPinResponse>, ApiError> {
    if principal.auth_method != AuthMethod::Session {
        return Err(ApiError::Forbidden(
            "Linking a Plex account requires an interactive session login".to_string(),
        ));
    }
    let pin = state
        .runtime
        .external_auth
        .plex_link_start(principal.user_id)
        .await?;
    Ok(Json(pin.into()))
}

#[utoipa::path(
    post,
    path = "/account/plex/poll",
    tag = "Account",
    request_body = PlexLinkPollBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Plex account link poll result", body = PlexAccountLinkPollResponseDto),
        (status = 400, description = "Invalid PIN", body = ErrorEnvelope),
        (status = 401, description = "PIN unknown or expired", body = ErrorEnvelope),
        (status = 403, description = "Interactive session required or PIN belongs to another user", body = ErrorEnvelope),
        (status = 409, description = "Plex account already linked to another user", body = ErrorEnvelope)
    )
)]
async fn poll_account_plex_link(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Json(body): Json<PlexLinkPollBody>,
) -> Result<Json<PlexAccountLinkPollResponseDto>, ApiError> {
    if principal.auth_method != AuthMethod::Session {
        return Err(ApiError::Forbidden(
            "Linking a Plex account requires an interactive session login".to_string(),
        ));
    }
    if body.pin_id <= 0 {
        return Err(ApiError::BadRequest("Invalid Plex pin_id".to_string()));
    }
    let res = state
        .runtime
        .external_auth
        .plex_link_poll(principal.user_id, body.pin_id, ctx.audit_context())
        .await?;
    Ok(Json(res.into()))
}

#[utoipa::path(
    delete,
    path = "/account/plex",
    tag = "Account",
    security(("CookieAuth" = [])),
    responses(
        (status = 204, description = "Plex account unlinked / watchlist token cleared"),
        (status = 403, description = "Interactive session required", body = ErrorEnvelope)
    )
)]
async fn unlink_account_plex(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
) -> Result<StatusCode, ApiError> {
    if principal.auth_method != AuthMethod::Session {
        return Err(ApiError::Forbidden(
            "Unlinking a Plex account requires an interactive session login".to_string(),
        ));
    }
    let changed = state
        .runtime
        .external_auth
        .unlink_plex_account(principal.user_id, ctx.audit_context())
        .await?;
    if changed {
        state
            .runtime
            .events
            .publish(DomainEvent::WatchlistUpdated {
                user_id: principal.user_id,
            });
    }
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    get,
    path = "/invites",
    tag = "Invites",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "List of shareable user invites", body = [UserInviteResponse]),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn list_invites(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<Vec<UserInviteResponse>>, ApiError> {
    require_request_policy_access(&principal)?;
    let invites = state.runtime.invites.list_invites(&principal).await?;
    Ok(Json(invites.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/invites",
    tag = "Invites",
    request_body = CreateInviteBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Shareable user invite created", body = UserInviteResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn create_invite(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Json(body): Json<CreateInviteBody>,
) -> Result<(StatusCode, Json<UserInviteResponse>), ApiError> {
    require_request_policy_access(&principal)?;
    if body.profile_overrides.len() > MAX_POLICY_GRANTS_INPUT {
        return Err(ApiError::validation(
            "profile_overrides",
            format!("profile_overrides cannot exceed {MAX_POLICY_GRANTS_INPUT} items"),
        ));
    }
    let created = state
        .runtime
        .invites
        .create_invite(
            &principal,
            CreateInviteInput {
                label: body.label,
                role_id: body.role_id,
                allow_local: body.allow_local,
                allow_plex: body.allow_plex,
                profile_overrides: body.profile_overrides,
                quota_override: body.quota_override,
                plex_auto_request_movies: body.plex_auto_request_movies,
                plex_auto_request_tv: body.plex_auto_request_tv,
                max_uses: body.max_uses,
                expires_in_hours: body.expires_in_hours,
                target_plex_id: body.target_plex_id,
                target_plex_username: body.target_plex_username,
                target_plex_email: body.target_plex_email,
            },
            ctx.audit_context(),
        )
        .await?;
    Ok((StatusCode::CREATED, Json(created.into())))
}

#[utoipa::path(
    delete,
    path = "/invites/{id}",
    tag = "Invites",
    params(("id" = UserInviteId, Path, description = "Invite ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Invite revoked"),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Invite not found", body = ErrorEnvelope)
    )
)]
async fn revoke_invite(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    require_request_policy_access(&principal)?;
    state
        .runtime
        .invites
        .revoke_invite(&principal, UserInviteId::new(id), ctx.audit_context())
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MdbListAccountLinkStatusResponse {
    pub linked: bool,
    pub username: Option<String>,
    pub token_stale: bool,
    pub auto_request_enabled: bool,
    pub last_synced_at: Option<DateTime<Utc>>,
}

impl From<marquee_core::MdbListAccountLinkStatus> for MdbListAccountLinkStatusResponse {
    fn from(v: marquee_core::MdbListAccountLinkStatus) -> Self {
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

#[utoipa::path(
    get,
    path = "/account/mdblist",
    tag = "Account",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Current user MDBList watchlist link status", body = MdbListAccountLinkStatusResponse))
)]
async fn get_account_mdblist_status(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<MdbListAccountLinkStatusResponse>, ApiError> {
    let status = state
        .runtime
        .watchlist
        .get_mdblist_link_status(principal.user_id)
        .await?;
    Ok(Json(status.into()))
}

#[utoipa::path(
    put,
    path = "/account/mdblist",
    tag = "Account",
    request_body = UpdateAccountMdbListBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "MDBList account linked or updated", body = MdbListAccountLinkStatusResponse),
        (status = 400, description = "Invalid API key or request", body = ErrorEnvelope)
    )
)]
async fn put_account_mdblist(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Json(body): Json<UpdateAccountMdbListBody>,
) -> Result<Json<MdbListAccountLinkStatusResponse>, ApiError> {
    use secrecy::ExposeSecret;
    let status = if let Some(key) = body.api_key.as_ref().map(|s| s.expose_secret().trim()).filter(|s| !s.is_empty()) {
        state
            .runtime
            .watchlist
            .link_mdblist_account(principal.user_id, key, body.auto_request_enabled)
            .await?
    } else if let Some(auto_req) = body.auto_request_enabled {
        state
            .runtime
            .watchlist
            .update_mdblist_auto_request(principal.user_id, auto_req)
            .await?
    } else {
        return Err(ApiError::BadRequest(
            "Provide api_key or auto_request_enabled".to_string(),
        ));
    };
    Ok(Json(status.into()))
}

#[utoipa::path(
    delete,
    path = "/account/mdblist",
    tag = "Account",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 204, description = "MDBList account unlinked and synced watchlist cleared"))
)]
async fn unlink_account_mdblist(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<StatusCode, ApiError> {
    state
        .runtime
        .watchlist
        .unlink_mdblist_account(principal.user_id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/account/mdblist/sync",
    tag = "Account",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 202, description = "Personal MDBList watchlist sync job queued", body = AsyncJobAcceptedResponse))
)]
async fn trigger_account_mdblist_sync(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: marquee_core::JOB_MDBLIST_WATCHLIST_SYNC.to_string(),
            queue_class: QueueClass::ExternalApi,
            dedup_key: Some(format!("mdblist_watchlist_sync:{}", principal.user_id)),
            priority: 5,
            payload: serde_json::json!({ "user_id": principal.user_id.to_string() }),
            max_attempts: 2,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(list_requests, create_request))
        .routes(routes!(get_requests_summary))
        .routes(routes!(get_my_quota))
        .routes(routes!(get_request_options))
        .routes(routes!(get_request, delete_or_cancel_request))
        .routes(routes!(approve_request))
        .routes(routes!(decline_request))
        .routes(routes!(retry_request))
        .routes(routes!(list_watchlist, add_watchlist_item))
        .routes(routes!(remove_watchlist_item))
        .routes(routes!(trigger_watchlist_sync))
        .routes(routes!(get_request_settings, update_request_settings))
        .routes(routes!(list_role_request_policies))
        .routes(routes!(get_role_request_policy, put_role_request_policy))
        .routes(routes!(list_user_request_policies))
        .routes(routes!(get_user_request_policy, put_user_request_policy))
        .routes(routes!(
            get_account_request_preferences,
            put_account_request_preferences
        ))
        .routes(routes!(get_account_plex_status, unlink_account_plex))
        .routes(routes!(start_account_plex_link))
        .routes(routes!(poll_account_plex_link))
        .routes(routes!(
            get_account_mdblist_status,
            put_account_mdblist,
            unlink_account_mdblist
        ))
        .routes(routes!(trigger_account_mdblist_sync))
        .routes(routes!(list_invites, create_invite))
        .routes(routes!(revoke_invite))
}
