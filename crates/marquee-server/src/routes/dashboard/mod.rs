//! Dashboard summary route and combined OpenAPI router for browse, virtual libraries,
//! wanted lists, calendar/ICS feeds, and Discover endpoints.
//!
//! Submodules own focused domains (`browse`, `virtual_libraries`, `calendar_wanted`, `discover`)
//! while `router()` preserves the exact `/api/v1/*` OpenAPI surface.

mod browse;
mod calendar_wanted;
mod discover;
mod matchmaker;
mod rewind;
mod virtual_libraries;

pub use browse::{
    BrowseFacetsResponse, BrowseQueryParams, BrowseTargetCardResponse, FacetBucketResponse,
    LibraryBrowsePageResponse, ScrubberBucketResponse,
};
pub use calendar_wanted::{
    CalendarEntryResponse, CalendarFeedTokenResponse, CalendarFeedTokenStatusResponse,
    CalendarIcsQueryParams, CalendarQueryParams, WantedItemResponse, WantedListResponse,
    WantedQueryParams,
};
pub use discover::{
    DiscoverCreditResponse, DiscoverDetailResponse, DiscoverEntryResponse, DiscoverQueryParams,
    DiscoverSeasonSummaryResponse, DiscoverShelfCatalogEntryResponse, PersonalTasteResponse,
    PersonalTasteShelfResponse, TasteShelfKindResponse,
};
pub use matchmaker::{
    CastMatchmakerVoteBody, CreateMatchmakerRoomBody, MatchmakerHouseholdUserResponse,
    MatchmakerMatchResponse, MatchmakerOverlapItemResponse, MatchmakerOverlapQueryParams,
    MatchmakerOverlapResponse, MatchmakerParticipantResponse, MatchmakerRoomResponse,
    MatchmakerVoteChoiceDto,
};
pub use rewind::{
    PersonalRewindResponse, RewindBingeHighlightResponse, RewindCrowdPleaserResponse,
    RewindFormatBucketResponse, RewindGenreBucketResponse, RewindPersonHighlightResponse,
    RewindQueryParams, RewindTastemakerResponse, RewindTitleHighlightResponse,
};
pub use virtual_libraries::{
    SaveVirtualLibraryBody, VirtualLibraryResponse, VirtualLibraryRulesDto,
};

pub(super) use std::sync::Arc;

pub(super) use axum::{
    Extension, Json,
    extract::{FromRequestParts, OriginalUri, Path, Query, State},
    http::{StatusCode, header, request::Parts},
    response::IntoResponse,
};
pub(super) use chrono::{DateTime, NaiveDate, Utc};
pub(super) use serde::{Deserialize, Serialize};
pub(super) use url::form_urlencoded;
pub(super) use utoipa::{IntoParams, ToSchema};
pub(super) use utoipa_axum::{router::OpenApiRouter, routes};

pub(super) use marquee_core::{
    BrowseFacets, BrowseSortField, BrowseTargetCard, CalendarEntryView, DashboardRecentActivity,
    DashboardSummary, DiscoverCreditView, DiscoverDetailView, DiscoverEntryView,
    DiscoverSeasonSummaryView, FacetBucket, LibraryBrowseQuery, LibraryBrowseResponse,
    SaveVirtualLibraryInput, ScrubberBucket, SortDirection, VirtualLibraryRules,
    VirtualLibraryView, WantedFilter, WantedItemView, WantedPageResponse,
};
pub(super) use marquee_domain::{
    ActivityEventType, ActivityHistoryId, EpisodeId, GenreId, LibraryId, MediaItemId, MediaType,
    PersonId, QualityProfileId, RequestStatus, TagId, UserId, VersionTargetId, VirtualLibraryId,
    VirtualMediaType,
};
pub(super) use marquee_integrations::TmdbDiscoverEntry;

pub(super) use crate::error::{ApiError, ErrorEnvelope};
pub(super) use crate::extractors::JsonObject;
pub(super) use crate::middleware::{
    AuthUser, RequireCalendarView, RequireDiscoverView, RequireLibraryManage, RequireLibraryView,
    ServerState, SessionCalendarView, SessionDiscoverView, check_failed_credential_rate_limit,
};
pub(super) use crate::proxy::RequestContext;

pub(super) const MAX_VL_LIST: usize = 200;
pub(super) const MAX_FILTER_TEXT_LEN: usize = 256;

pub(super) fn default_true() -> bool {
    true
}

pub(super) fn validate_opt_filter_text(field: &str, raw: Option<&str>) -> Result<(), ApiError> {
    if let Some(s) = raw
        && (s.chars().any(char::is_control) || s.chars().count() > MAX_FILTER_TEXT_LEN)
    {
        return Err(ApiError::validation(
            field,
            format!(
                "{field} must be at most {MAX_FILTER_TEXT_LEN} characters and contain no control characters"
            ),
        ));
    }
    Ok(())
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DashboardRecentActivityResponse {
    pub id: ActivityHistoryId,
    pub event_type: ActivityEventType,
    pub media_item_id: Option<MediaItemId>,
    pub version_target_id: Option<VersionTargetId>,
    pub title: Option<String>,
    pub quality_tier: Option<String>,
    pub created_at: DateTime<Utc>,
}

impl From<DashboardRecentActivity> for DashboardRecentActivityResponse {
    fn from(v: DashboardRecentActivity) -> Self {
        Self {
            id: v.id,
            event_type: v.event_type,
            media_item_id: v.media_item_id,
            version_target_id: v.version_target_id,
            title: v.title,
            quality_tier: v.quality_tier,
            created_at: v.created_at,
        }
    }
}


#[derive(Debug, Serialize, ToSchema)]
pub struct DashboardResponse {
    pub total_libraries: u64,
    pub total_movies: u64,
    pub total_series: u64,
    pub total_anime: u64,
    pub total_targets: u64,
    pub total_files: i64,
    pub total_size_bytes: i64,
    pub missing_monitored_movies: u64,
    pub missing_monitored_episodes: u64,
    pub cutoff_unmet_targets: u64,
    pub active_downloads: u64,
    pub recent_activity: Vec<DashboardRecentActivityResponse>,
    pub upcoming: Vec<CalendarEntryResponse>,
}

impl From<DashboardSummary> for DashboardResponse {
    fn from(v: DashboardSummary) -> Self {
        Self {
            total_libraries: v.total_libraries,
            total_movies: v.total_movies,
            total_series: v.total_series,
            total_anime: v.total_anime,
            total_targets: v.total_targets,
            total_files: v.total_files,
            total_size_bytes: v.total_size_bytes,
            missing_monitored_movies: v.missing_monitored_movies,
            missing_monitored_episodes: v.missing_monitored_episodes,
            cutoff_unmet_targets: v.cutoff_unmet_targets,
            active_downloads: v.active_downloads,
            recent_activity: v.recent_activity.into_iter().map(Into::into).collect(),
            upcoming: v.upcoming.into_iter().map(Into::into).collect(),
        }
    }
}


#[utoipa::path(
    get,
    path = "/dashboard",
    tag = "Dashboard",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Dashboard overview counts, activity, and upcoming calendar", body = DashboardResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn get_dashboard(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(principal): RequireLibraryView,
) -> Result<Json<DashboardResponse>, ApiError> {
    let mut dash = state.runtime.read_models.dashboard().await?;
    if !principal.has_permission("calendar.view") {
        dash.upcoming.clear();
    }
    if !principal.has_permission("queue.view") {
        dash.active_downloads = 0;
        dash.recent_activity.clear();
    }
    Ok(Json(dash.into()))
}


pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(get_dashboard))
        .routes(routes!(browse::browse_libraries))
        .routes(routes!(
            virtual_libraries::list_virtual_libraries,
            virtual_libraries::create_virtual_library
        ))
        .routes(routes!(
            virtual_libraries::get_virtual_library,
            virtual_libraries::update_virtual_library,
            virtual_libraries::delete_virtual_library
        ))
        .routes(routes!(calendar_wanted::wanted_missing))
        .routes(routes!(calendar_wanted::wanted_cutoff))
        .routes(routes!(calendar_wanted::get_calendar))
        .routes(routes!(calendar_wanted::get_calendar_feed_token))
        .routes(routes!(calendar_wanted::rotate_calendar_feed_token))
        .routes(routes!(calendar_wanted::get_calendar_ics))
        .routes(routes!(discover::get_discover_shelves_catalog))
        .routes(routes!(discover::get_discover_shelf))
        .routes(routes!(discover::get_discover_taste))
        .routes(routes!(discover::get_discover_detail))
        .routes(routes!(matchmaker::list_matchmaker_users))
        .routes(routes!(matchmaker::get_matchmaker_overlap))
        .routes(routes!(matchmaker::create_matchmaker_room))
        .routes(routes!(matchmaker::get_matchmaker_room))
        .routes(routes!(matchmaker::join_matchmaker_room))
        .routes(routes!(matchmaker::vote_matchmaker_room))
        .routes(routes!(matchmaker::leave_matchmaker_room))
        .routes(routes!(rewind::get_account_rewind))
}
