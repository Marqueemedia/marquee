//! OpenAPI wire DTOs for request settings, role defaults, user policies, and account preferences.
//!
//! Owns settings/policy request and response schemas and `From` conversions from `marquee-core`.
//! Does *not* own HTTP handlers (`super::policies`) or request submission DTOs (`requests`).

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use marquee_core::{
    RequestSettings, RoleRequestPolicyView, UserRequestPolicyView, UserRequestPreferencesView,
    WatchlistSettings,
};
use marquee_domain::{
    QuotaOverrideSpec, RoleId, RoleProfileGrantSpec, TvQuotaMode, UserId,
    UserProfileGrantOverrideSpec,
};

use super::requests::UserQuotaStatusResponse;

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
